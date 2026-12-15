#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use realtime_noise_contracts::AudioFrame;
use realtime_noise_ipc::{IpcCommand, IpcRequest, IpcResponse, IpcStatus};
use realtime_noise_model::{
    ACTIVE_PROFILE_FILE_NAME, BackendDescriptor, BandGains, InferenceBackend, InferenceError,
    ProcessedFrame, ProfileStore, SpeakerConditioning, SpeakerEmbedding, StoredProfile,
    VoiceProfile, VoiceProfileV2, reject_unsupported_voice_profile,
};
use realtime_noise_service::ServiceDaemon;
use realtime_noise_supervisor::EngineSupervisor;
use serde_json::json;
use std::io::Cursor;
use std::path::Path;
use std::sync::{Arc, Mutex};

/// Calls received by `ProfileBackend::set_speaker_conditioning` (or the legacy
/// `set_voice_profile`), as profile ids (`None` = neutral).
type Calls = Arc<Mutex<Vec<Option<String>>>>;

/// Test backend: when `supports` is true it accepts any profile, otherwise it follows the
/// unsupported policy (accepts neutral, rejects a profile).
struct ProfileBackend {
    supports: bool,
    calls: Calls,
    knobs: Knobs,
}

/// Failure injection shared with the test: reject neutral, and/or reject one specific id.
#[derive(Clone, Default)]
struct Knobs {
    fail_none: Arc<std::sync::atomic::AtomicBool>,
    fail_id: Arc<Mutex<Option<String>>>,
}

impl InferenceBackend for ProfileBackend {
    fn descriptor(&self) -> BackendDescriptor {
        BackendDescriptor {
            backend: "passthrough",
            backend_version: "1",
            runtime: "test",
            runtime_version: "1",
            asset_id: "test".to_owned(),
            asset_sha256: "0".repeat(64),
            cpu_profile: "test",
        }
    }

    fn process(&mut self, input: &AudioFrame) -> Result<ProcessedFrame, InferenceError> {
        ProcessedFrame::checked(*input, 1_440, self.descriptor())
    }

    fn algorithmic_latency_samples(&self) -> u32 {
        1_440
    }

    fn set_voice_profile(&mut self, p: Option<&VoiceProfile>) -> Result<(), InferenceError> {
        self.record(p.map(|profile| profile.id.clone()))?;
        if self.supports {
            Ok(())
        } else {
            reject_unsupported_voice_profile(p)
        }
    }

    fn set_speaker_conditioning(
        &mut self,
        c: Option<&SpeakerConditioning>,
    ) -> Result<(), InferenceError> {
        self.record(c.map(|conditioning| conditioning.profile_id.clone()))?;
        match c {
            Some(_) if !self.supports => Err(InferenceError::UnsupportedFeature(
                "speaker embedding conditioning".into(),
            )),
            _ => Ok(()),
        }
    }

    fn supports_speaker_embedding(&self) -> bool {
        self.supports
    }
}

impl ProfileBackend {
    /// Records the call and applies the injected failures.
    fn record(&self, id: Option<String>) -> Result<(), InferenceError> {
        let injected = id.as_ref().map_or_else(
            || {
                self.knobs
                    .fail_none
                    .load(std::sync::atomic::Ordering::SeqCst)
            },
            |id| self.knobs.fail_id.lock().unwrap().as_deref() == Some(id.as_str()),
        );
        self.calls.lock().unwrap().push(id);
        if injected {
            return Err(InferenceError::UnsupportedFeature("injected".into()));
        }
        Ok(())
    }
}

fn supervisor_with(supports: bool) -> (EngineSupervisor, Calls, Knobs) {
    let calls = Calls::default();
    let knobs = Knobs::default();
    let mut supervisor = EngineSupervisor::default();
    supervisor.set_backend(
        Box::new(ProfileBackend {
            supports,
            calls: Arc::clone(&calls),
            knobs: knobs.clone(),
        }),
        "fake",
    );
    (supervisor, calls, knobs)
}

fn daemon_with_knobs(dir: &Path, supports: bool) -> (ServiceDaemon, Calls, Knobs) {
    let (supervisor, calls, knobs) = supervisor_with(supports);
    let mut daemon = ServiceDaemon::with_supervisor(supervisor);
    // The voice profile is opt-in (off by default): these tests start from a user who turned it on.
    send(&mut daemon, IpcCommand::SetVoiceIsolation { enabled: true });
    daemon.attach_profile_store(ProfileStore::new(dir));
    (daemon, calls, knobs)
}

fn daemon_with(dir: &Path, supports: bool) -> (ServiceDaemon, Calls) {
    let (daemon, calls, _) = daemon_with_knobs(dir, supports);
    (daemon, calls)
}

const SENTINEL_NAME: &str = "BIOMETRIC_SENTINEL_TOKEN_SECRET";

fn test_profile(id: &str, name: &str) -> VoiceProfileV2 {
    let raw: Vec<f32> = (0..192_u16)
        .map(|i| ((f32::from(i) + 1.0) * 0.37).sin())
        .collect();
    let embedding = SpeakerEmbedding::from_raw_normalizing(&raw).expect("embedding");
    let eq = BandGains::clamped(&[1.5; 32]).expect("eq");
    VoiceProfileV2::new(id, name, "2026-10-02T12:00:00Z", &embedding, Some(eq)).expect("profile")
}

fn send_raw(daemon: &mut ServiceDaemon, command: IpcCommand) -> (String, IpcResponse) {
    let request = IpcRequest::new(command, json!({}));
    let mut reader = Cursor::new(format!("{}\n", request.to_json().expect("ser")).into_bytes());
    let mut writer = Cursor::new(Vec::new());
    daemon
        .serve_client(&mut reader, &mut writer)
        .expect("serve");
    let raw = String::from_utf8(writer.into_inner()).expect("utf8");
    let response = IpcResponse::from_json(raw.trim()).expect("parse");
    (raw, response)
}

fn send(daemon: &mut ServiceDaemon, command: IpcCommand) -> IpcResponse {
    send_raw(daemon, command).1
}

fn set_profile(daemon: &mut ServiceDaemon, json: &str) -> (String, IpcResponse) {
    send_raw(
        daemon,
        IpcCommand::SetVoiceProfile {
            profile_json: json.to_string(),
        },
    )
}

/// Daemon whose backend supports voice profiles.
fn daemon_with_store(dir: &Path) -> ServiceDaemon {
    daemon_with(dir, true).0
}

#[test]
fn valid_profile_is_persisted_with_0600_and_reported_by_status() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("profiles");
    let mut daemon = daemon_with_store(&dir);

    let profile = test_profile("spk-1", SENTINEL_NAME);
    let (raw, response) = set_profile(&mut daemon, &profile.to_json().expect("json"));

    assert_eq!(response.status, IpcStatus::Ok);
    assert_eq!(
        response.payload,
        json!({"active_voice_profile_id": "spk-1"})
    );
    assert!(
        !raw.contains(SENTINEL_NAME),
        "success must not echo the name"
    );
    assert!(!raw.contains("speaker_embedding_b64"));

    let path = dir.join(ACTIVE_PROFILE_FILE_NAME);
    assert!(path.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).expect("meta").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    let status = send(&mut daemon, IpcCommand::GetStatus);
    assert_eq!(status.payload["active_voice_profile_id"], "spk-1");
    assert_eq!(status.payload["voice_profile_selected"], true);
    assert_eq!(status.payload["stored_voice_profile_id"], "spk-1");
    assert_eq!(status.payload["is_voice_profile_active"], true);
    assert_eq!(status.payload["voice_profile_error"], json!(null));
}

#[test]
fn status_without_profile_reports_inactive_and_keeps_legacy_fields() {
    let temp = tempfile::tempdir().expect("tempdir");
    let mut daemon = daemon_with_store(&temp.path().join("profiles"));

    let status = send(&mut daemon, IpcCommand::GetStatus);

    assert_eq!(status.payload["active_voice_profile_id"], json!(null));
    assert_eq!(status.payload["voice_profile_selected"], false);
    assert_eq!(status.payload["is_voice_profile_active"], false);
    for field in [
        "state",
        "is_terminal",
        "can_restart",
        "mode",
        "crash_count_15m",
        "total_crashes",
    ] {
        assert!(
            status.payload.get(field).is_some(),
            "legacy field {field} must remain"
        );
    }
}

#[test]
fn clear_removes_the_file_and_resets_status() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("profiles");
    let mut daemon = daemon_with_store(&dir);
    let profile = test_profile("spk-1", "Alice");
    set_profile(&mut daemon, &profile.to_json().expect("json"));
    assert!(dir.join(ACTIVE_PROFILE_FILE_NAME).exists());

    let response = send(&mut daemon, IpcCommand::ClearVoiceProfile);

    assert_eq!(response.status, IpcStatus::Ok);
    assert!(!dir.join(ACTIVE_PROFILE_FILE_NAME).exists());
    let status = send(&mut daemon, IpcCommand::GetStatus);
    assert_eq!(status.payload["active_voice_profile_id"], json!(null));
    assert_eq!(status.payload["voice_profile_selected"], false);
}

#[test]
fn clear_without_store_is_ok_and_idempotent() {
    let mut daemon = ServiceDaemon::new();
    assert_eq!(
        send(&mut daemon, IpcCommand::ClearVoiceProfile).status,
        IpcStatus::Ok
    );
}

#[test]
fn invalid_json_is_rejected_without_writing_or_echoing() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("profiles");
    let mut daemon = daemon_with_store(&dir);
    let garbage = format!("{{\"name\":\"{SENTINEL_NAME}\", not json");

    let (raw, response) = set_profile(&mut daemon, &garbage);

    assert_eq!(response.status, IpcStatus::InvalidCommand);
    assert_eq!(response.error.expect("error").code, "INVALID_COMMAND");
    assert!(!raw.contains(SENTINEL_NAME));
    assert!(!dir.join(ACTIVE_PROFILE_FILE_NAME).exists());
    let status = send(&mut daemon, IpcCommand::GetStatus);
    assert_eq!(status.payload["voice_profile_selected"], false);
}

#[test]
fn tampered_profile_is_rejected_without_writing_or_echoing() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("profiles");
    let mut daemon = daemon_with_store(&dir);
    let original = test_profile("spk-1", "Alice");
    let tampered = original
        .to_json()
        .expect("json")
        .replace("Alice", SENTINEL_NAME);

    let (raw, response) = set_profile(&mut daemon, &tampered);

    assert_eq!(response.status, IpcStatus::InvalidCommand);
    assert!(!raw.contains(SENTINEL_NAME));
    assert!(!raw.contains(&original.integrity_hash));
    assert!(!raw.contains("speaker_embedding_b64"));
    assert!(!dir.join(ACTIVE_PROFILE_FILE_NAME).exists());
    let status = send(&mut daemon, IpcCommand::GetStatus);
    assert_eq!(status.payload["active_voice_profile_id"], json!(null));
}

#[test]
fn rejected_profile_keeps_the_previous_active_profile() {
    let temp = tempfile::tempdir().expect("tempdir");
    let mut daemon = daemon_with_store(&temp.path().join("profiles"));
    set_profile(
        &mut daemon,
        &test_profile("spk-1", "Alice").to_json().expect("json"),
    );

    let (_, response) = set_profile(&mut daemon, "{}");

    assert_eq!(response.status, IpcStatus::InvalidCommand);
    let status = send(&mut daemon, IpcCommand::GetStatus);
    assert_eq!(status.payload["active_voice_profile_id"], "spk-1");
}

#[test]
fn set_without_store_reports_no_profile_store() {
    let mut daemon = ServiceDaemon::new();
    let json = test_profile("spk-1", SENTINEL_NAME)
        .to_json()
        .expect("json");

    let (raw, response) = set_profile(&mut daemon, &json);

    assert_eq!(response.status, IpcStatus::InternalError);
    assert_eq!(response.error.expect("error").code, "NO_PROFILE_STORE");
    assert!(!raw.contains(SENTINEL_NAME));
    let status = send(&mut daemon, IpcCommand::GetStatus);
    assert_eq!(status.payload["voice_profile_selected"], false);
}

#[test]
fn io_failure_while_saving_is_a_generic_internal_error() {
    let temp = tempfile::tempdir().expect("tempdir");
    let blocker = temp.path().join("not-a-directory");
    std::fs::write(&blocker, b"x").expect("blocker");
    let mut daemon = daemon_with_store(&blocker.join("profiles"));
    let json = test_profile("spk-1", SENTINEL_NAME)
        .to_json()
        .expect("json");

    let (raw, response) = set_profile(&mut daemon, &json);

    assert_eq!(response.status, IpcStatus::InternalError);
    assert_eq!(response.error.expect("error").code, "INTERNAL_ERROR");
    assert!(!raw.contains(SENTINEL_NAME));
    assert!(!raw.contains("not-a-directory"), "no filesystem path leaks");
    let status = send(&mut daemon, IpcCommand::GetStatus);
    assert_eq!(status.payload["voice_profile_selected"], false);
}

#[test]
fn restart_with_same_directory_reloads_the_profile() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("profiles");
    {
        let mut daemon = daemon_with_store(&dir);
        set_profile(
            &mut daemon,
            &test_profile("spk-7", "Alice").to_json().expect("json"),
        );
    }

    let mut restarted = daemon_with_store(&dir);

    let status = send(&mut restarted, IpcCommand::GetStatus);
    assert_eq!(status.payload["active_voice_profile_id"], "spk-7");
    assert_eq!(status.payload["stored_voice_profile_id"], "spk-7");
    assert_eq!(status.payload["voice_profile_selected"], true);
    assert_eq!(status.payload["is_voice_profile_active"], true);
}

#[cfg(unix)]
#[test]
fn preexisting_world_readable_profile_is_not_loaded() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("profiles");
    let store = ProfileStore::new(&dir);
    store
        .save_active_v2(&test_profile("spk-1", "Alice"))
        .expect("save");
    std::fs::set_permissions(
        store.active_profile_path(),
        std::fs::Permissions::from_mode(0o644),
    )
    .expect("chmod");

    let mut daemon = ServiceDaemon::with_profile_store(store);

    let status = send(&mut daemon, IpcCommand::GetStatus);
    assert_eq!(status.payload["active_voice_profile_id"], json!(null));
    assert_eq!(status.payload["voice_profile_selected"], false);
}

#[test]
fn preexisting_tampered_profile_is_not_loaded() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("profiles");
    let store = ProfileStore::new(&dir);
    store
        .save_active_v2(&test_profile("spk-1", "Alice"))
        .expect("save");
    let path = store.active_profile_path();
    let tampered = std::fs::read_to_string(&path)
        .expect("read")
        .replace("Alice", "Imposter");
    std::fs::write(&path, tampered).expect("write");

    let mut daemon = ServiceDaemon::with_profile_store(store);

    let status = send(&mut daemon, IpcCommand::GetStatus);
    assert_eq!(status.payload["voice_profile_selected"], false);
}

fn profile_json(id: &str) -> String {
    test_profile(id, "Alice").to_json().expect("json")
}

#[test]
fn set_applies_to_backend_then_persists_and_reports_active() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("profiles");
    let (mut daemon, calls) = daemon_with(&dir, true);

    let (_, response) = set_profile(&mut daemon, &profile_json("spk-1"));

    assert_eq!(response.status, IpcStatus::Ok);
    assert_eq!(*calls.lock().unwrap(), vec![Some("spk-1".to_owned())]);
    let status = send(&mut daemon, IpcCommand::GetStatus);
    assert_eq!(status.payload["is_voice_profile_active"], true);
    assert_eq!(status.payload["active_voice_profile_id"], "spk-1");
    assert_eq!(status.payload["stored_voice_profile_id"], "spk-1");
    assert_eq!(status.payload["voice_profile_selected"], true);
    assert_eq!(daemon.active_voice_profile_id(), Some("spk-1"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.join(ACTIVE_PROFILE_FILE_NAME))
            .expect("meta")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[test]
fn unsupported_backend_rejects_and_leaves_disk_and_state_untouched() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("profiles");
    let (mut daemon, _) = daemon_with(&dir, false);
    let json = test_profile("spk-1", SENTINEL_NAME)
        .to_json()
        .expect("json");

    let (raw, response) = set_profile(&mut daemon, &json);

    assert_ne!(response.status, IpcStatus::Ok);
    assert!(!raw.contains(SENTINEL_NAME));
    assert!(!dir.join(ACTIVE_PROFILE_FILE_NAME).exists());
    let status = send(&mut daemon, IpcCommand::GetStatus);
    assert_eq!(status.payload["is_voice_profile_active"], false);
    assert_eq!(status.payload["active_voice_profile_id"], json!(null));
    assert_eq!(status.payload["stored_voice_profile_id"], json!(null));
    assert_eq!(status.payload["voice_profile_selected"], false);
}

#[cfg(unix)]
#[test]
fn persistence_failure_rolls_back_to_previous_backend_profile() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("profiles");
    let (mut daemon, calls) = daemon_with(&dir, true);
    let (_, ok) = set_profile(&mut daemon, &profile_json("a"));
    assert_eq!(ok.status, IpcStatus::Ok);

    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).expect("chmod");
    let (_, response) = set_profile(&mut daemon, &profile_json("b"));
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).expect("chmod back");

    assert_eq!(response.status, IpcStatus::InternalError);
    assert_eq!(
        *calls.lock().unwrap(),
        vec![
            Some("a".to_owned()),
            Some("b".to_owned()),
            Some("a".to_owned())
        ]
    );
    let on_disk = ProfileStore::new(&dir)
        .load_active_any()
        .expect("load")
        .expect("some");
    assert!(matches!(on_disk, StoredProfile::Current(p) if p.id == "a"));
    let status = send(&mut daemon, IpcCommand::GetStatus);
    assert_eq!(status.payload["active_voice_profile_id"], "a");
    assert_eq!(status.payload["stored_voice_profile_id"], "a");
}

#[test]
fn clear_applies_neutral_then_removes_file() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("profiles");
    let (mut daemon, calls) = daemon_with(&dir, true);
    set_profile(&mut daemon, &profile_json("a"));

    let response = send(&mut daemon, IpcCommand::ClearVoiceProfile);

    assert_eq!(response.status, IpcStatus::Ok);
    assert_eq!(calls.lock().unwrap().last(), Some(&None));
    assert!(!dir.join(ACTIVE_PROFILE_FILE_NAME).exists());
    let status = send(&mut daemon, IpcCommand::GetStatus);
    assert_eq!(status.payload["is_voice_profile_active"], false);
    assert_eq!(status.payload["stored_voice_profile_id"], json!(null));
}

#[test]
fn restart_distinguishes_stored_from_active() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("profiles");
    ProfileStore::new(&dir)
        .save_active_v2(&test_profile("spk-9", "Alice"))
        .expect("save");

    let (mut daemon, _) = daemon_with(&dir, false);

    let status = send(&mut daemon, IpcCommand::GetStatus);
    assert_eq!(status.payload["stored_voice_profile_id"], "spk-9");
    assert_eq!(status.payload["voice_profile_selected"], true);
    assert_eq!(status.payload["is_voice_profile_active"], false);
    assert_eq!(status.payload["active_voice_profile_id"], json!(null));
    assert!(status.payload["voice_profile_error"].is_string());
    assert!(dir.join(ACTIVE_PROFILE_FILE_NAME).exists(), "file is kept");
}

#[test]
fn restart_with_supporting_backend_restores_active() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("profiles");
    ProfileStore::new(&dir)
        .save_active_v2(&test_profile("spk-9", "Alice"))
        .expect("save");

    let (mut daemon, calls) = daemon_with(&dir, true);

    assert_eq!(*calls.lock().unwrap(), vec![Some("spk-9".to_owned())]);
    let status = send(&mut daemon, IpcCommand::GetStatus);
    assert_eq!(status.payload["is_voice_profile_active"], true);
    assert_eq!(status.payload["active_voice_profile_id"], "spk-9");
    assert_eq!(status.payload["voice_profile_error"], json!(null));
}

#[test]
fn clear_failing_to_go_neutral_keeps_disk_and_state() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("profiles");
    let (mut daemon, _, knobs) = daemon_with_knobs(&dir, true);
    set_profile(&mut daemon, &profile_json("a"));
    knobs
        .fail_none
        .store(true, std::sync::atomic::Ordering::SeqCst);

    let response = send(&mut daemon, IpcCommand::ClearVoiceProfile);

    assert_eq!(response.status, IpcStatus::InternalError);
    assert!(dir.join(ACTIVE_PROFILE_FILE_NAME).exists());
    let status = send(&mut daemon, IpcCommand::GetStatus);
    assert_eq!(status.payload["active_voice_profile_id"], "a");
    assert_eq!(status.payload["stored_voice_profile_id"], "a");
}

#[cfg(unix)]
#[test]
fn failed_rollback_is_reported_in_voice_profile_error() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("profiles");
    let (mut daemon, _, knobs) = daemon_with_knobs(&dir, true);
    set_profile(&mut daemon, &profile_json("a"));
    *knobs.fail_id.lock().unwrap() = Some("a".to_owned());

    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).expect("chmod");
    let (_, response) = set_profile(&mut daemon, &profile_json("b"));
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).expect("chmod back");

    assert_eq!(response.status, IpcStatus::InternalError);
    let status = send(&mut daemon, IpcCommand::GetStatus);
    assert!(status.payload["voice_profile_error"].is_string());
    assert_eq!(status.payload["stored_voice_profile_id"], "a");
}

#[test]
fn startup_load_failure_is_reported_and_keeps_the_file() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("profiles");
    let store = ProfileStore::new(&dir);
    store
        .save_active_v2(&test_profile("spk-1", "Alice"))
        .expect("save");
    let path = store.active_profile_path();
    let tampered = std::fs::read_to_string(&path)
        .expect("read")
        .replace("Alice", "Imposter");
    std::fs::write(&path, tampered).expect("write");

    let (mut daemon, _) = daemon_with(&dir, true);

    let status = send(&mut daemon, IpcCommand::GetStatus);
    assert!(status.payload["voice_profile_error"].is_string());
    assert_eq!(status.payload["is_voice_profile_active"], false);
    assert!(path.exists(), "file is not deleted");
}

#[test]
fn backend_swap_reapplies_the_stored_profile() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("profiles");
    let (mut daemon, _) = daemon_with(&dir, true);
    set_profile(&mut daemon, &profile_json("a"));

    daemon.install_backend(
        Box::new(ProfileBackend {
            supports: false,
            calls: Calls::default(),
            knobs: Knobs::default(),
        }),
        "no-support",
    );
    let status = send(&mut daemon, IpcCommand::GetStatus);
    assert_eq!(status.payload["active_voice_profile_id"], json!(null));
    assert_eq!(status.payload["stored_voice_profile_id"], "a");
    assert!(status.payload["voice_profile_error"].is_string());

    daemon.install_backend(
        Box::new(ProfileBackend {
            supports: true,
            calls: Calls::default(),
            knobs: Knobs::default(),
        }),
        "support",
    );
    let status = send(&mut daemon, IpcCommand::GetStatus);
    assert_eq!(status.payload["active_voice_profile_id"], "a");
    assert_eq!(status.payload["is_voice_profile_active"], true);
    assert_eq!(status.payload["voice_profile_error"], json!(null));
}

#[test]
fn set_backend_over_ipc_reapplies_the_stored_profile() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("profiles");
    let (mut daemon, _) = daemon_with(&dir, true);
    set_profile(&mut daemon, &profile_json("a"));
    assert_eq!(
        send(&mut daemon, IpcCommand::GetStatus).payload["active_voice_profile_id"],
        "a"
    );

    // The real IPC path instantiates a real backend by name ("cpu" = Tract).
    let response = send(
        &mut daemon,
        IpcCommand::SetBackend(realtime_noise_ipc::BackendPayload::Direct("cpu".to_owned())),
    );
    assert_eq!(response.status, IpcStatus::Ok);

    // Whatever the resolved backend is, the stored profile must have been retried on it: the
    // reported state is either "applied, no error" or "not applied, with a generic error".
    let status = send(&mut daemon, IpcCommand::GetStatus);
    assert_eq!(status.payload["stored_voice_profile_id"], "a");
    let active = status.payload["active_voice_profile_id"].clone();
    let error = status.payload["voice_profile_error"].clone();
    assert!(
        (active == "a" && error.is_null()) || (active.is_null() && error.is_string()),
        "incoherent status after SetBackend: active={active} error={error}"
    );
}

#[test]
fn reapply_after_the_profile_file_vanished_drops_the_stale_id() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("profiles");
    let (mut daemon, _) = daemon_with(&dir, true);
    set_profile(&mut daemon, &profile_json("a"));
    // The first backend rejects the profile, so the second reapply has to reload it from disk.
    daemon.install_backend(
        Box::new(ProfileBackend {
            supports: false,
            calls: Calls::default(),
            knobs: Knobs::default(),
        }),
        "no-support",
    );
    for entry in std::fs::read_dir(&dir).expect("dir") {
        std::fs::remove_file(entry.expect("entry").path()).expect("rm");
    }

    daemon.install_backend(
        Box::new(ProfileBackend {
            supports: true,
            calls: Calls::default(),
            knobs: Knobs::default(),
        }),
        "support",
    );

    let status = send(&mut daemon, IpcCommand::GetStatus);
    assert_eq!(status.payload["stored_voice_profile_id"], json!(null));
    assert_eq!(status.payload["voice_profile_selected"], false);
    assert!(status.payload["voice_profile_error"].is_string());
}

#[test]
fn public_select_backend_reapplies_the_stored_profile() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("profiles");
    let (mut daemon, _) = daemon_with(&dir, true);
    set_profile(&mut daemon, &profile_json("a"));

    let _ = daemon.select_backend("cpu");

    let status = send(&mut daemon, IpcCommand::GetStatus);
    let active = status.payload["active_voice_profile_id"].clone();
    let error = status.payload["voice_profile_error"].clone();
    assert!(
        (active == "a" && error.is_null()) || (active.is_null() && error.is_string()),
        "incoherent status after select_backend: active={active} error={error}"
    );
}

/// No "DSP bridge": a backend without `FiLM` inputs (here an accelerator mock) never reports a
/// stored profile as applied, and `voice_profile_supported` says so up front.
#[test]
fn backend_without_film_never_fakes_an_applied_profile() {
    use realtime_noise_accelerators::BackendSelection;
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("profiles");
    let (mut daemon, _) = daemon_with(&dir, true);
    set_profile(&mut daemon, &profile_json("prof-1"));

    daemon.install_backend(
        BackendSelection::TensorRt.instantiate_mock_backend(),
        "nvidia-tensorrt",
    );

    let status = send(&mut daemon, IpcCommand::GetStatus);
    assert_eq!(status.payload["stored_voice_profile_id"], "prof-1");
    assert_eq!(status.payload["active_voice_profile_id"], json!(null));
    assert_eq!(status.payload["is_voice_profile_active"], false);
    assert_eq!(status.payload["voice_profile_supported"], false);
    assert!(status.payload["voice_profile_error"].is_string());
}

#[test]
fn set_voice_isolation_temporarily_disables_without_deleting() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("profiles");
    let (mut daemon, _) = daemon_with(&dir, true);
    set_profile(&mut daemon, &profile_json("prof-1"));

    let status = send(&mut daemon, IpcCommand::GetStatus);
    assert_eq!(status.payload["stored_voice_profile_id"], "prof-1");
    assert_eq!(status.payload["active_voice_profile_id"], "prof-1");
    assert_eq!(status.payload["is_voice_profile_active"], true);

    // Disable voice isolation
    let resp = send(
        &mut daemon,
        IpcCommand::SetVoiceIsolation { enabled: false },
    );
    assert_eq!(resp.payload["voice_isolation_enabled"], false);
    assert_eq!(resp.payload["is_voice_profile_active"], false);

    // Verify GetStatus reflects deactivated voice profile while keeping stored profile
    let status = send(&mut daemon, IpcCommand::GetStatus);
    assert_eq!(status.payload["stored_voice_profile_id"], "prof-1");
    assert_eq!(status.payload["has_voice_profile"], true);
    assert_eq!(status.payload["active_voice_profile_id"], json!(null));
    assert_eq!(status.payload["is_voice_profile_active"], false);
    assert_eq!(status.payload["voice_isolation_enabled"], false);

    // Re-enable voice isolation
    let resp = send(&mut daemon, IpcCommand::SetVoiceIsolation { enabled: true });
    assert_eq!(resp.payload["voice_isolation_enabled"], true);
    assert_eq!(resp.payload["is_voice_profile_active"], true);

    // Verify GetStatus reflects active profile again
    let status = send(&mut daemon, IpcCommand::GetStatus);
    assert_eq!(status.payload["stored_voice_profile_id"], "prof-1");
    assert_eq!(status.payload["active_voice_profile_id"], "prof-1");
    assert_eq!(status.payload["is_voice_profile_active"], true);
    assert_eq!(status.payload["voice_isolation_enabled"], true);
}

#[test]
fn set_voice_isolation_intensity_updates_status_and_reapplies() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("profiles");
    let (mut daemon, _) = daemon_with(&dir, true);
    set_profile(&mut daemon, &profile_json("prof-intensity"));

    let status = send(&mut daemon, IpcCommand::GetStatus);
    assert_eq!(status.payload["voice_isolation_intensity"], 100);

    let resp = send(
        &mut daemon,
        IpcCommand::SetVoiceIsolationIntensity { intensity: 75 },
    );
    assert_eq!(resp.payload["voice_isolation_intensity"], 75);
    assert_eq!(resp.payload["is_voice_profile_active"], true);

    let status = send(&mut daemon, IpcCommand::GetStatus);
    assert_eq!(status.payload["voice_isolation_intensity"], 75);
    assert_eq!(status.payload["is_voice_profile_active"], true);
}

/// The voice profile is OFF by default: a profile already stored on disk is NOT applied at boot
/// until the user turns it on (`SetVoiceIsolation(true)`), and then it is.
#[test]
fn a_stored_profile_is_not_applied_at_boot_until_the_user_turns_it_on() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("profiles");
    ProfileStore::new(&dir)
        .save_active_v2(&test_profile("spk-boot", "Alice"))
        .expect("save");

    let (supervisor, calls, _) = supervisor_with(true);
    let mut daemon = ServiceDaemon::with_supervisor(supervisor);
    daemon.attach_profile_store(ProfileStore::new(&dir));

    assert!(
        calls.lock().unwrap().iter().all(Option::is_none),
        "no conditioning delivered at boot"
    );
    let status = send(&mut daemon, IpcCommand::GetStatus);
    assert_eq!(status.payload["voice_isolation_enabled"], false);
    assert_eq!(status.payload["stored_voice_profile_id"], "spk-boot");
    assert_eq!(status.payload["active_voice_profile_id"], json!(null));
    assert_eq!(status.payload["is_voice_profile_active"], false);

    let resp = send(&mut daemon, IpcCommand::SetVoiceIsolation { enabled: true });
    assert_eq!(resp.payload["is_voice_profile_active"], true);
    assert_eq!(
        calls.lock().unwrap().last().cloned().flatten().as_deref(),
        Some("spk-boot")
    );
    let status = send(&mut daemon, IpcCommand::GetStatus);
    assert_eq!(status.payload["active_voice_profile_id"], "spk-boot");
}

// ------------------------------------------------------- noise model (beta.4) ------

/// `SetNoiseModel dfn3`: the daemon backend becomes the original `DeepFilterNet3`, the voice
/// isolation is withdrawn, the choice is persisted, and a voice profile can still be stored
/// (it only sets the EQ there) without being applied as isolation.
#[test]
fn dfn3_mode_needs_no_profile_and_stores_one_for_the_eq_only() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("profiles");
    let settings_path = temp.path().join("settings.json");
    let (daemon, calls) = daemon_with(&dir, true);
    let mut daemon = daemon.with_settings_path(settings_path.clone());

    let response = send(
        &mut daemon,
        IpcCommand::SetNoiseModel {
            model: "dfn3".to_owned(),
        },
    );
    assert_eq!(response.status, IpcStatus::Ok, "{:?}", response.payload);
    assert_eq!(response.payload["noise_model"], "dfn3");
    assert_eq!(response.payload["persisted"], true);
    assert_eq!(
        response.payload["isolation_model_variant"],
        "deepfilternet3"
    );
    let saved = std::fs::read_to_string(&settings_path).expect("settings.json");
    assert!(saved.contains(r#""noise_model": "dfn3""#), "{saved}");

    // No profile at all: the model runs (a backend is installed), nothing is required.
    let status = send(&mut daemon, IpcCommand::GetStatus).payload;
    assert_eq!(status["noise_model"], "dfn3");
    assert_eq!(status["voice_isolation_available"], false);
    assert_eq!(
        status["noise_models_available"],
        serde_json::json!(["isolation-v7", "dfn3"])
    );
    assert_eq!(status["isolation_model"], "deepfilternet3");
    assert_eq!(status["active_backend"], "ort");
    assert_eq!(status["has_voice_profile"], false);
    assert_eq!(status["voice_profile_eq_only"], false);

    // A profile is accepted and stored, never delivered to the backend as isolation.
    calls.lock().unwrap().clear();
    let (_, response) = set_profile(&mut daemon, &profile_json("spk-eq"));
    assert_eq!(response.status, IpcStatus::Ok, "{:?}", response.payload);
    assert!(
        calls.lock().unwrap().is_empty(),
        "the fake backend was replaced"
    );
    let status = send(&mut daemon, IpcCommand::GetStatus).payload;
    assert_eq!(status["stored_voice_profile_id"], "spk-eq");
    assert_eq!(status["is_voice_profile_active"], false);
    assert_eq!(status["voice_profile_eq_only"], true);
    assert!(dir.join(ACTIVE_PROFILE_FILE_NAME).is_file());

    // Turning the isolation on is remembered for the v7 but changes nothing in dfn3 mode.
    let response = send(&mut daemon, IpcCommand::SetVoiceIsolation { enabled: true });
    assert_eq!(response.payload["is_voice_profile_active"], false);

    // Back to the isolation model.
    let response = send(
        &mut daemon,
        IpcCommand::SetNoiseModel {
            model: "isolation-v7".to_owned(),
        },
    );
    assert_eq!(response.payload["noise_model"], "isolation-v7");
    let status = send(&mut daemon, IpcCommand::GetStatus).payload;
    assert_eq!(status["noise_model"], "isolation-v7");
    assert_eq!(status["voice_isolation_available"], true);
    assert_eq!(status["voice_profile_eq_only"], false);
    assert_ne!(status["isolation_model"], "deepfilternet3");
}

#[test]
fn an_unknown_noise_model_is_refused_and_nothing_changes() {
    let temp = tempfile::tempdir().expect("tempdir");
    let (mut daemon, _) = daemon_with(&temp.path().join("profiles"), true);
    let response = send(
        &mut daemon,
        IpcCommand::SetNoiseModel {
            model: "rnnoise".to_owned(),
        },
    );
    assert_eq!(response.status, IpcStatus::InvalidCommand);
    let status = send(&mut daemon, IpcCommand::GetStatus).payload;
    assert_eq!(status["noise_model"], "isolation-v7");
    assert_eq!(status["active_backend"], "fake");
}

/// A boot with `noise_model: dfn3` in `settings.json` installs the `DeepFilterNet3` and leaves a
/// stored profile unapplied (status `stored`, EQ only), whatever `voice_isolation_enabled` says.
#[test]
fn a_dfn3_boot_installs_the_deepfilternet3_and_does_not_apply_the_profile() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("profiles");
    let store = ProfileStore::new(&dir);
    store
        .save_active_v2(&test_profile("spk-boot", "Ana"))
        .expect("save");
    let settings = realtime_noise_service::settings::Settings {
        noise_model: realtime_noise_service::settings::NoiseModel::Dfn3,
        voice_isolation_enabled: true,
        ..realtime_noise_service::settings::Settings::default()
    };
    let mut daemon = ServiceDaemon::with_settings(settings, None);
    daemon.attach_profile_store(store);
    assert!(!daemon.isolation_applies());
    let status = send(&mut daemon, IpcCommand::GetStatus).payload;
    assert_eq!(status["noise_model"], "dfn3");
    assert_eq!(status["isolation_model_variant"], "deepfilternet3");
    assert_eq!(status["voice_profile_state"], "stored");
    assert_eq!(status["voice_profile_eq_only"], true);
    assert_eq!(status["is_voice_profile_active"], false);
}
