#![allow(unsafe_code)]
#![allow(clippy::missing_safety_doc)]

//! `libclearcore_filter`: the neural filter of the virtual microphone, loaded by the PipeWire
//! helper (`platform/linux/helper`) through `dlopen`.
//!
//! - Model: pDFNet3 Pro v3 FULL driven by its manifest (speaker embedding + cross-attention), or
//!   the v2 stateful Pro (`FiLM`) until v3 is installed — see [`select`].
//! - Runtime: ONNX Runtime CPU, or OpenVINO NPU → GPU → CPU per the `backend` setting with ONNX
//!   Runtime as hot standby on failure or overrun — see [`engine`].
//! - Isolation with a voice profile: the pDFNet3 Pro v7 (A2-300k, gate C) on ONNX Runtime CPU (1
//!   thread), from `<models>/pdfnet3/pdfnet3-pro-v7-a2-300k-stateful-asset-v1.tar.gz` (pinned):
//!   a v7 profile (with speaker tokens) at intensity > 0 switches every hop to it (240 ms of
//!   latency instead of 30 ms); a profile without tokens is refused (logged, neutral voice).
//! - Profile: `active_profile.json` v2 (speaker embedding + EQ) — a v1 (`FiLM`) file is outdated
//!   for the v3 model (neutral voice); the EQ is applied before the iSTFT — see [`core`],
//!   [`profile_v2`] and `docs/virtual-mic-filter.md`.
//!
//! - Noise model (`noise_model` of `settings.json`, beta.4): `isolation-v7` (the above) or `dfn3`,
//!   the original `DeepFilterNet3` from `<models>/stateful/` (pinned), noise reduction only: the
//!   voice isolation is off, a stored profile is optional and only sets the EQ. Both cores are
//!   loaded at creation, so a switch (on `clearcore_filter_reload_active_profile`) is a flag
//!   change: the entered route starts from a reset stream and the first hop is cross-faded
//!   (10 ms) from the route it leaves, so there is no step in the output.
//!
//! The C ABI is unchanged for the helper; `clearcore_filter_status_json` is new and optional.

pub mod core;
pub mod engine;
pub mod legacy;
pub mod profile_v2;
pub mod select;
pub mod v3;

use std::ffi::CStr;
use std::os::raw::c_char;
use std::path::Path;
use std::sync::Arc;

use realtime_noise_contracts::AudioFrame;
use realtime_noise_model::{ACTIVE_PROFILE_FILE_NAME, ALGORITHM_LATENCY_SAMPLES, ProfileStore};
use realtime_noise_service::settings::{NoiseModel, Settings, default_settings_path};
use studio_dsp::{Preset, StudioChain, StudioControl};

use crate::core::{ModelKind, NeuralCore};
use crate::engine::{Conditioning, LatencyPolicy};
use crate::profile_v2::StoredProfile;
use realtime_noise_model::GraphSession;
use realtime_noise_model::pdfnet3_v7::{V7_LATENCY_SAMPLES, V7_MODEL_ID, V7Stream};

pub use crate::select::{ENV_DEV_STATEFUL_ASSET, ENV_DEV_STATEFUL_SHA256};

pub struct ClearcoreFilter {
    core: NeuralCore,
    chain: StudioChain,
    control: Arc<StudioControl>,
    applied_preset: Preset,
    applied_leveler: u8,
    active_profile_id: Option<String>,
    /// pDFNet3 Pro v7 stream (`None`: archive missing or failed to load, logged at creation).
    v7: Option<V7Stream<Box<dyn GraphSession>>>,
    /// The v7 processes the hops (a v7 profile is applied at intensity > 0).
    v7_active: bool,
    /// The original `DeepFilterNet3` (`None`: `models/stateful/` missing or failed to load).
    dfn3: Option<NeuralCore>,
    /// The selected noise model (`settings.json`).
    noise_model: NoiseModel,
    /// The route that produced the last hop (a change cross-fades the next hop).
    last_route: Route,
    /// `last_route` produced audio since the filter was created or reset (only then is there
    /// something to cross-fade from).
    last_route_live: bool,
    /// A route change in progress: the route that was audible keeps producing the output while
    /// the entered one warms up, then one hop cross-fades between them.
    transition: Option<Transition>,
}

/// Route change in progress (see [`ClearcoreFilter::neural_hop`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Transition {
    /// The route still heard during the warm-up.
    from: Route,
    /// Warm-up hops left before the cross-fade hop.
    warm_left: u32,
}

/// Samples per hop.
const HOP: u32 = 480;

/// Model latency of a route, in samples.
const fn route_latency(route: Route) -> u32 {
    match route {
        Route::V7 => V7_LATENCY_SAMPLES,
        Route::V3 | Route::Dfn3 => ALGORITHM_LATENCY_SAMPLES,
    }
}

/// Hops a freshly reset route runs before its output is trusted: its latency (FIFO, STFT
/// window) plus a few hops for the recurrent states, the gate and the level stage to settle.
const fn warmup_hops(route: Route) -> u32 {
    route_latency(route).div_ceil(HOP) + 3
}

/// Cross-fades one hop from `left` to `entered` (in place in `entered`). Two routes with the
/// same latency are time-aligned (correlated): linear weights. Different latencies make the two
/// signals time-shifted (uncorrelated): equal-power weights, so the energy does not dip mid-hop.
fn crossfade(left: &AudioFrame, entered: &mut AudioFrame, equal_power: bool) {
    #[allow(clippy::cast_precision_loss)]
    let n = entered.len() as f32;
    for (i, (o, l)) in entered.iter_mut().zip(left.iter()).enumerate() {
        #[allow(clippy::cast_precision_loss)]
        let w = (i as f32 + 0.5) / n;
        let (gain_in, gain_out) = if equal_power {
            let angle = w * std::f32::consts::FRAC_PI_2;
            (angle.sin(), angle.cos())
        } else {
            (w, 1.0 - w)
        };
        *o = gain_in.mul_add(*o, gain_out * *l);
    }
}

/// Which model processes a hop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// pDFNet3 Pro v3 full (neutral or embedding-conditioned).
    V3,
    /// pDFNet3 Pro v7 (voice isolation with a v7 profile).
    V7,
    /// The original `DeepFilterNet3`.
    Dfn3,
}

/// Builds the original `DeepFilterNet3` core for `backend`, or logs why not.
fn load_dfn3(repo_root: &Path, backend: Option<&str>) -> Option<NeuralCore> {
    let result = select::resolve_dfn3(repo_root).and_then(|source| {
        let engine = select::build_engine(&source, backend, LatencyPolicy::from_env())?;
        NeuralCore::new(source.kind(), engine).map_err(|e| format!("{e:?}"))
    });
    match result {
        Ok(core) => Some(core),
        Err(reason) => {
            eprintln!("[clearcore_filter] DeepFilterNet3 unavailable ({reason}); dfn3 mode off");
            None
        }
    }
}

/// Loads the bundled pDFNet3 Pro v7 on ONNX Runtime (1 intra-op thread), or logs why not.
fn load_v7(repo_root: &Path) -> Option<V7Stream<Box<dyn GraphSession>>> {
    let dirs = select::model_dirs(repo_root);
    let result = realtime_noise_model::pdfnet3_bundle::load_v7_asset_from(&dirs)
        .map_err(|e| e.code().to_owned())
        .and_then(|asset| {
            asset
                .stream(|name: &str, bytes: &[u8]| {
                    realtime_noise_model::ort_graph::OrtGraphSession::load_with_threads(
                        name, bytes, 1,
                    )
                    .map(|s| Box::new(s) as Box<dyn GraphSession>)
                })
                .map_err(|e| format!("{e:?}"))
        });
    match result {
        Ok(stream) => Some(stream),
        Err(reason) => {
            eprintln!(
                "[clearcore_filter] pDFNet3 Pro v7 unavailable ({reason}); voice profiles off"
            );
            None
        }
    }
}

/// What [`ClearcoreFilter::apply_profile`] did with a profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileOutcome {
    /// Applied (EQ, and the speaker part when the model consumes it).
    Applied,
    /// A v1 (`FiLM`) profile on the v3 model: outdated, neutral voice applied (no EQ either),
    /// the filter keeps running. Enrollment asks the user to regenerate it.
    Outdated,
}

impl ClearcoreFilter {
    /// Builds the filter for `repo_root` with the given `backend` request (see [`select`]).
    pub fn new(repo_root: &Path, backend: Option<&str>) -> Result<Self, String> {
        let source = select::resolve_model(repo_root)?;
        let engine = select::build_engine(&source, backend, LatencyPolicy::from_env())?;
        let core = NeuralCore::new(source.kind(), engine).map_err(|e| format!("{e:?}"))?;
        let control = Arc::new(StudioControl::new(Preset::Off));
        let applied_preset = control.preset();
        let applied_leveler = control.leveler_intensity();
        let mut chain = StudioChain::new(applied_preset);
        chain.set_leveler_intensity(applied_leveler);
        Ok(Self {
            core,
            chain,
            control,
            applied_preset,
            applied_leveler,
            active_profile_id: None,
            v7: load_v7(repo_root),
            v7_active: false,
            dfn3: load_dfn3(repo_root, backend),
            noise_model: NoiseModel::IsolationV7,
            last_route: Route::V3,
            last_route_live: false,
            transition: None,
        })
    }

    /// The selected noise model.
    #[must_use]
    pub const fn noise_model(&self) -> NoiseModel {
        self.noise_model
    }

    /// Whether the original `DeepFilterNet3` is loaded.
    #[must_use]
    pub const fn dfn3_loaded(&self) -> bool {
        self.dfn3.is_some()
    }

    /// Drops the `DeepFilterNet3` core (tests of a package without `models/stateful/`).
    #[doc(hidden)]
    pub fn disable_dfn3(&mut self) {
        self.dfn3 = None;
    }

    /// Selects the noise model. With `dfn3` the voice isolation is withdrawn at once (neutral v3
    /// underneath, v7 off); the profile EQ follows on the next profile (re)load. The next hop
    /// starts warming up the new model while the previous one is still heard (see
    /// [`Self::neural_hop`]).
    pub fn set_noise_model(&mut self, model: NoiseModel) -> Result<(), String> {
        if model == NoiseModel::Dfn3 && self.noise_model != NoiseModel::Dfn3 {
            self.clear_profile()?;
        }
        self.noise_model = model;
        Ok(())
    }

    /// The route the next hop takes.
    #[must_use]
    pub const fn route(&self) -> Route {
        match self.noise_model {
            NoiseModel::Dfn3 if self.dfn3.is_some() => Route::Dfn3,
            _ if self.v7_active && self.v7.is_some() => Route::V7,
            _ => Route::V3,
        }
    }

    fn run_route(&mut self, route: Route, input: &AudioFrame) -> Result<AudioFrame, String> {
        match route {
            Route::V7 => match &mut self.v7 {
                Some(v7) => v7.process(input).map_err(|e| format!("{e:?}")),
                None => self.core.process(input).map_err(|e| format!("{e:?}")),
            },
            Route::Dfn3 => match &mut self.dfn3 {
                Some(core) => core.process(input).map_err(|e| format!("{e:?}")),
                None => self.core.process(input).map_err(|e| format!("{e:?}")),
            },
            Route::V3 => self.core.process(input).map_err(|e| format!("{e:?}")),
        }
    }

    /// Zeroes the streaming state of `route` (it is entered fresh, never with stale audio).
    fn reset_route(&mut self, route: Route) -> Result<(), String> {
        match route {
            Route::V7 => {
                if let Some(v7) = &mut self.v7 {
                    v7.reset();
                }
                Ok(())
            }
            Route::Dfn3 => match &mut self.dfn3 {
                Some(core) => core.reset().map_err(|e| format!("{e:?}")),
                None => Ok(()),
            },
            Route::V3 => self.core.reset().map_err(|e| format!("{e:?}")),
        }
    }

    /// The route whose output is heard now (the previous one during a transition).
    #[must_use]
    pub fn audible_route(&self) -> Route {
        self.transition.map_or_else(|| self.route(), |t| t.from)
    }

    /// Whether a route change is still warming up.
    #[must_use]
    pub const fn in_transition(&self) -> bool {
        self.transition.is_some()
    }

    /// One hop of the neural model.
    ///
    /// On a route change (noise model switch, isolation on/off) the entered route starts from a
    /// reset stream and runs in parallel with the one that was heard for
    /// [`warmup_hops`] hops (its latency plus a few), whose output stays the output; then one
    /// hop cross-fades to the entered route. No hop is silent and the output never jumps; when
    /// the latencies differ the timeline moves by the difference, under the cross-fade.
    /// Changing again during the warm-up restarts it (or cancels it, back to the route heard).
    /// Before any audio (fresh filter, after a reset) the new route is entered directly.
    fn neural_hop(&mut self, input: &AudioFrame) -> Result<AudioFrame, String> {
        let route = self.route();
        if route != self.last_route {
            let previous = self.last_route;
            self.last_route = route;
            if self.last_route_live {
                let from = self.transition.map_or(previous, |t| t.from);
                if from == route {
                    // Back to the route still heard: it never stopped, nothing to warm up.
                    self.transition = None;
                } else {
                    self.reset_route(route)?;
                    self.transition = Some(Transition {
                        from,
                        warm_left: warmup_hops(route),
                    });
                }
            } else {
                self.transition = None;
                self.reset_route(route)?;
            }
        }
        self.last_route_live = true;
        let Some(transition) = self.transition else {
            return self.run_route(route, input);
        };
        let mut entered = self.run_route(route, input)?;
        let Ok(left) = self.run_route(transition.from, input) else {
            self.transition = None;
            return Ok(entered);
        };
        if transition.warm_left > 0 {
            self.transition = Some(Transition {
                warm_left: transition.warm_left - 1,
                ..transition
            });
            return Ok(left);
        }
        self.transition = None;
        let equal_power = route_latency(transition.from) != route_latency(route);
        crossfade(&left, &mut entered, equal_power);
        Ok(entered)
    }

    /// Whether the v7 processes the hops now.
    #[must_use]
    pub const fn v7_active(&self) -> bool {
        self.v7_active
    }

    /// Drops the v7 (tests of the v3 conditioning path, i.e. a package without the v7 archive).
    #[doc(hidden)]
    pub fn disable_v7(&mut self) {
        self.v7 = None;
        self.v7_active = false;
    }

    /// Whether the pDFNet3 Pro v7 is loaded.
    #[must_use]
    pub const fn v7_loaded(&self) -> bool {
        self.v7.is_some()
    }

    /// Switches the hops to the v7 conditioned on a v7 profile (fresh stream when it was off).
    fn activate_v7(
        &mut self,
        embedding: &[f32],
        tokens: &[f32],
        eq: Option<&realtime_noise_model::BandGains>,
    ) -> Result<(), String> {
        let Some(v7) = &mut self.v7 else {
            return Err("pDFNet3 Pro v7 not loaded".to_owned());
        };
        let factors = match eq {
            Some(gains) if !gains.is_neutral() => Some(
                realtime_noise_model::spectral_eq::bin_factors(gains, v7.erb_band_widths())
                    .map_err(|e| format!("{e:?}"))?,
            ),
            _ => None,
        };
        v7.set_profile(embedding, tokens)
            .map_err(|e| format!("{e:?}"))?;
        v7.set_spectral_eq_factors(factors)
            .map_err(|e| format!("{e:?}"))?;
        self.v7_active = true;
        Ok(())
    }

    /// One hop through the neural core and the studio chain.
    pub fn process(&mut self, input: &AudioFrame) -> Result<AudioFrame, String> {
        let mut out = self.neural_hop(input)?;
        let preset = self.control.preset();
        if preset != self.applied_preset {
            self.chain.set_preset(preset);
            self.applied_preset = preset;
        }
        let leveler = self.control.leveler_intensity();
        if leveler != self.applied_leveler {
            self.chain.set_leveler_intensity(leveler);
            self.applied_leveler = leveler;
        }
        self.chain.process(&mut out);
        if out.iter().all(|s| s.is_finite()) {
            Ok(out)
        } else {
            Err("non-finite output".to_owned())
        }
    }

    /// Back to the start of a stream, as if the filter had just been created: zeroes the STFT
    /// memories, the recurrent state of the v3/v2 engine (active and standby), the v7 stream
    /// (FIFOs, the states of its graphs, gate C, level FIR) and the studio chain (filters,
    /// envelopes, limiter look-ahead). The voice profile, the speaker tokens, the EQ, the preset,
    /// the leveler intensity and the loaded models are kept.
    ///
    /// Called when capture resumes after an idle pause: without it the first hops would replay
    /// audio buffered before the pause (up to ~240 ms with the v7).
    pub fn reset_stream(&mut self) -> Result<(), String> {
        self.core.reset().map_err(|e| format!("{e:?}"))?;
        if let Some(v7) = &mut self.v7 {
            v7.reset();
        }
        if let Some(core) = &mut self.dfn3 {
            core.reset().map_err(|e| format!("{e:?}"))?;
        }
        self.last_route_live = false;
        self.transition = None;
        let preset = self.control.preset();
        let leveler = self.control.leveler_intensity();
        let mut chain = StudioChain::new(preset);
        chain.set_leveler_intensity(leveler);
        self.chain = chain;
        self.applied_preset = preset;
        self.applied_leveler = leveler;
        Ok(())
    }

    #[must_use]
    pub fn algorithmic_latency_samples(&self) -> u32 {
        route_latency(self.audible_route()) + self.chain.latency_samples()
    }

    #[must_use]
    pub const fn model_kind(&self) -> ModelKind {
        self.core.kind
    }

    #[must_use]
    pub fn core(&self) -> &NeuralCore {
        &self.core
    }

    pub fn core_mut(&mut self) -> &mut NeuralCore {
        &mut self.core
    }

    /// Applies `profile`:
    /// - v2 profile on the v3 model: `speaker_embedding` (+ `speaker_present = 1`) and the EQ;
    /// - v1 profile on the v2 stateful model: `FiLM` (scaled by `intensity`, as before) and the EQ;
    /// - v1 profile on the v3 model: outdated → neutral voice, no EQ ([`ProfileOutcome::Outdated`]);
    /// - v2 profile on the v2 stateful model: the EQ only (that model cannot use an embedding).
    ///
    /// `intensity` 0 turns the speaker part off (`speaker_present = 0`, zeros); any other value
    /// feeds the embedding as stored (the model was trained with `speaker_present` in {0, 1}).
    /// Nothing changes on error.
    pub fn apply_profile(
        &mut self,
        profile: &StoredProfile,
        intensity: u8,
    ) -> Result<ProfileOutcome, String> {
        if self.noise_model == NoiseModel::Dfn3 {
            return self.apply_profile_eq_only(profile);
        }
        if let (ModelKind::V3Full, StoredProfile::V2(p)) = (self.core.kind, profile)
            && self.v7.is_some()
        {
            // The v7 is the isolation model with a profile; the v3 runs neutral (intensity 0
            // keeps the profile EQ on it, as before).
            let Some(tokens) = p.speaker_tokens()? else {
                eprintln!(
                    "[clearcore_filter] voice profile built for {} has no pDFNet3 Pro v7 data \
                     (speaker tokens): not applied, record a new voice profile",
                    p.model_id
                );
                self.clear_profile()?;
                return Ok(ProfileOutcome::Outdated);
            };
            if intensity == 0 {
                self.set_profile_parts(p.eq.clone(), Conditioning::default())?;
                self.v7_active = false;
            } else {
                let embedding = p.speaker_embedding()?;
                self.activate_v7(&embedding, &tokens, p.eq.as_ref())?;
                // Neutral v3 underneath, ready for the switch back.
                let _ = self.set_profile_parts(None, Conditioning::default());
            }
            self.active_profile_id = Some(profile.id().to_owned());
            return Ok(ProfileOutcome::Applied);
        }
        let (eq, conditioning) = match (self.core.kind, profile) {
            (ModelKind::V3Full, StoredProfile::V2(p)) => (
                p.eq.clone(),
                Conditioning {
                    embedding: if intensity > 0 {
                        Some(p.speaker_embedding()?)
                    } else {
                        None
                    },
                    film: None,
                },
            ),
            (ModelKind::V3Full, StoredProfile::V1(_)) => {
                self.clear_profile()?;
                return Ok(ProfileOutcome::Outdated);
            }
            (ModelKind::V2Film, StoredProfile::V1(p)) => (
                p.eq.clone(),
                Conditioning {
                    embedding: None,
                    film: Some(p.film.with_intensity(intensity)),
                },
            ),
            (ModelKind::V2Film, StoredProfile::V2(p)) => (p.eq.clone(), Conditioning::default()),
            // The main core never runs the DeepFilterNet3; its profiles are EQ only anyway.
            (ModelKind::Dfn3, StoredProfile::V2(p)) => (p.eq.clone(), Conditioning::default()),
            (ModelKind::Dfn3, StoredProfile::V1(p)) => (p.eq.clone(), Conditioning::default()),
        };
        self.set_profile_parts(eq, conditioning)?;
        self.active_profile_id = Some(profile.id().to_owned());
        Ok(ProfileOutcome::Applied)
    }

    /// `dfn3` mode: the profile (any version, with or without v7 tokens) only sets the EQ of
    /// the `DeepFilterNet3` core; no speaker conditioning anywhere (v3 neutral, v7 off). Without
    /// the `DeepFilterNet3` core the EQ goes to the neutral v3 (noise reduction only either way).
    pub fn apply_profile_eq_only(
        &mut self,
        profile: &StoredProfile,
    ) -> Result<ProfileOutcome, String> {
        let eq = match profile {
            StoredProfile::V2(p) => p.eq.clone(),
            StoredProfile::V1(p) => p.eq.clone(),
        };
        self.v7_active = false;
        if let Some(core) = &mut self.dfn3 {
            core.set_eq(eq).map_err(|e| format!("{e:?}"))?;
            self.set_profile_parts(None, Conditioning::default())?;
        } else {
            self.set_profile_parts(eq, Conditioning::default())?;
        }
        self.active_profile_id = Some(profile.id().to_owned());
        Ok(ProfileOutcome::Applied)
    }

    /// Whether the active core applies a profile EQ now.
    #[must_use]
    pub fn eq_active(&self) -> bool {
        match (self.route(), &self.dfn3) {
            (Route::Dfn3, Some(core)) => core.eq_active(),
            _ => self.core.eq_active(),
        }
    }

    /// Neutral conditioning, no EQ (on every core).
    pub fn clear_profile(&mut self) -> Result<(), String> {
        self.set_profile_parts(None, Conditioning::default())?;
        if let Some(core) = &mut self.dfn3 {
            core.set_eq(None).map_err(|e| format!("{e:?}"))?;
        }
        self.v7_active = false;
        self.active_profile_id = None;
        Ok(())
    }

    fn set_profile_parts(
        &mut self,
        eq: Option<realtime_noise_model::BandGains>,
        conditioning: Conditioning,
    ) -> Result<(), String> {
        let previous = self.core_conditioning();
        self.core
            .set_conditioning(conditioning)
            .map_err(|e| format!("{e:?}"))?;
        if let Err(e) = self.core.set_eq(eq) {
            let _ = self.core.set_conditioning(previous);
            return Err(format!("{e:?}"));
        }
        Ok(())
    }

    fn core_conditioning(&self) -> Conditioning {
        self.core.conditioning().clone()
    }

    /// Reads the active profile from `ProfileStore::default_dir()` honouring `settings.json`.
    /// Returns the C codes of `clearcore_filter_reload_active_profile`.
    pub fn reload_active_profile(&mut self) -> i32 {
        self.apply_reload(&ReloadInput::read())
    }

    /// [`Self::reload_active_profile`] with the settings already read.
    pub fn reload_with(&mut self, settings: &Settings) -> i32 {
        self.apply_reload(&ReloadInput::read_with(settings.clone()))
    }

    /// Applies a [`ReloadInput`] read beforehand (no disk I/O here, so a caller can read it
    /// outside the lock it shares with the audio thread): switches the noise model, then applies
    /// the stored profile (`dfn3`: its EQ whatever `voice_isolation_enabled` says, since the
    /// profile is optional there and never isolates).
    pub fn apply_reload(&mut self, input: &ReloadInput) -> i32 {
        let neutral = |f: &mut Self| if f.clear_profile().is_ok() { 0 } else { -4 };
        if self.set_noise_model(input.settings.noise_model).is_err() {
            return -4;
        }
        match &input.profile {
            ProfileRead::Skipped | ProfileRead::NoStore | ProfileRead::Absent => neutral(self),
            ProfileRead::Invalid => -2,
            ProfileRead::Found(profile) => {
                match self.apply_profile(profile, input.settings.voice_isolation_intensity) {
                    Ok(ProfileOutcome::Applied) => 1,
                    Ok(ProfileOutcome::Outdated) => 0,
                    Err(_) => -4,
                }
            }
        }
    }

    /// Diagnostics as a JSON object (see `clearcore_filter_status_json`).
    #[must_use]
    pub fn status_json(&self) -> String {
        let route = self.audible_route();
        let core = match (route, &self.dfn3) {
            (Route::Dfn3, Some(core)) => core,
            _ => &self.core,
        };
        let latency = core.engine.latency();
        serde_json::json!({
            "model": match route {
                Route::V7 => V7_MODEL_ID,
                Route::V3 | Route::Dfn3 => core.kind.name(),
            },
            "noise_model": self.noise_model.as_str(),
            "v7_loaded": self.v7.is_some(),
            "dfn3_loaded": self.dfn3.is_some(),
            "model_switching": self.transition.is_some(),
            "latency_samples": self.algorithmic_latency_samples(),
            "backend": core.engine.label(),
            "fallback_reason": core.engine.fallback_reason(),
            "standby": core.engine.has_standby(),
            "profile_id": self.active_profile_id,
            "speaker_conditioning": route == Route::V7 || core.speaker_active(),
            "eq": core.eq_active(),
            "silent_hops": core.silent_hops(),
            "latency_us": {
                "hops": latency.hops,
                "p50": latency.p50_us,
                "p99": latency.p99_us,
                "max": latency.max_us,
            },
        })
        .to_string()
    }
}

/// What a reload found on disk for the active profile.
#[derive(Debug)]
enum ProfileRead {
    /// Not read: the isolation model with `voice_isolation_enabled` off runs neutral.
    Skipped,
    /// No profile store directory on this system.
    NoStore,
    /// No `active_profile.json`.
    Absent,
    /// A profile file exists but failed verification (permissions, JSON, hash).
    Invalid,
    Found(StoredProfile),
}

/// `settings.json` and the active profile read from disk, ready for
/// [`ClearcoreFilter::apply_reload`]. Reading touches no filter state, so it can run without
/// the lock the helper shares with the audio thread.
#[derive(Debug)]
pub struct ReloadInput {
    settings: Settings,
    profile: ProfileRead,
}

impl ReloadInput {
    /// Reads `settings.json` (default path) and the active profile.
    #[must_use]
    pub fn read() -> Self {
        Self::read_with(Settings::load(&default_settings_path()))
    }

    /// Reads the active profile for `settings`.
    #[must_use]
    pub fn read_with(settings: Settings) -> Self {
        let profile = if !settings.voice_isolation_enabled && settings.noise_model.isolates_voice()
        {
            ProfileRead::Skipped
        } else {
            match ProfileStore::default_dir() {
                None => ProfileRead::NoStore,
                Some(dir) => {
                    match StoredProfile::load_secure(&dir.join(ACTIVE_PROFILE_FILE_NAME)) {
                        Err(_) => ProfileRead::Invalid,
                        Ok(None) => ProfileRead::Absent,
                        Ok(Some(profile)) => ProfileRead::Found(profile),
                    }
                }
            }
        };
        Self { settings, profile }
    }
}

fn repo_root_from(ptr: *const c_char) -> Option<&'static Path> {
    if ptr.is_null() {
        return Some(Path::new("."));
    }
    // SAFETY: the caller passes a valid NUL-terminated string that outlives the call; the path
    // is only used during `clearcore_filter_create`.
    let c_str = unsafe { CStr::from_ptr(ptr) };
    c_str.to_str().ok().map(Path::new)
}

/// Create a new neural filter instance.
///
/// Resolves the model fail-closed (v3 FULL, else v2 stateful Pro; never a base model), compiles it
/// for the `backend` of `settings.json` (or `CLEARCORE_FILTER_BACKEND`) and applies the persisted
/// active profile. Returns `NULL` on any failure. The studio preset starts at `Off`.
///
/// # Safety
/// If `repo_root_path` is non-null, it must be a valid null-terminated C string. Performs disk
/// I/O and compilation: call from a control thread, never from the realtime audio callback.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn clearcore_filter_create(
    repo_root_path: *const c_char,
) -> *mut ClearcoreFilter {
    let Some(repo_root) = repo_root_from(repo_root_path) else {
        return std::ptr::null_mut();
    };
    let settings = Settings::load(&default_settings_path());
    let backend = select::requested_backend(settings.backend.as_deref());
    match ClearcoreFilter::new(repo_root, backend.as_deref()) {
        Ok(mut filter) => {
            // Best effort: a missing or corrupt profile leaves the filter neutral.
            let _ = filter.reload_active_profile();
            Box::into_raw(Box::new(filter))
        }
        Err(error) => {
            eprintln!(
                "[clearcore_filter] create failed for {}: {error}",
                repo_root.display()
            );
            std::ptr::null_mut()
        }
    }
}

/// Process a single 480-sample (10 ms @ 48 kHz) audio frame. Returns 0, -1 on NULL arguments and
/// -2 on an inference error (the output is left untouched).
///
/// # Safety
/// `filter` must be a valid pointer returned by `clearcore_filter_create`.
/// `in_samples` and `out_samples` must each point to at least 480 contiguous `f32` samples.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn clearcore_filter_process(
    filter: *mut ClearcoreFilter,
    in_samples: *const f32,
    out_samples: *mut f32,
) -> i32 {
    if filter.is_null() || in_samples.is_null() || out_samples.is_null() {
        return -1;
    }
    let filter_ref = unsafe { &mut *filter };
    let mut in_frame: AudioFrame = [0.0; 480];
    in_frame.copy_from_slice(unsafe { std::slice::from_raw_parts(in_samples, 480) });
    match filter_ref.process(&in_frame) {
        Ok(out) => {
            unsafe { std::slice::from_raw_parts_mut(out_samples, 480) }.copy_from_slice(&out);
            0
        }
        Err(_) => -2,
    }
}

/// Reset the streaming state (see [`ClearcoreFilter::reset_stream`]): the next hop behaves as the
/// first hop of a freshly created filter with the same profile, preset and models. Returns `0`,
/// `-1` for NULL, `-2` when an engine failed to reset (the filter stays usable).
///
/// # Safety
/// `filter` must be a valid pointer from `clearcore_filter_create`, or NULL. Same thread as
/// `clearcore_filter_process` (never concurrently with it): the helper calls it from the capture
/// callback, right before the first hop after a resume.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn clearcore_filter_reset(filter: *mut ClearcoreFilter) -> i32 {
    if filter.is_null() {
        return -1;
    }
    match unsafe { &mut *filter }.reset_stream() {
        Ok(()) => 0,
        Err(_) => -2,
    }
}

/// Select the studio finishing preset (`0` Off, `1` Natural, `2` Podcast, `3` Broadcast).
/// Returns `0`, `-1` for NULL, `-3` for an unknown value.
///
/// # Safety
/// `filter` must be a valid pointer from `clearcore_filter_create`, or NULL; same thread as
/// `clearcore_filter_process`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn clearcore_filter_set_preset(
    filter: *mut ClearcoreFilter,
    preset: u8,
) -> i32 {
    if filter.is_null() {
        return -1;
    }
    let Some(preset) = Preset::from_u8(preset) else {
        return -3;
    };
    unsafe { &*filter }.control.set_preset(preset);
    0
}

/// Set the voice auto-leveler intensity (0–100). Returns `0`, or `-1` for NULL.
///
/// # Safety
/// `filter` must be a valid pointer from `clearcore_filter_create`, or NULL.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn clearcore_filter_set_leveler_intensity(
    filter: *mut ClearcoreFilter,
    intensity: u8,
) -> i32 {
    if filter.is_null() {
        return -1;
    }
    unsafe { &*filter }.control.set_leveler_intensity(intensity);
    0
}

/// Destroy and free a neural filter instance.
///
/// # Safety
/// `filter` must be a valid pointer returned by `clearcore_filter_create` or NULL.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn clearcore_filter_free(filter: *mut ClearcoreFilter) {
    if !filter.is_null() {
        drop(unsafe { Box::from_raw(filter) });
    }
}

/// Activate a voice profile from a JSON payload (schema v2: speaker embedding + EQ; or v1).
/// Applied at full intensity.
///
/// Returns `0` applied; `-1` NULL argument; `-2` non-UTF-8, invalid JSON, unknown version or
/// integrity mismatch; `-3` a v1 profile on the v3 model (outdated: neutral voice applied, the
/// filter keeps running); `-4` conditioning error (previous profile kept).
///
/// # Safety
/// `filter` must be a valid pointer from `clearcore_filter_create` or NULL. Call outside the
/// realtime callback and not concurrently with `clearcore_filter_process` on the same handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn clearcore_filter_set_voice_profile(
    filter: *mut ClearcoreFilter,
    profile_json: *const c_char,
) -> i32 {
    if filter.is_null() || profile_json.is_null() {
        return -1;
    }
    let filter_ref = unsafe { &mut *filter };
    let Ok(json) = unsafe { CStr::from_ptr(profile_json) }.to_str() else {
        return -2;
    };
    let Ok(profile) = StoredProfile::from_json(json) else {
        return -2;
    };
    match filter_ref.apply_profile(&profile, 100) {
        Ok(ProfileOutcome::Applied) => 0,
        Ok(ProfileOutcome::Outdated) => -3,
        Err(_) => -4,
    }
}

/// Clear the active voice profile (neutral conditioning, no EQ). `0`, `-1` NULL, `-2` error.
///
/// # Safety
/// Same contract as `clearcore_filter_set_voice_profile`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn clearcore_filter_clear_voice_profile(filter: *mut ClearcoreFilter) -> i32 {
    if filter.is_null() {
        return -1;
    }
    match unsafe { &mut *filter }.clear_profile() {
        Ok(()) => 0,
        Err(_) => -2,
    }
}

/// Reload the persisted `active_profile.json` from `ProfileStore::default_dir()`, honouring
/// `voice_isolation_enabled`/`_intensity` of `settings.json`.
///
/// Returns `1` loaded and applied; `0` none, isolation disabled, or a v1 profile on the v3 model
/// (outdated → neutral voice); `-1` NULL; `-2` a profile file exists but
/// failed verification (permissions, JSON, hash; previous state kept); `-4` conditioning error.
///
/// # Safety
/// Disk I/O: call from a control thread, never inside the audio callback, and not concurrently
/// with `clearcore_filter_process` on the same handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn clearcore_filter_reload_active_profile(
    filter: *mut ClearcoreFilter,
) -> i32 {
    if filter.is_null() {
        return -1;
    }
    unsafe { &mut *filter }.reload_active_profile()
}

/// Opaque result of `clearcore_filter_reload_prepare`.
pub struct ClearcoreReload(ReloadInput);

/// First half of `clearcore_filter_reload_active_profile`: reads `settings.json` and the
/// active profile (disk I/O, JSON, integrity check) without touching any filter, so the caller
/// can do it outside the lock it shares with the audio thread. Never NULL. Free the result with
/// `clearcore_filter_reload_free` (or hand it to `clearcore_filter_reload_apply` and then free).
#[unsafe(no_mangle)]
pub extern "C" fn clearcore_filter_reload_prepare() -> *mut ClearcoreReload {
    Box::into_raw(Box::new(ClearcoreReload(ReloadInput::read())))
}

/// Second half: applies a prepared reload (noise model switch + profile), in memory only.
/// Same return codes as `clearcore_filter_reload_active_profile`; `-1` for a NULL argument.
/// `reload` stays owned by the caller.
///
/// # Safety
/// `filter` from `clearcore_filter_create`, `reload` from `clearcore_filter_reload_prepare`
/// (or NULL). Not concurrently with `clearcore_filter_process` on the same handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn clearcore_filter_reload_apply(
    filter: *mut ClearcoreFilter,
    reload: *const ClearcoreReload,
) -> i32 {
    if filter.is_null() || reload.is_null() {
        return -1;
    }
    let input = unsafe { &(*reload).0 };
    unsafe { &mut *filter }.apply_reload(input)
}

/// Frees a prepared reload.
///
/// # Safety
/// `reload` from `clearcore_filter_reload_prepare` or NULL, freed once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn clearcore_filter_reload_free(reload: *mut ClearcoreReload) {
    if !reload.is_null() {
        drop(unsafe { Box::from_raw(reload) });
    }
}

/// `1`: the loaded model consumes a speaker (v3 embedding or v2 `FiLM`); `-1` for NULL.
///
/// # Safety
/// `filter` must be a valid pointer from `clearcore_filter_create` or NULL.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn clearcore_filter_supports_voice_profile(
    filter: *mut ClearcoreFilter,
) -> i32 {
    if filter.is_null() {
        return -1;
    }
    i32::from(unsafe { &*filter }.core.engine.supports_speaker())
}

/// `1` when a voice profile is active, `0` when neutral, `-1` for NULL.
///
/// # Safety
/// `filter` must be a valid pointer from `clearcore_filter_create` or NULL.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn clearcore_filter_is_voice_profile_active(
    filter: *mut ClearcoreFilter,
) -> i32 {
    if filter.is_null() {
        return -1;
    }
    i32::from(unsafe { &*filter }.active_profile_id.is_some())
}

/// Writes the diagnostics JSON (`model`, `backend`, `fallback_reason`, `standby`, `profile_id`,
/// `speaker_conditioning`, `eq`, `silent_hops`, `latency_us` {`hops`,`p50`,`p99`,`max`}) into
/// `buf` (NUL-terminated, truncated to `len - 1` bytes). Returns the full length without the NUL,
/// or `-1` when `filter` is NULL. `buf` may be NULL with `len` 0 to query the length.
///
/// # Safety
/// `filter` as above; `buf` must point to `len` writable bytes when non-NULL. Same thread as
/// `clearcore_filter_process` (it reads the latency record).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn clearcore_filter_status_json(
    filter: *mut ClearcoreFilter,
    buf: *mut c_char,
    len: usize,
) -> i32 {
    if filter.is_null() {
        return -1;
    }
    let json = unsafe { &*filter }.status_json();
    if !buf.is_null() && len > 0 {
        let n = json.len().min(len - 1);
        unsafe {
            std::ptr::copy_nonoverlapping(json.as_ptr(), buf.cast::<u8>(), n);
            *buf.add(n) = 0;
        }
    }
    i32::try_from(json.len()).unwrap_or(i32::MAX)
}

#[cfg(test)]
mod tests;
