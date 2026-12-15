#![recursion_limit = "256"]
#![forbid(unsafe_code)]
#![allow(
    clippy::missing_errors_doc,
    clippy::missing_const_for_fn,
    clippy::too_many_lines
)]

pub mod bootstrap;
pub mod install;
#[macro_use]
pub mod logger;
pub mod settings;
pub mod voice_intake;
pub mod voice_samples;

mod enrollment_config;
mod enrollment_error;
mod enrollment_ingest;
mod enrollment_jobs;
mod ipc_voice;
mod pdfnet3_dev_config;
mod voice_budget;
mod voice_conditioning;
mod voice_storage_migration;

pub use enrollment_error::EnrollError;
pub use enrollment_ingest::Denoiser;
#[doc(hidden)]
pub use ipc_voice::{DenoiserFactory, EnrollmentHooks, ModelFactory};

pub use voice_conditioning::{ConditioningRejected, VoiceConditioning, VoiceConditioningTarget};
pub use voice_intake::{IntakeTake, VoiceIntakeEngine, VoiceIntakeError};
pub use voice_samples::{
    PROFILE_BIN_BYTES, PROFILE_BIN_FILE_NAME, SAMPLES_FILE_NAME, VOICE_EMBEDDING_DIM, VoiceSample,
    VoiceSampleError, VoiceSampleManager,
};

use realtime_noise_ipc::enrollment_codes::{ENROLL_PAYLOAD_TOO_LARGE, MAX_REQUEST_LINE_BYTES};
use realtime_noise_ipc::line_limit::{LineRead, is_invalid_utf8, read_line_limited};
use realtime_noise_ipc::protocol::truncate_request_id;
use realtime_noise_ipc::{IpcCommand, IpcRequest, IpcResponse, IpcStatus, handle_request};
use realtime_noise_model::{ProfileStore, StoredProfile, VoiceProfileV2};
use realtime_noise_supervisor::{
    BackendResolutionInfo, EngineSupervisor, convert_dsp_preset_to_ipc, convert_engine_mode_to_ipc,
    convert_ipc_mode_to_engine, convert_ipc_preset_to_dsp, find_repo_root, find_stateful_model_dir,
};
use serde_json::json;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use voice_conditioning::VoiceState;

/// Bumps the 32-bit generation counter of the Linux shared state file.
///
/// The counter is at byte offset 8 in `$XDG_RUNTIME_DIR/clearcore_state`
/// (or `/tmp/clearcore_state`). This notifies the native `PipeWire` C helper that voice profile
/// configuration has changed so it reloads the active profile.
pub fn bump_linux_shared_state_generation() {
    #[cfg(target_os = "linux")]
    {
        let path = linux_shared_state_path();
        if let Err(err) = bump_linux_shared_state_generation_at(&path) {
            log_warn!(
                "DAEMON",
                "Could not bump shared state generation at {}: {err}",
                path.display()
            );
        }
    }
}

#[must_use]
/// Whether the original `DeepFilterNet3` graphs (`models/stateful/`) are installed.
fn dfn3_available() -> bool {
    realtime_noise_model::dfn3_base::find_dfn3_dir().is_some()
}

/// The noise models this installation can run (`GetStatus.noise_models_available`): the
/// isolation model always (it reports its own load errors), `dfn3` only when its graphs exist.
fn available_noise_models() -> Vec<&'static str> {
    let mut models = vec![settings::NoiseModel::IsolationV7.as_str()];
    if dfn3_available() {
        models.push(settings::NoiseModel::Dfn3.as_str());
    }
    models
}

pub fn linux_shared_state_path() -> PathBuf {
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map_or_else(|| PathBuf::from("/tmp"), PathBuf::from);
    runtime_dir.join("clearcore_state")
}

pub fn bump_linux_shared_state_generation_at(path: &Path) -> io::Result<u32> {
    use std::io::{Read, Seek, SeekFrom};
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    let len = file.metadata()?.len();
    if len < 16 {
        file.set_len(16)?;
    }
    file.seek(SeekFrom::Start(8))?;
    let mut buf = [0u8; 4];
    file.read_exact(&mut buf)?;
    let current = u32::from_le_bytes(buf);
    let next = current.wrapping_add(1);
    file.seek(SeekFrom::Start(8))?;
    file.write_all(&next.to_le_bytes())?;
    file.flush()?;
    Ok(next)
}

pub struct ServiceDaemon {
    supervisor: EngineSupervisor,
    shutdown: bool,
    served_client_count: usize,
    profile_store: Option<ProfileStore>,
    /// What is stored on disk (valid v2 or outdated v1), what was applied and why not.
    voice: VoiceState,
    voice_samples: VoiceSampleManager,
    voice_intake: VoiceIntakeEngine,
    settings: settings::Settings,
    settings_path: Option<PathBuf>,
    model_dir: Option<PathBuf>,
    repo_root: Option<PathBuf>,
    /// Enrollment jobs, seams and the legacy-migration source (see `ipc_voice`).
    enrollment: ipc_voice::EnrollmentState,
}

/// Generic messages only: voice profiles are biometric data and neither their content nor the
/// received JSON may appear in a response, not even in an error.
const INVALID_PROFILE_MESSAGE: &str = "Invalid voice profile";
const PERSIST_FAILED_MESSAGE: &str = "Failed to persist voice profile";
const CLEAR_FAILED_MESSAGE: &str = "The active backend could not return to the neutral voice";
const APPLY_FAILED_MESSAGE: &str = "The active backend cannot apply this voice profile";
const NO_PROFILE_STORE_MESSAGE: &str = "Voice profile storage is not configured";

impl Default for ServiceDaemon {
    fn default() -> Self {
        Self::new()
    }
}

impl ServiceDaemon {
    #[must_use]
    pub fn new() -> Self {
        let model_dir = find_stateful_model_dir();
        let repo_root = find_repo_root();
        let mut supervisor = EngineSupervisor::default();
        configure_isolation_model(
            &mut supervisor,
            pdfnet3_dev_config::PdfNet3DevConfig::from_env(),
            realtime_noise_model::pdfnet3_bundle::load_isolation_archive,
        );
        // pDFNet3 Pro v7: the isolation model while a voice profile is applied.
        match realtime_noise_model::pdfnet3_bundle::load_v7_asset() {
            Ok(asset) => supervisor.set_v7_asset(Some(asset)),
            Err(error) => eprintln!(
                "pDFNet3 Pro v7 not loaded ({}); voice profiles run on the base isolation model",
                error.code()
            ),
        }
        let _ = supervisor.select_backend("auto", model_dir.as_deref(), repo_root.as_deref());
        let default_dir = VoiceSampleManager::default_dir();
        let voice_samples = VoiceSampleManager::load(&default_dir)
            .unwrap_or_else(|_| VoiceSampleManager::new(&default_dir));
        let default_dir_for_migration = default_dir.clone();
        let voice_intake = VoiceIntakeEngine::new(Some(default_dir));
        Self {
            supervisor,
            shutdown: false,
            served_client_count: 0,
            profile_store: None,
            voice: VoiceState::default(),
            voice_samples,
            voice_intake,
            settings: settings::Settings::default(),
            settings_path: None,
            model_dir,
            repo_root,
            enrollment: ipc_voice::EnrollmentState::from_env(Some(default_dir_for_migration)),
        }
    }

    #[must_use]
    pub fn with_supervisor(supervisor: EngineSupervisor) -> Self {
        let default_dir = VoiceSampleManager::default_dir();
        let voice_samples = VoiceSampleManager::load(&default_dir)
            .unwrap_or_else(|_| VoiceSampleManager::new(&default_dir));
        let voice_intake = VoiceIntakeEngine::new(Some(default_dir));
        let settings = settings::Settings {
            version: settings::SETTINGS_VERSION,
            preset: supervisor.dsp_preset(),
            backend: None,
            filter_intensity: 50,
            // The voice profile is opt-in: nothing is applied until `SetVoiceIsolation(true)`.
            voice_isolation_enabled: false,
            voice_isolation_intensity: 100,
            voice_leveler: supervisor.voice_leveler_intensity(),
            noise_model: if supervisor.base_dfn3() {
                settings::NoiseModel::Dfn3
            } else {
                settings::NoiseModel::IsolationV7
            },
        };
        Self {
            supervisor,
            shutdown: false,
            served_client_count: 0,
            profile_store: None,
            voice: VoiceState::default(),
            voice_samples,
            voice_intake,
            settings,
            settings_path: None,
            model_dir: None,
            repo_root: None,
            // Embedding/test seam: no legacy migration from `$HOME`.
            enrollment: ipc_voice::EnrollmentState::from_env(None),
        }
    }

    #[must_use]
    pub fn with_settings(settings: settings::Settings, settings_path: Option<PathBuf>) -> Self {
        let mut daemon = Self::new();
        daemon.supervisor.set_dsp_preset(settings.preset);
        daemon
            .supervisor
            .set_voice_leveler_intensity(settings.voice_leveler);
        daemon
            .supervisor
            .set_base_dfn3(settings.noise_model == settings::NoiseModel::Dfn3);
        daemon.settings = settings;
        daemon.settings_path = settings_path;
        if let Some(backend) = daemon.settings.backend.clone() {
            let _ = daemon.select_backend(&backend);
        } else if daemon.supervisor.base_dfn3() {
            let _ = daemon.select_backend("auto");
        }
        daemon
    }

    /// Whether the stored voice profile conditions the audio: the user turned the voice profile on
    /// AND the selected model isolates voices. With the original `DeepFilterNet3` the profile is
    /// never applied as isolation (it only sets the EQ of the virtual-mic filter).
    #[must_use]
    pub fn isolation_applies(&self) -> bool {
        self.settings.voice_isolation_enabled && self.settings.noise_model.isolates_voice()
    }

    /// Switches the neural model: persists it, reinstalls the daemon backend for the new model
    /// and re-applies (or withdraws) the voice profile. The virtual-mic filter follows through
    /// the shared-state generation bump (it re-reads `settings.json` between hops).
    pub fn set_noise_model(&mut self, model: settings::NoiseModel) -> bool {
        self.settings.noise_model = model;
        let persisted = settings::persist_settings(&self.settings, self.settings_path.as_deref());
        if self.supervisor.base_dfn3() != (model == settings::NoiseModel::Dfn3) {
            self.supervisor
                .set_base_dfn3(model == settings::NoiseModel::Dfn3);
            let request = self
                .settings
                .backend
                .clone()
                .unwrap_or_else(|| "auto".to_owned());
            let _ = self.select_backend(&request);
        }
        if let Some(store) = self.profile_store.as_ref() {
            // Refresh what is stored (a DFN3 boot never delivered it) without applying it twice.
            let apply = self.isolation_applies();
            if !apply {
                self.voice.load_and_apply(
                    &mut self.supervisor,
                    store,
                    false,
                    self.settings.voice_isolation_intensity,
                );
            }
        }
        bump_linux_shared_state_generation();
        persisted
    }

    /// Where `settings.json` is persisted (builder form, for daemons built `with_supervisor`).
    #[must_use]
    pub fn with_settings_path(mut self, path: PathBuf) -> Self {
        self.settings_path = Some(path);
        self
    }

    #[must_use]
    pub fn studio_control(&self) -> Arc<studio_dsp::StudioControl> {
        self.supervisor.studio_control()
    }

    #[must_use]
    pub fn settings(&self) -> settings::Settings {
        self.settings.clone()
    }

    /// Builds a daemon backed by `store` and activates the stored profile, if any.
    #[must_use]
    pub fn with_profile_store(store: ProfileStore) -> Self {
        let mut daemon = Self::new();
        daemon.attach_profile_store(store);
        daemon
    }

    /// Attaches `store` and loads its active profile, then tries to apply it to the engine.
    /// Fail-closed: a stored profile with insecure permissions, a broken integrity hash or an
    /// invalid payload activates nothing. A valid profile the backend cannot apply stays stored
    /// (the file is kept) and the audio stays neutral; the reason is exposed in the status.
    pub fn attach_profile_store(&mut self, store: ProfileStore) {
        self.voice = VoiceState::default();
        let apply = self.isolation_applies();
        self.voice.load_and_apply(
            &mut self.supervisor,
            &store,
            apply,
            self.settings.voice_isolation_intensity,
        );
        match self
            .voice
            .status_name(self.supervisor.active_conditioning_id())
        {
            "active" => log_info!(
                "VOICE_PROFILE",
                "Stored voice profile applied to the backend"
            ),
            "stored" => log_info!(
                "VOICE_PROFILE",
                "Stored voice profile present, but it is not applied (isolation disabled or backend rejected it)"
            ),
            "outdated" => log_warn!(
                "VOICE_PROFILE",
                "Stored voice profile is outdated (schema v1): regenerate it from the saved samples"
            ),
            _ if self.voice.error.is_some() => {
                log_warn!("VOICE_PROFILE", "Stored voice profile was not loaded");
                eprintln!(
                    "Stored voice profile was not loaded: it failed validation or has insecure permissions"
                );
            }
            _ => log_info!(
                "VOICE_PROFILE",
                "No active voice profile found in storage (neutral voice active)"
            ),
        }
        let dir = store.dir().to_path_buf();
        // One-shot migration of the pre-pipeline gallery (spec 6.3): legacy samples arrive
        // without audio (needs_reenroll). A failure never stops the daemon and logs no detail.
        if let Some(legacy) = self.enrollment.legacy_samples_dir.clone()
            && legacy != dir
            && voice_storage_migration::migrate_legacy_into_dir(&legacy, &dir).is_err()
        {
            log_warn!(
                "VOICE_PROFILE",
                "Legacy voice samples migration failed or skipped"
            );
            eprintln!("Legacy voice samples were not migrated");
        }
        self.voice_samples =
            VoiceSampleManager::load(&dir).unwrap_or_else(|_| VoiceSampleManager::new(&dir));
        log_info!(
            "VOICE_PROFILE",
            "Voice samples loaded: {} samples available",
            self.voice_samples.list_samples().len()
        );
        self.voice_intake = VoiceIntakeEngine::new(Some(dir));
        self.profile_store = Some(store);
    }

    /// Id of the voice profile actually applied to the engine, if any.
    #[must_use]
    pub fn active_voice_profile_id(&self) -> Option<&str> {
        self.supervisor.active_conditioning_id()
    }

    #[must_use]
    pub const fn supervisor(&self) -> &EngineSupervisor {
        &self.supervisor
    }

    pub fn supervisor_mut(&mut self) -> &mut EngineSupervisor {
        &mut self.supervisor
    }

    #[must_use]
    pub const fn voice_samples(&self) -> &VoiceSampleManager {
        &self.voice_samples
    }

    pub fn voice_samples_mut(&mut self) -> &mut VoiceSampleManager {
        &mut self.voice_samples
    }

    #[must_use]
    pub const fn voice_intake(&self) -> &VoiceIntakeEngine {
        &self.voice_intake
    }

    pub fn voice_intake_mut(&mut self) -> &mut VoiceIntakeEngine {
        &mut self.voice_intake
    }

    #[must_use]
    pub fn with_voice_managers(
        mut self,
        samples: VoiceSampleManager,
        intake: VoiceIntakeEngine,
    ) -> Self {
        self.voice_samples = samples;
        self.voice_intake = intake;
        self
    }

    #[must_use]
    pub const fn is_shutdown(&self) -> bool {
        self.shutdown
    }

    #[must_use]
    pub const fn served_client_count(&self) -> usize {
        self.served_client_count
    }

    /// Installs an already-built backend (test and embedding seam) and re-applies the stored
    /// voice profile to it, exactly like a `SetBackend` request does.
    pub fn install_backend(
        &mut self,
        backend: Box<dyn realtime_noise_model::InferenceBackend>,
        name: &str,
    ) {
        self.supervisor.set_backend(backend, name);
        self.reapply_stored_profile();
    }

    /// After a backend swap the supervisor only carries over the profile it had applied. Retry the
    /// stored one (a previous backend may have rejected it) and refresh the diagnostic.
    fn reapply_stored_profile(&mut self) {
        if !self.isolation_applies() {
            let _ = self.supervisor.apply_voice_conditioning(None);
            self.voice.applied = None;
            return;
        }
        reapply_stored_profile(
            &mut self.supervisor,
            self.profile_store.as_ref(),
            &mut self.voice,
            self.settings.voice_isolation_intensity,
        );
    }

    /// Resolves and installs a backend by name, then retries the stored voice profile on it.
    pub fn select_backend(&mut self, request: &str) -> BackendResolutionInfo {
        let intensity = self
            .isolation_applies()
            .then_some(self.settings.voice_isolation_intensity);
        select_backend_and_reapply(
            &mut self.supervisor,
            request,
            self.model_dir.as_deref(),
            self.repo_root.as_deref(),
            self.profile_store.as_ref(),
            &mut self.voice,
            intensity,
        )
    }

    pub fn set_model_dir(&mut self, path: PathBuf) {
        self.model_dir = Some(path);
    }

    pub fn set_repo_root(&mut self, path: PathBuf) {
        self.repo_root = Some(path);
    }

    #[must_use]
    pub fn model_dir(&self) -> Option<&Path> {
        self.model_dir.as_deref()
    }

    #[must_use]
    pub fn repo_root(&self) -> Option<&Path> {
        self.repo_root.as_deref()
    }

    /// Serves a control client connection stream until the client disconnects (EOF).
    /// Safe client disconnect: Daemon outlives UI disconnects and accepts subsequent client connections.
    ///
    /// Lines are read with a hard cap of `MAX_REQUEST_LINE_BYTES`: an oversized line is answered
    /// with `ENROLL_PAYLOAD_TOO_LARGE` and a non-UTF-8 line with a fixed parse error, and the
    /// connection keeps serving; any other read error ends the session. Finished enrollment jobs
    /// are drained (and applied on this thread) before every request.
    pub fn serve_client<R: BufRead, W: Write>(
        &mut self,
        mut reader: R,
        mut writer: W,
    ) -> io::Result<()> {
        self.served_client_count += 1;

        let mut line = String::new();
        loop {
            let resp_str = match read_line_limited(&mut reader, &mut line, MAX_REQUEST_LINE_BYTES) {
                Ok(LineRead::Eof) => return Ok(()),
                Ok(LineRead::Line) => {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    self.drain_enrollment_jobs();
                    // Same contract as `IpcServer::handle_line` (fixed parse error, version
                    // check, truncated request id), but the parsed request stays here so its
                    // audio can be wiped after the handler.
                    let resp = IpcRequest::from_json(trimmed).map_or_else(
                        |_| {
                            fixed_error_json(
                                IpcStatus::InvalidCommand,
                                "JSON_PARSE_ERROR",
                                "malformed request",
                            )
                        },
                        |mut request| {
                            let mut resp =
                                handle_request(&request, |cmd, _payload| self.handle_command(cmd));
                            wipe_request_audio(&mut request);
                            resp.request_id = truncate_request_id(&resp.request_id);
                            resp.to_json().unwrap_or_else(|_| "{}".to_owned())
                        },
                    );
                    // The line may carry raw PCM (base64): wipe it before the next read.
                    wipe_string(&mut line);
                    resp
                }
                Ok(LineRead::TooLong) => fixed_error_json(
                    IpcStatus::InvalidCommand,
                    ENROLL_PAYLOAD_TOO_LARGE,
                    "request line too large",
                ),
                Err(e) if is_invalid_utf8(&e) => fixed_error_json(
                    IpcStatus::InvalidCommand,
                    "JSON_PARSE_ERROR",
                    "malformed request",
                ),
                Err(e) => return Err(e),
            };
            writer.write_all(resp_str.as_bytes())?;
            writer.write_all(b"\n")?;
            writer.flush()?;
        }
    }

    fn handle_command(&mut self, cmd: &IpcCommand) -> IpcResponse {
        log_debug!(
            "DAEMON_IPC",
            "Handling command: {:?}",
            std::mem::discriminant(cmd)
        );
        match cmd {
            IpcCommand::GetStatus => {
                let status = self.supervisor.status();
                let mode_ipc = convert_engine_mode_to_ipc(status.active_mode);
                let preset_ipc = convert_dsp_preset_to_ipc(status.dsp_preset);
                let desc = self.supervisor.active_backend_descriptor();
                log_debug!(
                    "DAEMON_IPC",
                    "GetStatus: state={:?}, mode={:?}, backend={:?}, accelerated={}",
                    status.state,
                    mode_ipc,
                    self.supervisor.active_backend_name(),
                    self.supervisor.is_hardware_accelerated()
                );
                IpcResponse::success(
                    "status-resp",
                    json!({
                        "state": format!("{:?}", status.state),
                        "is_terminal": self.supervisor.is_terminal(),
                        "can_restart": self.supervisor.can_restart(),
                        "mode": mode_ipc,
                        "preset": preset_ipc,
                        "dsp_preset": preset_ipc,
                        "crash_count_15m": status.crash_count_15m,
                        "total_crashes": status.total_crashes,
                        // Voice profile fields describe the SERVICE's own backend: the
                        // profile is "applied" when that backend accepted it. The packaged
                        // audio path (filter-capi / helper) does not use it yet (stage 2).
                        // Reported in every mode, including Mute, Bypass and
                        // TerminalSafeState.
                        "active_voice_profile_id": self.supervisor.active_conditioning_id(),
                        "stored_voice_profile_id": self.voice.stored_id,
                        "voice_profile_selected": self.voice.stored_id.is_some(),
                        "is_voice_profile_active": self.supervisor.active_conditioning_id().is_some(),
                        "voice_profile_error": self.voice.error,
                        // Whether the live backend can apply a conditioned profile at all
                        // (`true` for the pDFNet3 Pro on tract and on OpenVINO, `false` on a
                        // base model without FiLM inputs).
                        "voice_profile_supported": self.supervisor.supports_voice_conditioning(),
                        // The APPLIED profile carries a calibrated microphone EQ.
                        "neural_eq_calibrated": self.supervisor.active_conditioning_has_eq(),
                        // Additive (profile schema v2, pDFNet3 Pro v3): the model the profile
                        // conditions, and whether the stored one is usable. `voice_profile_state`
                        // is `none`, `active`, `stored` (valid, not applied) or `outdated` (a v1
                        // FiLM profile: regenerate it from the saved samples, no re-recording).
                        "voice_profile_model_id": VoiceState::model_id(),
                        "voice_profile_model_label":
                            realtime_noise_model::voice_profile_v2::PDFNET3_PRO_V7_MODEL_LABEL,
                        // Additive: the model processing the audio now ("pdfnet3-pro-v7" while a
                        // v7 voice profile is applied, 240 ms of latency; else "pdfnet3-pro-v3").
                        "isolation_model_variant": self.supervisor.active_isolation_variant(),
                        "voice_profile_state": self
                            .voice
                            .status_name(self.supervisor.active_conditioning_id()),
                        "voice_profile_outdated": self.voice.outdated.is_some(),
                        "voice_profile_can_regenerate": self.voice.outdated.is_some()
                            && self.regenerable_speech_seconds()
                                >= ipc_voice::MIN_GROUP_SPEECH_SECONDS,
                        "voice_samples_count": self.voice_samples.list_samples().len(),
                        // A stored profile, not the obsolete averaged sample embedding.
                        "has_voice_profile": self.voice.stored_id.is_some(),
                        "intake_pending_count": self.voice_intake.list_pending().len(),
                        // Additive: enrollment jobs still running (ingest of a sample, build of
                        // a profile) as `{job_id, kind: "sample"|"profile", stage}`; `[]` when idle.
                        "active_enrollment_jobs": self.active_enrollment_jobs(),
                        "active_backend": self.supervisor.active_backend_name(),
                        "requested_backend": self.supervisor.requested_backend_name(),
                        "is_hardware_accelerated": self.supervisor.is_hardware_accelerated(),
                        "backend_runtime": desc.as_ref().map(|d| d.runtime),
                        "backend_device": self.supervisor.active_backend_device(),
                        // The isolation model of the live backend: "pdfnet3-pro" (bundled, the
                        // only production model), "pdfnet3-dev" (development override) or "none"
                        // when it is unavailable; the error is a fixed MODEL_* code, never a path.
                        "isolation_model": self.supervisor.isolation_model(),
                        "isolation_model_error": self.supervisor.isolation_model_error(),
                        // Why the last selection did not get what was requested (e.g. an
                        // OpenVINO device that failed to compile or missed the deadline, so the
                        // pDFNet3 Pro runs on tract); null when it did.
                        "backend_fallback": self
                            .supervisor
                            .last_resolution()
                            .is_some_and(|info| info.is_fallback),
                        "backend_fallback_reason": self
                            .supervisor
                            .last_resolution()
                            .and_then(|info| info.fallback_reason.clone()),
                        // The OpenVINO runtime this daemon would use: status is one of ok,
                        // not_found, incompatible_version, load_failed, npu_plugin_missing,
                        // npu_device_unavailable (probed once per process).
                        "openvino_runtime": openvino_runtime_status(),
                        // Development override only: "pdfnet3-dev" while CLEARCORE_DEV_PDFNET3_*
                        // drives the live backend, "base" otherwise (kept for older clients).
                        "dev_base_model": self.supervisor.dev_base_model(),
                        "dev_base_model_error": self.supervisor.dev_base_model_error(),
                        "filter_intensity": self.settings.filter_intensity,
                        "voice_isolation_enabled": self.settings.voice_isolation_enabled,
                        "voice_isolation_intensity": self.settings.voice_isolation_intensity,
                        "voice_leveler": self.settings.voice_leveler,
                        "voice_leveler_intensity": self.settings.voice_leveler,
                        // Additive (beta.4): the selected neural model ("isolation-v7" or
                        // "dfn3"), the models this build offers, and whether the stored voice
                        // profile is used for its EQ only (DeepFilterNet3: no isolation).
                        "noise_model": self.settings.noise_model.as_str(),
                        "noise_models_available": available_noise_models(),
                        "voice_isolation_available": self.settings.noise_model.isolates_voice(),
                        "voice_profile_eq_only": !self.settings.noise_model.isolates_voice()
                            && self.voice.stored_id.is_some(),
                    }),
                )
            }
            IpcCommand::SetMode(ipc_mode) => {
                let engine_mode = convert_ipc_mode_to_engine(*ipc_mode);
                log_info!("DAEMON_IPC", "SetMode: switching mode to {:?}", ipc_mode);
                self.supervisor.set_mode(engine_mode);
                IpcResponse::success(
                    "set-mode-resp",
                    json!({
                        "mode": ipc_mode,
                        "success": true,
                    }),
                )
            }
            IpcCommand::SetBackend(payload) => {
                let req_name = payload.as_str();
                log_info!("DAEMON_IPC", "SetBackend requested: '{req_name}'");
                let intensity = self
                    .isolation_applies()
                    .then_some(self.settings.voice_isolation_intensity);
                let info = select_backend_and_reapply(
                    &mut self.supervisor,
                    req_name,
                    self.model_dir.as_deref(),
                    self.repo_root.as_deref(),
                    self.profile_store.as_ref(),
                    &mut self.voice,
                    intensity,
                );
                log_info!(
                    "DAEMON_IPC",
                    "SetBackend resolved: requested='{}', active='{}', device='{}', runtime='{}', accelerated={}, fallback={}",
                    req_name,
                    info.name,
                    info.device,
                    info.runtime,
                    info.is_hardware_accelerated,
                    info.is_fallback
                );
                self.settings.backend = Some(req_name.to_string());
                let persisted =
                    settings::persist_settings(&self.settings, self.settings_path.as_deref());
                IpcResponse::success(
                    "set-backend-resp",
                    json!({
                        "success": true,
                        "requested_backend": req_name,
                        "active_backend": info.name,
                        "is_hardware_accelerated": info.is_hardware_accelerated,
                        "device": info.device,
                        "runtime": info.runtime,
                        "fallback": info.is_fallback,
                        "fallback_reason": info.fallback_reason,
                        "persisted": persisted,
                    }),
                )
            }
            IpcCommand::GetBackend => {
                let desc = self.supervisor.active_backend_descriptor();
                log_debug!(
                    "DAEMON_IPC",
                    "GetBackend: active={}, device={:?}",
                    self.supervisor.active_backend_name(),
                    self.supervisor.active_backend_device()
                );
                IpcResponse::success(
                    "get-backend-resp",
                    json!({
                        "active_backend": self.supervisor.active_backend_name(),
                        "requested_backend": self.supervisor.requested_backend_name(),
                        "is_hardware_accelerated": self.supervisor.is_hardware_accelerated(),
                        "backend_runtime": desc.as_ref().map(|d| d.runtime),
                        "backend_device": self.supervisor.active_backend_device(),
                    }),
                )
            }
            IpcCommand::SetPreset(ipc_preset) => {
                let dsp_preset = convert_ipc_preset_to_dsp(*ipc_preset);
                log_info!(
                    "DAEMON_IPC",
                    "SetPreset: setting DSP preset to {:?}",
                    ipc_preset
                );
                self.supervisor.set_dsp_preset(dsp_preset);
                self.settings.preset = dsp_preset;
                let persisted =
                    settings::persist_settings(&self.settings, self.settings_path.as_deref());
                IpcResponse::success(
                    "set-preset-resp",
                    json!({
                        "preset": ipc_preset,
                        "dsp_preset": ipc_preset,
                        "success": true,
                        "persisted": persisted,
                    }),
                )
            }
            IpcCommand::GetPreset => {
                let preset_ipc = convert_dsp_preset_to_ipc(self.supervisor.dsp_preset());
                IpcResponse::success(
                    "get-preset-resp",
                    json!({
                        "preset": preset_ipc,
                        "dsp_preset": preset_ipc,
                    }),
                )
            }
            IpcCommand::RestartGeneration => match self.supervisor.reset() {
                Ok(()) => {
                    log_info!(
                        "DAEMON_IPC",
                        "RestartGeneration: supervisor reset succeeded"
                    );
                    IpcResponse::success(
                        "restart-resp",
                        json!({"restarted": true, "state": "Running"}),
                    )
                }
                Err(err) => {
                    log_error!("DAEMON_IPC", "RestartGeneration failed: {err}");
                    IpcResponse::error(
                        "restart-resp",
                        IpcStatus::InternalError,
                        "RESTART_FAILED",
                        err.to_string(),
                    )
                }
            },
            IpcCommand::GetDiagnostics => {
                let diag = self.supervisor.diagnostics();
                let preset_ipc = convert_dsp_preset_to_ipc(self.supervisor.dsp_preset());
                IpcResponse::success(
                    "diagnostics-resp",
                    json!({
                        "diagnostics": diag,
                        "total_crashes": self.supervisor.status().total_crashes,
                        "preset": preset_ipc,
                        "dsp_preset": preset_ipc,
                    }),
                )
            }
            IpcCommand::SetVoiceProfile { profile_json } => {
                // A running build must not override a profile chosen after it started.
                log_info!("DAEMON_IPC", "SetVoiceProfile received");
                self.enrollment.bump_generation();
                self.set_voice_profile_json(profile_json)
            }
            IpcCommand::ClearVoiceProfile => {
                // A running build must not revive a cleared profile.
                log_info!(
                    "DAEMON_IPC",
                    "ClearVoiceProfile received: resetting to neutral voice"
                );
                self.enrollment.bump_generation();
                let resp = clear_voice_profile(
                    &mut self.supervisor,
                    self.profile_store.as_ref(),
                    &mut self.voice,
                );
                bump_linux_shared_state_generation();
                resp
            }
            IpcCommand::ListVoiceSamples => {
                let resp = self.list_voice_samples();
                log_debug!(
                    "DAEMON_IPC",
                    "ListVoiceSamples: returning sample count {}",
                    self.voice_samples.list_samples().len()
                );
                resp
            }
            IpcCommand::AddVoiceSample {
                name,
                pcm_f32_le_b64,
                sample_rate,
                device_label,
                device_id_hash,
            } => {
                log_info!(
                    "DAEMON_IPC",
                    "AddVoiceSample received: name='{name}', rate={sample_rate}, label='{device_label}', hash='{device_id_hash}'"
                );
                self.add_voice_sample(
                    name,
                    pcm_f32_le_b64,
                    *sample_rate,
                    device_label,
                    device_id_hash,
                )
            }
            IpcCommand::BuildVoiceProfile { name } => {
                log_info!("DAEMON_IPC", "BuildVoiceProfile received: name='{name}'");
                self.build_voice_profile(name)
            }
            IpcCommand::GetEnrollmentJob { job_id } => {
                log_debug!(
                    "DAEMON_IPC",
                    "GetEnrollmentJob queried for job_id='{job_id}'"
                );
                self.get_enrollment_job(job_id)
            }
            IpcCommand::DeleteVoiceSample { id } => {
                log_info!("DAEMON_IPC", "DeleteVoiceSample received for id='{id}'");
                match self.voice_samples.delete_sample(id, true) {
                    // The WAV goes with the sample (confined to `samples/`); the client rebuilds.
                    // A build that may have read the deleted audio is made stale.
                    Ok(deleted) => {
                        if deleted {
                            self.enrollment.bump_generation();
                        }
                        IpcResponse::success(
                            "delete-voice-sample-resp",
                            json!({
                                "success": true,
                                "deleted": deleted,
                                "has_profile": self.voice.stored_id.is_some(),
                            }),
                        )
                    }
                    Err(_) => IpcResponse::internal_error(
                        "delete-voice-sample-resp",
                        "Failed to delete voice sample",
                    ),
                }
            }
            // Deprecated (spec 5): it exposed the obsolete averaged embedding. Kept answering a
            // fixed error until the command is removed from the protocol.
            IpcCommand::GetVoiceProfileEmbedding => IpcResponse::error(
                "get-voice-profile-embedding-resp",
                IpcStatus::InvalidCommand,
                "DEPRECATED",
                "deprecated",
            ),
            IpcCommand::ListIntakeSuggestions => {
                let pending = self.voice_intake.list_pending();
                let suggestions_json: Vec<_> = pending
                    .iter()
                    .map(|t| {
                        json!({
                            "id": t.id,
                            "timestamp": t.timestamp,
                            "duration_secs": t.duration_secs,
                            "snr": t.snr,
                            "speech_seconds": t.speech_seconds,
                            "device_label": t.device_label,
                        })
                    })
                    .collect();
                IpcResponse::success(
                    "list-intake-suggestions-resp",
                    json!({
                        "suggestions": suggestions_json,
                        "count": pending.len(),
                    }),
                )
            }
            IpcCommand::AddIntakeSuggestion { take_json } => self.add_intake_suggestion(take_json),
            IpcCommand::ApproveIntakeSuggestion { id, name } => {
                self.approve_intake_suggestion(id, name.as_deref())
            }
            IpcCommand::DiscardIntakeSuggestion { id } => {
                match self.voice_intake.discard_take(id) {
                    Ok(true) => IpcResponse::success(
                        "discard-intake-suggestion-resp",
                        json!({
                            "success": true,
                            "discarded": true,
                        }),
                    ),
                    Ok(false) => IpcResponse::success(
                        "discard-intake-suggestion-resp",
                        json!({
                            "success": true,
                            "discarded": false,
                        }),
                    ),
                    Err(_) => IpcResponse::internal_error(
                        "discard-intake-suggestion-resp",
                        "Failed to discard intake suggestion",
                    ),
                }
            }
            IpcCommand::SetFilterIntensity { intensity } => {
                let clamped = (*intensity).min(100);
                log_info!("DAEMON_IPC", "SetFilterIntensity received: {clamped}%");
                self.settings.filter_intensity = clamped;
                let persisted =
                    settings::persist_settings(&self.settings, self.settings_path.as_deref());
                let beta = settings::intensity_to_post_filter_beta(clamped);
                IpcResponse::success(
                    "set-filter-intensity-resp",
                    json!({
                        "filter_intensity": clamped,
                        "post_filter_beta": beta,
                        "success": true,
                        "persisted": persisted,
                    }),
                )
            }
            IpcCommand::SetVoiceIsolation { enabled } => {
                let enabled = *enabled;
                log_info!("DAEMON_IPC", "SetVoiceIsolation received: {enabled}");
                self.settings.voice_isolation_enabled = enabled;
                let persisted =
                    settings::persist_settings(&self.settings, self.settings_path.as_deref());
                if self.isolation_applies() {
                    self.reapply_stored_profile();
                } else {
                    let _ = self.supervisor.apply_voice_conditioning(None);
                    self.voice.applied = None;
                }
                bump_linux_shared_state_generation();
                IpcResponse::success(
                    "set-voice-isolation-resp",
                    json!({
                        "voice_isolation_enabled": enabled,
                        "is_voice_profile_active": self.supervisor.active_conditioning_id().is_some(),
                        "success": true,
                        "persisted": persisted,
                    }),
                )
            }
            IpcCommand::SetVoiceIsolationIntensity { intensity } => {
                let clamped = (*intensity).min(100);
                log_info!(
                    "DAEMON_IPC",
                    "SetVoiceIsolationIntensity received: {clamped}%"
                );
                self.settings.voice_isolation_intensity = clamped;
                let persisted =
                    settings::persist_settings(&self.settings, self.settings_path.as_deref());
                if self.isolation_applies() {
                    self.reapply_stored_profile();
                }
                bump_linux_shared_state_generation();
                IpcResponse::success(
                    "set-voice-isolation-intensity-resp",
                    json!({
                        "intensity": clamped,
                        "voice_isolation_intensity": clamped,
                        "is_voice_profile_active": self.supervisor.active_conditioning_id().is_some(),
                        "success": true,
                        "persisted": persisted,
                    }),
                )
            }
            IpcCommand::SetVoiceLeveler { intensity } => {
                let clamped = (*intensity).min(100);
                log_info!("DAEMON_IPC", "SetVoiceLeveler received: {clamped}%");
                self.supervisor.set_voice_leveler_intensity(clamped);
                self.settings.voice_leveler = clamped;
                let persisted =
                    settings::persist_settings(&self.settings, self.settings_path.as_deref());
                IpcResponse::success(
                    "set-voice-leveler-resp",
                    json!({
                        "intensity": clamped,
                        "voice_leveler": clamped,
                        "voice_leveler_intensity": clamped,
                        "success": true,
                        "persisted": persisted,
                    }),
                )
            }
            IpcCommand::SetNoiseModel { model } => {
                let Some(parsed) = settings::NoiseModel::parse(model) else {
                    return IpcResponse::invalid_command(
                        "set-noise-model-resp",
                        "Unknown noise model (expected isolation-v7 or dfn3)",
                    );
                };
                if parsed == settings::NoiseModel::Dfn3
                    && self.settings.noise_model != parsed
                    && !dfn3_available()
                {
                    return IpcResponse::error(
                        "set-noise-model-resp",
                        IpcStatus::InternalError,
                        "MODEL_NOT_FOUND",
                        "DeepFilterNet3 model files (models/stateful) not found",
                    );
                }
                log_info!("DAEMON_IPC", "SetNoiseModel received: {}", parsed.as_str());
                let persisted = self.set_noise_model(parsed);
                IpcResponse::success(
                    "set-noise-model-resp",
                    json!({
                        "success": true,
                        "noise_model": parsed.as_str(),
                        "isolation_model_variant": self.supervisor.active_isolation_variant(),
                        "active_backend": self.supervisor.active_backend_name(),
                        "is_voice_profile_active": self.supervisor.active_conditioning_id().is_some(),
                        "persisted": persisted,
                    }),
                )
            }
            IpcCommand::Shutdown => {
                log_info!(
                    "DAEMON_IPC",
                    "Shutdown command received: initiating clean daemon termination"
                );
                self.shutdown = true;
                IpcResponse::success("shutdown-resp", json!({"shutdown": true}))
            }
        }
    }
}

/// Serialized error response with a fixed code and message (never request bytes).
fn fixed_error_json(status: IpcStatus, code: &str, message: &str) -> String {
    IpcResponse::error("unknown", status, code, message)
        .to_json()
        .unwrap_or_else(|_| "{}".to_owned())
}

/// Zeroes the audio-carrying fields of a parsed request (`AddVoiceSample` base64 PCM and the
/// `AddIntakeSuggestion` take JSON) once the handler is done.
///
/// Best effort, honestly bounded: copies this code does not own cannot be wiped — buffers that
/// `read_line_limited` dropped while growing or discarding a line, and any intermediate buffers
/// serde allocates while unescaping strings. The decoded PCM itself is zeroed by the handlers.
fn wipe_request_audio(request: &mut IpcRequest) {
    match &mut request.command {
        IpcCommand::AddVoiceSample { pcm_f32_le_b64, .. } => wipe_string(pcm_f32_le_b64),
        IpcCommand::AddIntakeSuggestion { take_json } => wipe_string(take_json),
        _ => {}
    }
}

/// Overwrites the string's bytes with zeros and leaves it empty.
fn wipe_string(text: &mut String) {
    let mut bytes = std::mem::take(text).into_bytes();
    bytes.fill(0);
    // Keeps the zeroing from being optimized away as a dead store.
    std::hint::black_box(&bytes);
}

/// Why [`ServiceDaemon::apply_profile`] refused a profile; carries no payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApplyError {
    /// No `ProfileStore` is attached, so nothing could survive a restart.
    NoStore,
    /// The active backend rejected the profile; engine and disk are unchanged.
    NotApplicable,
    /// Persisting failed; the engine was put back on the previous profile.
    PersistFailed,
}

impl ServiceDaemon {
    /// Transaction: apply to the engine, persist; if persisting fails the engine goes back to the
    /// previous profile, so the applied state never diverges from what survives a restart. Used by
    /// `SetVoiceProfile` (after `from_json`) and by the drained `BuildVoiceProfile` jobs.
    pub(crate) fn apply_profile(&mut self, profile: &VoiceProfileV2) -> Result<(), ApplyError> {
        let Some(store) = self.profile_store.as_ref() else {
            return Err(ApplyError::NoStore);
        };
        let previous = self.voice.applied.clone();
        let conditioning =
            VoiceConditioning::from_profile(profile, self.settings.voice_isolation_intensity)
                .map_err(|_| ApplyError::NotApplicable)?;
        // With the original DeepFilterNet3 the profile is only stored (its EQ is used by the
        // virtual-mic filter): the backend has no speaker inputs and is never asked to take it.
        if self.settings.noise_model.isolates_voice() {
            if self
                .supervisor
                .apply_voice_conditioning(Some(&conditioning))
                .is_err()
            {
                return Err(ApplyError::NotApplicable);
            }
            self.voice.applied = Some(conditioning);
        }
        if !self.isolation_applies() {
            let _ = self.supervisor.apply_voice_conditioning(None);
            self.voice.applied = None;
        }
        if store.save_active_v2(profile).is_err() {
            self.voice.restore(&mut self.supervisor, previous);
            return Err(ApplyError::PersistFailed);
        }
        self.voice.stored_id = Some(profile.id.clone());
        self.voice.outdated = None;
        self.voice.error = None;
        bump_linux_shared_state_generation();
        Ok(())
    }

    /// JSON entry point of the transaction (`SetVoiceProfile`). A v1 (`FiLM`) document is refused
    /// with `ENROLL_PROFILE_OUTDATED`: it cannot condition the pDFNet3 Pro v3.
    fn set_voice_profile_json(&mut self, profile_json: &str) -> IpcResponse {
        const REQUEST_ID: &str = "set-voice-profile-resp";
        if self.profile_store.is_none() {
            return IpcResponse::error(
                REQUEST_ID,
                IpcStatus::InternalError,
                "NO_PROFILE_STORE",
                NO_PROFILE_STORE_MESSAGE,
            );
        }
        let profile = match StoredProfile::from_json(profile_json) {
            Ok(StoredProfile::Current(profile)) => profile,
            Ok(StoredProfile::Outdated(_)) => {
                return ipc_voice::enroll_error(REQUEST_ID, &EnrollError::ProfileOutdated);
            }
            Err(_) => return IpcResponse::invalid_command(REQUEST_ID, INVALID_PROFILE_MESSAGE),
        };
        match self.apply_profile(&profile) {
            Ok(()) => IpcResponse::success(
                REQUEST_ID,
                json!({"active_voice_profile_id": self.supervisor.active_conditioning_id()}),
            ),
            Err(ApplyError::NoStore) => IpcResponse::error(
                REQUEST_ID,
                IpcStatus::InternalError,
                "NO_PROFILE_STORE",
                NO_PROFILE_STORE_MESSAGE,
            ),
            Err(ApplyError::NotApplicable) => IpcResponse::error(
                REQUEST_ID,
                IpcStatus::InternalError,
                "VOICE_PROFILE_NOT_APPLICABLE",
                APPLY_FAILED_MESSAGE,
            ),
            Err(ApplyError::PersistFailed) => {
                IpcResponse::internal_error(REQUEST_ID, PERSIST_FAILED_MESSAGE)
            }
        }
    }
}

fn clear_voice_profile(
    supervisor: &mut EngineSupervisor,
    store: Option<&ProfileStore>,
    voice: &mut VoiceState,
) -> IpcResponse {
    const REQUEST_ID: &str = "clear-voice-profile-resp";
    let previous = voice.applied.clone();
    if supervisor.apply_voice_conditioning(None).is_err() {
        // The engine keeps the profile: leave disk and reported state untouched.
        return IpcResponse::error(
            REQUEST_ID,
            IpcStatus::InternalError,
            "VOICE_PROFILE_CLEAR_FAILED",
            CLEAR_FAILED_MESSAGE,
        );
    }
    voice.applied = None;
    if let Some(store) = store
        && store.clear_active().is_err()
    {
        voice.restore(supervisor, previous);
        return IpcResponse::internal_error(REQUEST_ID, PERSIST_FAILED_MESSAGE);
    }
    voice.stored_id = None;
    voice.outdated = None;
    voice.error = None;
    IpcResponse::success(REQUEST_ID, json!({"active_voice_profile_id": null}))
}

/// Makes the pDFNet3 the ONLY isolation model of the daemon (production policy).
///
/// The bundled pDFNet3 Pro (`<models>/pdfnet3/`, hash pinned in the model crate) is loaded by
/// default. `CLEARCORE_DEV_PDFNET3_*` remains a development override: when set it replaces the
/// bundled model, and an invalid override is an error (never a silent switch to another model).
/// Any failure is logged with a fixed code and reported by `GetStatus`
/// (`isolation_model_error`); no backend is installed and nothing falls back to the base `DFNet3`.
fn configure_isolation_model(
    supervisor: &mut EngineSupervisor,
    config: Result<Option<pdfnet3_dev_config::PdfNet3DevConfig>, &'static str>,
    bundled: impl FnOnce() -> Result<
        realtime_noise_model::PdfNet3DevArchive,
        realtime_noise_model::BundledModelError,
    >,
) {
    let loaded = match config {
        Ok(None) => bundled().map_err(realtime_noise_model::BundledModelError::code),
        Ok(Some(config)) => {
            let archive = realtime_noise_model::PdfNet3DevArchive::read(
                &config.archive_path,
                &config.expected_sha256,
            );
            if let Err(error) = archive {
                supervisor.set_dev_base_model_error(Some(error.code()));
            }
            archive.map_err(realtime_noise_model::PdfNet3DevError::model_code)
        }
        Err(code) => {
            supervisor.set_dev_base_model_error(Some(code));
            Err(code.strip_prefix("DEV_").unwrap_or(code))
        }
    };
    match &loaded {
        Ok(archive) if archive.asset_id() == realtime_noise_model::PDFNET3_DEV_ASSET_ID => {
            eprintln!(
                "DEVELOPMENT MODEL: the pDFNet3 given by CLEARCORE_DEV_PDFNET3_* replaces the \
                 bundled pDFNet3 Pro"
            );
        }
        Ok(_) => eprintln!("Isolation model: bundled pDFNet3 Pro"),
        Err(code) => eprintln!("Isolation model unavailable ({code}); no fallback model is loaded"),
    }
    supervisor.require_isolation_model(loaded);
}

/// `GetStatus.openvino_runtime`: the cached probe of the `OpenVINO` runtime.
fn openvino_runtime_status() -> serde_json::Value {
    let probe = realtime_noise_runtime_openvino::probe_runtime_cached();
    json!({
        "status": probe.state.code(),
        "usable": probe.state.is_usable(),
        "message": probe.message,
        "version": probe.version,
        "library": probe.library.as_ref().map(|path| path.display().to_string()),
        "source": probe.source.map(realtime_noise_runtime_openvino::LibrarySource::as_str),
        "devices": probe.devices,
        "npu_hardware": probe.npu_hardware,
    })
}

/// Single path for every backend selection (IPC `SetBackend` and `ServiceDaemon::select_backend`).
/// `voice_isolation_intensity` is `Some(intensity)` when voice isolation is enabled.
fn select_backend_and_reapply(
    supervisor: &mut EngineSupervisor,
    request: &str,
    model_dir: Option<&Path>,
    repo_root: Option<&Path>,
    store: Option<&ProfileStore>,
    voice: &mut VoiceState,
    voice_isolation_intensity: Option<u8>,
) -> BackendResolutionInfo {
    let info = supervisor.select_backend(request, model_dir, repo_root);
    if let Some(intensity) = voice_isolation_intensity {
        reapply_stored_profile(supervisor, store, voice, intensity);
    } else {
        let _ = supervisor.apply_voice_conditioning(None);
        voice.applied = None;
    }
    info
}

fn reapply_stored_profile(
    supervisor: &mut EngineSupervisor,
    store: Option<&ProfileStore>,
    voice: &mut VoiceState,
    intensity: u8,
) {
    let Some(store) = store else {
        return;
    };
    voice.load_and_apply(supervisor, store, true, intensity);
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn audio_fields_of_a_parsed_request_are_wiped() {
        let mut add = IpcRequest::new(
            IpcCommand::AddVoiceSample {
                name: "n".into(),
                pcm_f32_le_b64: "AAAAAAAA".into(),
                sample_rate: 48_000,
                device_label: "Mic".into(),
                device_id_hash: "h".into(),
            },
            json!({}),
        );
        wipe_request_audio(&mut add);
        let IpcCommand::AddVoiceSample { pcm_f32_le_b64, .. } = &add.command else {
            panic!("variant changed");
        };
        assert!(pcm_f32_le_b64.is_empty());

        let mut take = IpcRequest::new(
            IpcCommand::AddIntakeSuggestion {
                take_json: "{\"pcm_f32_le_b64\":\"AAAA\"}".into(),
            },
            json!({}),
        );
        wipe_request_audio(&mut take);
        let IpcCommand::AddIntakeSuggestion { take_json } = &take.command else {
            panic!("variant changed");
        };
        assert!(take_json.is_empty());
    }

    fn repository_models() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../models")
    }

    fn bundled_from(
        dirs: Vec<PathBuf>,
    ) -> impl FnOnce() -> Result<
        realtime_noise_model::PdfNet3DevArchive,
        realtime_noise_model::BundledModelError,
    > {
        move || realtime_noise_model::pdfnet3_bundle::load_isolation_archive_from(&dirs)
    }

    fn status_with(
        config: Result<Option<pdfnet3_dev_config::PdfNet3DevConfig>, &'static str>,
        dirs: Vec<PathBuf>,
        request: &str,
    ) -> serde_json::Value {
        let mut supervisor = EngineSupervisor::default();
        configure_isolation_model(&mut supervisor, config, bundled_from(dirs));
        let _ = supervisor.select_backend(request, None, None);
        let mut daemon = ServiceDaemon::with_supervisor(supervisor);
        daemon.handle_command(&IpcCommand::GetStatus).payload
    }

    fn dev_status(
        config: Result<Option<pdfnet3_dev_config::PdfNet3DevConfig>, &'static str>,
    ) -> serde_json::Value {
        // An empty bundle directory: only the development override can provide a model.
        status_with(config, Vec::new(), "tract")
    }

    #[test]
    fn the_bundled_pdfnet3_pro_is_the_default_model_for_every_request() {
        for request in ["auto", "tract", "openvino-npu", "tensorrt"] {
            let status = status_with(Ok(None), vec![repository_models()], request);
            assert_eq!(status["isolation_model"], "pdfnet3-pro", "{request}");
            assert_eq!(status["isolation_model_error"], serde_json::Value::Null);
            if request == "openvino-npu" && status["active_backend"] == "openvino-npu" {
                // Host with a working OpenVINO NPU: the Pro runs there.
                assert_eq!(status["backend_fallback"], false);
                assert_eq!(status["backend_fallback_reason"], serde_json::Value::Null);
            } else {
                assert_eq!(status["active_backend"], "tract", "{request}");
            }
            if request == "openvino-npu" && status["active_backend"] == "tract" {
                assert_eq!(status["backend_fallback"], true);
                assert!(status["backend_fallback_reason"].is_string(), "{status}");
            }
            if request == "auto" || request == "tract" {
                assert_eq!(status["backend_fallback"], false);
                assert_eq!(status["backend_fallback_reason"], serde_json::Value::Null);
            }
            assert!(status["openvino_runtime"]["status"].is_string(), "{status}");
            assert_eq!(status["voice_profile_supported"], true, "{request}");
            assert_eq!(status["dev_base_model"], "base");
            assert_eq!(status["dev_base_model_error"], serde_json::Value::Null);
        }
    }

    #[test]
    fn a_missing_bundle_reports_an_error_and_never_falls_back() {
        let status = dev_status(Ok(None));
        assert_eq!(status["isolation_model"], "none");
        assert_eq!(status["isolation_model_error"], "MODEL_ASSET_NOT_FOUND");
        assert_eq!(status["active_backend"], "none");
        assert_eq!(status["voice_profile_supported"], false);
    }

    #[test]
    fn a_tampered_bundle_reports_a_hash_mismatch_and_never_falls_back() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("pdfnet3");
        std::fs::create_dir_all(&bundle).unwrap();
        std::fs::write(
            bundle.join(realtime_noise_model::pdfnet3_bundle::PDFNET3_PRO_V3_FULL_FILE),
            b"not the pinned archive",
        )
        .unwrap();
        let status = status_with(
            Ok(None),
            vec![dir.path().to_path_buf(), repository_models()],
            "auto",
        );
        assert_eq!(status["isolation_model"], "none");
        assert_eq!(status["isolation_model_error"], "MODEL_HASH_MISMATCH");
        assert_eq!(status["active_backend"], "none");
        assert_eq!(status["voice_profile_supported"], false);
        assert!(
            !status
                .to_string()
                .contains(&dir.path().display().to_string())
        );
    }

    fn daemon_with(dirs: Vec<PathBuf>) -> ServiceDaemon {
        let mut supervisor = EngineSupervisor::default();
        configure_isolation_model(&mut supervisor, Ok(None), bundled_from(dirs));
        let _ = supervisor.select_backend("auto", None, None);
        ServiceDaemon::with_supervisor(supervisor)
    }

    #[test]
    fn without_the_model_a_profile_build_is_refused_up_front_and_no_denoiser_exists() {
        let mut daemon = daemon_with(Vec::new());
        let resp = daemon.handle_command(&IpcCommand::BuildVoiceProfile { name: "n".into() });
        assert_eq!(
            resp.error.as_ref().map(|e| e.code.as_str()),
            Some("ENROLL_BACKEND_UNSUPPORTED"),
            "{resp:?}"
        );
        assert!(
            daemon.make_denoiser().is_none(),
            "no base DFNet3 denoiser behind the missing pDFNet3"
        );
    }

    #[test]
    fn the_enrollment_denoiser_is_the_bundled_pro_in_neutral_conditioning() {
        let daemon = daemon_with(vec![repository_models()]);
        let mut denoiser = daemon.make_denoiser().expect("pDFNet3 Pro denoiser");
        let input: Vec<f32> = (0..24_000_u16)
            .map(|n| (f32::from(n) * 0.0291).sin() * 0.3)
            .collect();
        let out = denoiser.denoise(&input).expect("denoise");
        assert_eq!(out.len(), input.len());
        assert!(out.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn a_bad_dev_configuration_reports_a_code_and_loads_no_model() {
        let status = status_with(
            Err(pdfnet3_dev_config::CONFIG_INCOMPLETE),
            vec![repository_models()],
            "tract",
        );
        assert_eq!(status["isolation_model"], "none");
        assert_eq!(status["isolation_model_error"], "MODEL_CONFIG_INCOMPLETE");
        assert_eq!(
            status["dev_base_model_error"],
            "DEV_MODEL_CONFIG_INCOMPLETE"
        );
        assert_eq!(status["voice_profile_supported"], false);
    }

    #[test]
    fn a_missing_or_tampered_dev_archive_is_reported_without_its_path() {
        let missing = dev_status(Ok(Some(pdfnet3_dev_config::PdfNet3DevConfig {
            archive_path: PathBuf::from("/nonexistent/clearcore-secret/pdfnet3.tar.gz"),
            expected_sha256: "ab".repeat(32),
        })));
        assert_eq!(missing["dev_base_model"], "base");
        assert_eq!(
            missing["dev_base_model_error"],
            "DEV_MODEL_ASSET_UNREADABLE"
        );
        assert_eq!(missing["isolation_model_error"], "MODEL_ASSET_UNREADABLE");
        assert!(!missing.to_string().contains("clearcore-secret"));

        let dir = std::env::temp_dir().join(format!("cc-pdfnet3-dev-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tampered.tar.gz");
        std::fs::write(&path, b"not the pinned archive").unwrap();
        let tampered = dev_status(Ok(Some(pdfnet3_dev_config::PdfNet3DevConfig {
            archive_path: path,
            expected_sha256: "ab".repeat(32),
        })));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(tampered["dev_base_model"], "base");
        assert_eq!(tampered["dev_base_model_error"], "DEV_MODEL_HASH_MISMATCH");
        assert_eq!(tampered["isolation_model"], "none");
    }

    #[test]
    fn test_bump_linux_shared_state_generation() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("clearcore_state");

        // First bump on non-existent file creates 16-byte file with generation = 1
        let gen1 = bump_linux_shared_state_generation_at(&path).expect("bump 1");
        assert_eq!(gen1, 1);
        let meta = std::fs::metadata(&path).expect("metadata");
        assert_eq!(meta.len(), 16);

        // Second bump increments to 2
        let gen2 = bump_linux_shared_state_generation_at(&path).expect("bump 2");
        assert_eq!(gen2, 2);

        // Pre-fill generation with u32::MAX to test wrapping
        {
            use std::io::{Seek, SeekFrom, Write};
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .expect("open");
            file.seek(SeekFrom::Start(8)).expect("seek");
            file.write_all(&u32::MAX.to_le_bytes()).expect("write");
        }
        let gen3 = bump_linux_shared_state_generation_at(&path).expect("bump 3");
        assert_eq!(gen3, 0); // Wrapped around to 0
    }
}
