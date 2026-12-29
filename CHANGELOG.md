# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

ClearCore is a first-party, cross-platform realtime AI noise-suppression virtual microphone powered by DeepFilterNet3 ONNX, ONNX Runtime (`ort` v2) neural streaming, Target Speaker Extraction (DFNet-TSE-MHCA), PipeWire C bridge (Linux), WaveRT PortCls kernel driver (Windows), CoreAudio HAL (macOS), and a resilient Rust supervisor daemon.

## [Unreleased]

## [0.1.0-beta.5] - 2026-12-29

### Fixed
- **TensorRT compile from the app**: `trtexec` now receives an `LD_LIBRARY_PATH` with the TensorRT library directories, so it no longer fails to load `libnvinfer`.
- The source ONNX models and the compiled engines are found through the app's shared models lookup instead of the current working directory.
- A compile that produces no engine now reports a clear error instead of finishing silently.

### Changed
- Engines left in the old `~/.local/share/clearcore/models/tensorrt` are no longer detected; recompile them from the app.

## [0.1.0-beta.4] - 2026-12-15

### Added
- **Selectable AI model** ("Modelo de IA" card in the app, `settings.json` `noise_model`, IPC `SetNoiseModel`): `isolation-v7` (default, the pDFNet3 Pro v7 voice isolation of 0.1.0-beta.3, unchanged) or `dfn3`, the **original DeepFilterNet3** (noise reduction only, no voice isolation, 30 ms of model latency).
- The `dfn3` mode needs no voice enrollment; a stored voice profile is optional and only sets the spectral EQ (any profile version, with or without v7 tokens). The voice isolation toggle is hidden while it is selected.
- `models/stateful/` (the DeepFilterNet3 stateful graphs, `MIT OR Apache-2.0`, `NOTICE` with the attribution) is shipped again in every package (8.6 MB per copy; like the pDFNet3 Pro archives it is placed in `models/` and `resources/models/`, so ~17 MB installed); every graph is SHA-256 pinned at build (`package-app.mjs`, release workflow) and at load time.
- `GetStatus`: `noise_model`, `noise_models_available`, `voice_isolation_available`, `voice_profile_eq_only`; filter status JSON: `noise_model`, `dfn3_loaded`.

### Changed
- Model switches while audio flows are seamless: the virtual-mic filter keeps both models loaded, warms the entered one up from a reset stream in parallel while the previous one is still heard (its latency + 3 hops: 270 ms into the v7, 60 ms into the DeepFilterNet3), then cross-fades one 10 ms hop (equal-power when the latencies differ). No silent hop, no step. The PipeWire helper now serializes the filter between the audio thread (`trylock`; a busy hop falls back to the DSP suppressor, never blocks) and the main thread, which reads `settings.json` and the profile outside the lock and holds it only for the in-memory swap (`clearcore_filter_reload_prepare`/`_apply`/`_free`).
- `settings.json`: a `noise_model` of the wrong type falls back to the default model without discarding the rest of the file. `GetStatus.noise_models_available` lists `dfn3` only when `models/stateful/` is installed (the UI offers it only then).
- Isolation model unchanged: pDFNet3 Pro v7 (A2-300k), same archive and SHA-256 as 0.1.0-beta.3.

## [0.1.0-beta.3] - 2026-12-02

### Added
- **Voice protection in isolation mode (pDFNet3 Pro v7, H8 `neardet`)**, on by default: while the matching detector holds the target (p_target >= 0.35, 500 ms) the ZERO stage is vetoed; while a near voice cue is also on, the gate C does not cut and each bin keeps at least -6 dB of the unmasked input. Audible cuts in the user's speech drop from 7.7 to 0.65 per minute (enrollment as in the app); silence stays >= 32 dB; criteria C1/C6 improve. `CLEARCORE_V7_VOICE_HOLD=0` turns it off.

### Changed
- Trade-off of the protection: another voice is attenuated ~4.5 dB instead of 11-12 dB, and C8 (interferer-only segments attenuated >= 15 dB) drops from 60% to 37%.
- CPU of the isolation mode (release, 1 thread): tract 73 -> 102 ms/s, ONNX Runtime 42 -> 56 ms/s; worst hop unchanged.
- v7 parity vectors regenerated with VCTK 0.92 / LibriSpeech dev-clean speakers (CC BY 4.0, attribution in `crates/model/tests/fixtures/pdfnet3_v7/NOTICE.md`) instead of Common Voice.
- Isolation model unchanged: pDFNet3 Pro v7 (A2-300k), same archive and SHA-256 as 0.1.0-beta.2.

## [0.1.0-beta.2] - 2026-11-15

### Fixed
- **Virtual microphone resume after the idle pause (Linux)**: new optional C ABI `clearcore_filter_reset` zeroes all streaming state (v7 FIFOs, graph states, gate C, level FIR; v3 STFT and recurrent state of the active and standby engines; studio chain), keeping profile, tokens and models. The PipeWire helper requests it when capture is reactivated, so the first ~240 ms after a resume no longer replay pre-pause audio.
- **Monitor links no longer keep the model running (Linux)**: links reading the virtual mic with `link.passive`, `node.passive`, `stream.monitor` (pavucontrol level meters), `stream.capture.sink` or `media.category=Monitor` no longer count as consumers nor resume capture. The fixed 64-entry link table is gone.

### Changed
- CI (`ci.yml`) runs on GitHub-hosted `ubuntu-24.04` runners with Rust 1.90.0 pinned, keeping `--locked --offline` builds; clippy `-D warnings` is blocking again.
- The release workflow publishes `joaorura.Clearcore` to WinGet after the GitHub release (non-blocking job).
- Isolation model unchanged: pDFNet3 Pro v7 (A2-300k), same archive and SHA-256 as 0.1.0-beta.1.

## [0.1.0-beta.1] - 2026-11-15 (republished with pDFNet3 Pro v7)

### Added
- **pDFNet3 Pro v7 (A2-300k) with silence gate C for voice isolation**: with a voice profile applied (intensity > 0) the daemon (tract) and the virtual microphone (ONNX Runtime, 1 thread) run the v7 instead of the Pro v3 full; without a profile, or at intensity 0, the Pro v3 full keeps running in neutral mode. Contract in `docs/pdfnet3-pro-v7-stream.md`: six graphs, 22-frame encoder FIFO, 21-frame spectrum FIFO, 16 kHz level feature on the training FIR v1, gate C (-25 dB floor, 200 ms hangover). Total latency **240 ms** with a profile (30 ms without). Cost measured hop by hop on one thread: 79.9 ms (tract) and 41.8 ms (ORT) per second of audio. New archive `models/pdfnet3/pdfnet3-pro-v7-a2-300k-stateful-asset-v1.tar.gz` (14 175 123 bytes, SHA-256 pinned, +14 MB in every package).
- Voice profiles built from now on are v7 profiles (`model_id` `pdfnet3-pro-v7-a2-300k`, `speaker_tokens_b64` with the `enroll_tokens` output of the enrollment audio). A profile from an earlier release (no tokens) is not applied: the voice stays neutral and the daemon/filter log asks for a new enrollment. `GetStatus` adds `isolation_model_variant` (`pdfnet3-pro-v7` / `pdfnet3-pro-v3`).
- **Voice profile schema v2 (pDFNet3 Pro v3)**: the profile stores the ECAPA speaker embedding (`f32` x 192) produced by the v3 `enrollment.onnx`, the microphone EQ and the model id `pdfnet3-pro-v3-full`, instead of `FiLM` gamma/beta. The embedding aggregates the stored samples like the training (250 ms of zeros between samples, 12 s cap, 6 s minimum, one model call). A stored v1 profile is reported as outdated (`ENROLL_PROFILE_OUTDATED`, `voice_profile_state: "outdated"`) and the UI offers "Regenerar perfil", which rebuilds it from the saved samples without re-recording. `GetStatus` adds `voice_profile_state`, `voice_profile_outdated`, `voice_profile_can_regenerate`, `voice_profile_model_id` and `voice_profile_model_label` (see `docs/ipc-v1.md`).
- **pDFNet3 Pro on OpenVINO (Intel NPU, GPU, CPU)**: selecting `openvino-npu`, `openvino-gpu`, `openvino-cpu` or `openvino` runs the bundled pDFNet3 Pro stateful export on OpenVINO with static shapes, the FiLM `gamma`/`beta` inputs fed (identity without a profile) and the profile EQ applied like tract; `voice_profile_supported` stays `true`. Any failure (runtime, plugin, device, compilation, real-time qualification) installs tract and reports the reason. `auto` stays on tract (see `docs/openvino.md`).
- Linux x64 and Windows x64 packages embed the OpenVINO 2026.4.1 runtime (CPU/GPU/NPU plugins, from the PyPI wheel pinned by SHA-256 in `packaging/openvino/openvino-runtime.lock`) under `resources/openvino` (+147 MiB unpacked, +49 MB in the tar.gz).
- `GetStatus`: `openvino_runtime` (`status`: `ok`, `not_found`, `incompatible_version`, `load_failed`, `npu_plugin_missing`, `npu_device_unavailable`; version, library, devices) and `backend_fallback` / `backend_fallback_reason`.

### Changed
- The OpenVINO loader accepts the 2025 and 2026 series (C ABI checked against the 2025.4 and 2026.4 headers and the exported symbols of 2025.4, 2026.0 and 2026.4) and finds `libopenvino_c.so*` by glob in `OPENVINO_LIB_PATH`, the embedded runtime, `/usr/lib64`, `/lib64` and `/usr/local/lib64`.
- `scripts/install-openvino.sh` only diagnoses and lists the NPU/GPU driver packages that exist on each distribution; `detect-hardware` recognizes the embedded runtime.

## [0.1.0-beta.1] - 2026-11-09 (first publication)

First beta release.

### Added
- **pDFNet3 Pro built in**: the isolation model (DeepFilterNet3 with FiLM speaker conditioning, checkpoint `pro-v2-mhca-k16-tse`, export `m3_deploy_pro_v3_20261013`) ships in every package under `models/pdfnet3/` and is loaded by default, with no path or environment variable: `pdfnet3-release-asset-v1.tar.gz` (daemon, tract) and `pdfnet3-stateful-asset-v1.tar.gz` (virtual microphone, ONNX Runtime). Both whole-file SHA-256 are pinned in `crates/model/src/pdfnet3_bundle.rs` and checked before loading (also by the package build and the release workflow). It is the only isolation model shipped; the paired enrollment model ships in `models/enrollment/`.
- `GetStatus`: `isolation_model` (`pdfnet3-pro`, `pdfnet3-dev`, `none`) and `isolation_model_error` (fixed `MODEL_*` code, never a path); the profile tab shows the code when the model cannot be loaded.
- **Voice enrollment and profile**: guided sample recording, profile build with microphone EQ, owner-only profile storage (`0600`/`0700`), voice isolation on/off and intensity, live profile reload in the virtual microphone.
  - The noisy-environment gate estimates the SNR on the raw recording (speech level against the noise floor of the pauses) and logs `snr_db`; `ENROLL_NOISY_ENVIRONMENT` has its own message.
  - The level gate measures only the active speech, with the same rule and threshold for sample ingest and profile build.
  - Stored samples keep weak speech: a bounded part of the denoiser residual is mixed back (attenuation capped at about 12 dB).
  - The UI follows the profile build job (loading state, resumes a running job; `GetStatus` exposes `active_enrollment_jobs`).
  - Recording feedback: smoothed dBFS level meter, low-speech-level warning and the label of the microphone in use, falling back to the system default microphone.
- **Native virtual microphone**: PipeWire bridge (`libclearcore_filter.so` + `pipewire_helper`) on Linux, WaveRT driver on Windows, CoreAudio HAL on macOS.
- **Studio DSP chain**: `Natural`, `Podcast`, `Broadcast`, `Off` (high-pass, gate/expander, EQ, de-esser, leveler, true-peak limiter).
- **Desktop app** (Electron/React): tray controls, level meters, A/B recording test, status telemetry.

### Behavior
- Every backend request runs the pDFNet3 Pro on tract (CPU); an accelerator request (OpenVINO, TensorRT) reports a CPU fallback with the reason, because those backends cannot feed the FiLM inputs.
- No fallback model: if the bundled pDFNet3 Pro is missing or fails verification, the daemon loads no isolation model and reports `isolation_model: "none"` with the code, and the virtual-microphone filter is not created.
- `voice_profile_supported` is true exactly when the live model can apply a profile; when false, building a profile is refused immediately with `ENROLL_BACKEND_UNSUPPORTED`.
- Enrollment samples are denoised with the same pDFNet3 Pro in neutral conditioning.
- The base DeepFilterNet3 (`models/stateful/`, its TensorRT engines, `vendor/approved/`) is not shipped; it stays in the repository for tests.
- Requires an x86-64 CPU with AVX2 for the isolation model; on ARM64 builds it reports `MODEL_LOAD_FAILED` (known limitation of this beta).
- Licensing: PolyForm Noncommercial License 1.0.0 (source code) and CC BY-NC 4.0 (models and documentation).

[0.1.0-beta.4]: https://github.com/joaorura/clearcore/releases/tag/v0.1.0-beta.4
[0.1.0-beta.3]: https://github.com/joaorura/clearcore/releases/tag/v0.1.0-beta.3
[0.1.0-beta.2]: https://github.com/joaorura/clearcore/releases/tag/v0.1.0-beta.2
[0.1.0-beta.1]: https://github.com/joaorura/clearcore/releases/tag/v0.1.0-beta.1
