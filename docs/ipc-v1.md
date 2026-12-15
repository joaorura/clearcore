# Local Control-Plane IPC Protocol (`realtime-noise.v1`)

## 1. Overview & Architectural Principles

The Project Hippocamp control plane operates via a local inter-process communication (IPC) channel (`crates/ipc`) connecting user-facing configuration frontends (CLI, systray app, settings UI) to the background daemon (`realtime-noise-service`).

Key architectural guarantees:
1. **Control-Plane Only (No Real-Time Audio):** The real-time audio stream is strictly forbidden over the IPC channel. Real-time audio stays entirely within the audio pipeline and lock-free ring buffers (`crates/contracts`, `crates/engine`). The single exception is voice enrollment: `AddVoiceSample` and `AddIntakeSuggestion` carry one bounded, base64-encoded recording (section 3.1) that the service denoises in memory and never writes to disk raw.
2. **Strict Protocol Versioning:** The protocol is version-tagged (`realtime-noise.v1`). Incompatible clients are rejected fail-closed with `VersionMismatch`.
3. **Session Decoupling & Safe Disconnect:** The daemon outlives client sessions. Frontends may disconnect, terminate, or reconnect arbitrarily without interrupting audio processing or engine state.
4. **Platform Transport:**
   - **Linux / macOS:** Local Unix domain stream socket (default `$XDG_RUNTIME_DIR/realtime-noise.sock` or `/tmp/realtime-noise.sock`).
   - **Windows:** Named pipe (`\\.\pipe\realtime-noise`).

---

## 2. Framing & Envelope Specification

Messages are formatted as single-line JSON records delimited by a newline (`\n`).

### 2.1 Request Envelope (`IpcRequest`)

```json
{
  "version": "realtime-noise.v1",
  "request_id": "req-1727726400000000",
  "command": "GetStatus",
  "payload": {}
}
```

| Field | Type | Description |
|---|---|---|
| `version` | `String` | Protocol version; must exactly match `"realtime-noise.v1"`. |
| `request_id` | `String` | Unique client request identifier, echoed in the response truncated to 64 characters (`MAX_ECHOED_REQUEST_ID_CHARS`). |
| `command` | `IpcCommand` | The requested command variant. |
| `payload` | `Value` | Command parameters or metadata (JSON object/null). |

### 2.2 Response Envelope (`IpcResponse`)

```json
{
  "version": "realtime-noise.v1",
  "request_id": "req-1727726400000000",
  "status": "Ok",
  "payload": {
    "state": "Running",
    "mode": "Active",
    "crash_count_15m": 0,
    "total_crashes": 0
  },
  "error": null
}
```

| Field | Type | Description |
|---|---|---|
| `version` | `String` | Protocol version (`"realtime-noise.v1"`). |
| `request_id` | `String` | Matches the `request_id` of the originating request. |
| `status` | `IpcStatus` | Execution status code. |
| `payload` | `Value` | Command output data or `{}`. |
| `error` | `Option<IpcErrorDetail>` | Present on error with `code` and `message`. |

### 2.3 Request line limit and fixed error messages

- **Line cap:** a request line (including its `\n`) may be at most `MAX_REQUEST_LINE_BYTES` = 32 MiB. The cap fits the largest enrollment payload (90 s x 48 kHz x 4 B = 17.28 MB of PCM, 23.04 MB after base64) plus the envelope. The reader never buffers more than the cap; a longer line is discarded up to its `\n` so the connection stays in sync, and the response is `InvalidCommand` with code `ENROLL_PAYLOAD_TOO_LARGE`.
- **Malformed requests:** a line that is not a valid request gets `InvalidCommand` with code `JSON_PARSE_ERROR` and the fixed message `"malformed request"` (the `request_id` is `"unknown"`). The parser error is never echoed. A line that is not valid UTF-8 gets the same answer (`JSON_PARSE_ERROR`, message `"malformed request"`).
- **No echo of client data:** `VERSION_MISMATCH` carries a fixed message and does not repeat the `version` the client sent. Error messages in general never echo request content (voice profile, audio, ids).
- A transport error on the connection ends that session; the daemon keeps running.

---

## 3. Command Definitions (`IpcCommand`)

### `GetStatus`
Retrieves current supervisor lifecycle state, operational mode, and crash telemetry.

- **Request:**
  ```json
  {"version":"realtime-noise.v1","request_id":"c1","command":"GetStatus","payload":{}}
  ```
- **Response Payload:**
  ```json
  {
    "state": "Running",
    "is_terminal": false,
    "can_restart": true,
    "mode": "Active",
    "crash_count_15m": 0,
    "total_crashes": 0,
    "active_voice_profile_id": "spk-1",
    "stored_voice_profile_id": "spk-1",
    "voice_profile_selected": true,
    "is_voice_profile_active": true,
    "voice_profile_error": null,
    "voice_profile_supported": true,
    "neural_eq_calibrated": true,
    "active_enrollment_jobs": [
      {"job_id": "profile-job-3", "kind": "profile", "stage": "trim"}
    ],
    "isolation_model": "pdfnet3-pro",
    "isolation_model_error": null,
    "dev_base_model": "base",
    "dev_base_model_error": null
  }
  ```
  (The payload also carries preset, backend and voice-sample fields, omitted here.)

  Voice profile fields:

  | Field | Meaning |
  | :--- | :--- |
  | `active_voice_profile_id` | Id of the profile **applied** on the service's backend, or `null`. Since this change it no longer means "stored on disk": a stored profile the backend rejected is reported as `null`. |
  | `stored_voice_profile_id` | Id of the profile persisted on disk (the one reloaded at startup and after a backend swap), or `null`. |
  | `voice_profile_selected` | `true` when `stored_voice_profile_id` is not `null`. |
  | `is_voice_profile_active` | `true` when `active_voice_profile_id` is not `null`. |
  | `voice_profile_error` | Generic, constant reason the stored profile is not applied (backend rejected it, file missing/unreadable, rollback failed) or the fixed code `ENROLL_PROFILE_OUTDATED` (a v1 profile is stored), or `null`. Never carries profile data or backend error text. |
  | `voice_profile_supported` | `true` exactly when the live backend's model declares the `FiLM` (`gamma`/`beta`) inputs, i.e. when `SetVoiceProfile`/the `apply` stage accept a conditioned profile (there is no "DSP bridge" that would accept one without applying it). With the bundled pDFNet3 Pro it is `true`, on tract and on OpenVINO (CPU/GPU/NPU: the stateful export's `gamma`/`beta` inputs are fed); it is `false` without a backend (isolation model unavailable) and on backends that reject every profile (DirectML, RyzenAI, TensorRT, Vulkan, CoreML, mocks, the base DFNet3 on any runtime). While `false`, `BuildVoiceProfile` answers `ENROLL_BACKEND_UNSUPPORTED` immediately. Clients that do not find the field must treat support as unknown. |
  | `voice_profile_state` | Additive (profile schema v2). `none`, `active` (stored and applied), `stored` (valid but not applied: isolation disabled or backend rejected it) or `outdated` (a v1 `FiLM` profile is on disk, see below). |
  | `voice_profile_outdated` | Additive. `true` when the stored profile is schema v1 (gamma/beta, made for the pre-v3 model). It is never applied: the audio stays neutral, `voice_profile_error` is `ENROLL_PROFILE_OUTDATED`, `stored_voice_profile_id` and `has_voice_profile` are `null`/`false`. The samples are still valid: `BuildVoiceProfile` regenerates the profile from them (no re-recording) and replaces the v1 file. |
  | `voice_profile_can_regenerate` | Additive. `true` when the profile is outdated and the active samples with audio add up to at least 6 s (enough for `BuildVoiceProfile`). |
  | `voice_profile_model_id` / `voice_profile_model_label` | Additive. The model the profile conditions: `"pdfnet3-pro-v3-full"` / `"pDFNet3 Pro v3"`. |
  | `isolation_model` | Isolation model of the live backend: `"pdfnet3-pro"` (the pDFNet3 Pro bundled under `<models>/pdfnet3/`, the only production model), `"pdfnet3-dev"` (development override, §3.1.7), `"none"` (no model loaded: the bundled one is missing or invalid; no fallback model is used) or `"base"` (embedding/test seams only). |
  | `isolation_model_error` | Fixed code while the isolation model is unavailable, else `null`: `MODEL_ASSET_NOT_FOUND`, `MODEL_ASSET_UNREADABLE`, `MODEL_ASSET_TOO_LARGE`, `MODEL_HASH_MISMATCH`, `MODEL_ARCHIVE_INVALID`, `MODEL_LOAD_FAILED`, `MODEL_NO_FILM`, and for an invalid override `MODEL_CONFIG_INCOMPLETE`/`MODEL_CONFIG_INVALID`. Never a path. |
  | `backend_fallback` / `backend_fallback_reason` | Additive. Whether the last backend selection (startup, `--backend`, `SetBackend`) did not get what was requested, and why (e.g. `pDFNet3 Pro no tract (CPU): OpenVINO falhou: NPU: ...`), else `false` / `null`. Same values as the `fallback`/`fallback_reason` of the `SetBackend` response, kept for clients that only poll `GetStatus`. |
  | `openvino_runtime` | Additive. The OpenVINO runtime the daemon would use, probed once per process: `status` (`ok`, `not_found`, `incompatible_version`, `load_failed`, `npu_plugin_missing`, `npu_device_unavailable`), `usable` (CPU inference possible), `message` (pt-BR), `version`, `library` (path of `libopenvino_c`), `source` (`env`, `embedded`, `system`), `devices` (`["CPU","GPU","NPU"]`), `npu_hardware` (`/dev/accel/accel*` present). |
  | `neural_eq_calibrated` | `true` when the **applied** profile (`active_voice_profile_id`) carries a microphone EQ; `false` without an applied profile or when it has no EQ. |
  | `active_enrollment_jobs` | Additive. Enrollment jobs still running, as `{"job_id": string, "kind": "sample" \| "profile", "stage": string}` (`job_id` is the same id `AddVoiceSample`/`AddIntakeSuggestion`/`BuildVoiceProfile` returned and `GetEnrollmentJob` accepts; `sample` = ingest of a sample or take, `profile` = profile build). `stage` is the stage the job was spawned with (`denoise` or `trim`), as in `GetEnrollmentJob`. Empty array when nothing runs; a finished job leaves the list at the next request. Clients that do not find the field must treat it as an empty list. |
  | `dev_base_model` | Development only. `"pdfnet3-dev"` while the live backend runs the unsigned development pDFNet3 (FiLM) loaded through `CLEARCORE_DEV_PDFNET3_ASSET`/`_SHA256` (§3.1.7); `"base"` otherwise (including the bundled pDFNet3 Pro; read `isolation_model`). Kept for older clients. |
  | `dev_base_model_error` | Fixed code when the development pDFNet3 was configured but is not in use, else `null`: `DEV_MODEL_CONFIG_INCOMPLETE` (only one of the two variables), `DEV_MODEL_CONFIG_INVALID` (relative or non-UTF-8 path, hash not 64 lowercase hex), `DEV_MODEL_ASSET_UNREADABLE`, `DEV_MODEL_ASSET_TOO_LARGE` (over 64 MiB), `DEV_MODEL_HASH_MISMATCH`, `DEV_MODEL_ARCHIVE_INVALID` (members other than exactly the four expected), `DEV_MODEL_LOAD_FAILED`, `DEV_MODEL_NO_FILM`. Never a path. The daemon then loads no isolation model (it does not fall back to the bundled one either) and `isolation_model_error` carries the same failure as `MODEL_*`. |

  Scope: "applied" means applied on the **service's own** backend. The packaged audio path
  (`filter-capi` / helper / virtual microphone) does not use the profile yet (stage 2). The
  fields are reported in every mode, including `Mute`, `Bypass` and `TerminalSafeState`.

### `SetVoiceProfile`
Applies a voice profile to the service backend, then persists it. The operation is transactional:
the profile is verified, applied to the backend and saved; if saving fails the backend returns to
the previous profile. `profile_json` is a schema v2 document (see "Voice profile v2"); a schema v1
(`FiLM`) document is refused with `ENROLL_PROFILE_OUTDATED` (status `InvalidCommand`).

- **Request:**
  ```json
  {"version":"realtime-noise.v1","request_id":"c6","command":{"SetVoiceProfile":{"profile_json":"{...}"}},"payload":{}}
  ```
- **Response Payload:**
  ```json
  {"active_voice_profile_id": "spk-1"}
  ```
- **Errors:**

  | Status | Code | Cause |
  | :--- | :--- | :--- |
  | `InvalidCommand` | `INVALID_COMMAND` | `profile_json` is not a valid voice profile (the message never echoes the input). |
  | `InternalError` | `NO_PROFILE_STORE` | The service has no profile storage configured. |
  | `InternalError` | `VOICE_PROFILE_NOT_APPLICABLE` | The active backend cannot apply this profile; nothing is persisted. |
  | `InternalError` | `INTERNAL_ERROR` | Persisting failed (`Failed to persist voice profile`); the backend was rolled back. |

### `ClearVoiceProfile`
Returns the backend to the neutral voice and removes the stored profile. Idempotent.

- **Request:**
  ```json
  {"version":"realtime-noise.v1","request_id":"c7","command":"ClearVoiceProfile","payload":{}}
  ```
- **Response Payload:**
  ```json
  {"active_voice_profile_id": null}
  ```
- **Errors:**

  | Status | Code | Cause |
  | :--- | :--- | :--- |
  | `InternalError` | `VOICE_PROFILE_CLEAR_FAILED` | The backend could not go neutral; disk and reported state are left untouched. |
  | `InternalError` | `INTERNAL_ERROR` | Removing the stored file failed; the backend was restored. |

### Voice profile v2 (pDFNet3 Pro v3)

The profile no longer carries `FiLM` gamma/beta. It stores the speaker embedding of the v3
enrollment model (`speaker_embedding`, ECAPA, `f32` x 192, L2-normalized), the microphone EQ and the
model id. File: `active_profile.json` in the profile store (`0600`, directory `0700`), written
atomically; `SetVoiceProfile.profile_json` carries the same document.

```json
{
  "version": 2,
  "id": "p-1730000000000-1", "name": "Voz", "created_at_utc": "2026-11-09T12:00:00Z",
  "model_id": "pdfnet3-pro-v3-full", "model_version": 3,
  "embedding_dim": 192,
  "speaker_embedding_b64": "<192 x f32 little-endian = 768 bytes, standard base64 with padding>",
  "eq": {"gains_db": [32 floats in [-6, 12] dB]},
  "integrity_hash": "<sha256 hex of the canonical JSON of every other field>"
}
```

- A document of another `model_id`/`model_version`, an embedding that is not 192 finite floats of
  unit norm (tolerance 1e-3), an EQ out of range or a wrong hash is refused (fail-closed).
- A **v1** file (`"version": 1`, `film` field) is reported as outdated (`voice_profile_state:
  "outdated"`, `voice_profile_error: "ENROLL_PROFILE_OUTDATED"`) and never applied. The stored
  samples stay valid: send `BuildVoiceProfile` (the UI's "Regenerar perfil") and the v2 profile
  replaces the v1 file. A v1 reader (`VoiceProfile::from_json`) rejects a v2 file with
  `UnsupportedVersion(2)`, so an old consumer stays neutral instead of misreading it.
- Delivery inside the service: `VoiceConditioning { profile_id, model_id, speaker_embedding:
  [f32; 192], eq: Option<BandGains>, intensity_percent }` through the `VoiceConditioningTarget`
  trait (`crates/service/src/voice_conditioning.rs`); `None` is the neutral voice. The virtual
  microphone filter reads the same `active_profile.json` (it must parse `version: 2` and
  `speaker_embedding_b64`); the service bumps the shared-state generation after every change.

### 3.1 Voice enrollment

Status: **development-integrated.** The pipeline runs on the service backend, but the packaged virtual microphone (`filter-capi` / helper) does not apply the profile yet, and there is no claim of improved isolation. The enrollment model is a development asset (section 3.1.7), not a distributed one.

Overview: the app sends a recording with `AddVoiceSample`; the service denoises it with the base DFNet3 in memory, measures its quality, stores the **denoised** WAV (16-bit, 48 kHz, mono; 25% of what the denoiser removed is mixed back, capping its attenuation at about -12 dB so weak speech is never gated into digital silence) and answers through a job. `BuildVoiceProfile` then joins the active samples of one microphone into a profile and applies it through the `SetVoiceProfile` transaction. The service never writes raw audio to disk (section 3.1.8).

#### 3.1.1 `AddVoiceSample`
Stores one recording as a gallery sample. Replaces the previous embedding-carrying form.

- **Request:**
  ```json
  {"version":"realtime-noise.v1","request_id":"e1","command":{"AddVoiceSample":{"name":"Take 1","pcm_f32_le_b64":"<base64>","sample_rate":48000,"device_label":"Built-in Microphone","device_id_hash":"3f2a..."}},"payload":{}}
  ```

  | Field | Meaning |
  | :--- | :--- |
  | `name` | Display name of the sample. |
  | `pcm_f32_le_b64` | Base64 of little-endian `f32` PCM, mono. Subject to the 32 MiB line cap. |
  | `sample_rate` | Capture sample rate; the pipeline expects `48000`. |
  | `device_label` | Display label of the physical capture device. |
  | `device_id_hash` | Stable hash of the device identifier, computed by the app. Identifies the microphone group used by the budget and the profile build. |

- **Response Payload (immediate):** `{"success": true, "job_id": "sample-job-1"}`. Sample ingestion jobs use the `sample-job-N` id format. The final result is read with `GetEnrollmentJob`.
- **Errors (immediate):** `INVALID_COMMAND` (status `InvalidCommand`, message `invalid sample metadata`) when `name` is empty or `name`, `device_label` or `device_id_hash` exceed 256 bytes; `ENROLL_INVALID_AUDIO` (a `sample_rate` other than `48000`, bad base64, empty or misaligned PCM); `ENROLL_PAYLOAD_TOO_LARGE` (more than 90 s of PCM); `ENROLL_BUSY` (two sample jobs already running; status `InternalError`); `ENROLL_MODEL_NOT_CONFIGURED` (status `InternalError`) when the service has no base denoiser (isolation model) available: the request is refused before the audio is decoded and nothing is stored. Errors found during processing (`ENROLL_CLIPPING`, `ENROLL_TOO_QUIET`, `ENROLL_BUDGET_EXCEEDED`, `ENROLL_FAILED`) arrive as the `failed` state of the job.
- **Rules:** a raw peak of `0.99` or more is rejected as clipping; an active-speech RMS (active frames only, pauses excluded; the profile build applies the same rule and threshold to the joined audio) below -40 dBFS is rejected as too quiet; if the microphone's used speech plus the sample's speech would exceed 90 s (section 3.1.5), nothing is stored and the job fails with `ENROLL_BUDGET_EXCEEDED` carrying `remaining_seconds`.

#### 3.1.2 `BuildVoiceProfile`
Builds a profile from the active samples of the **most recent sample's microphone** and applies it. Samples of other microphones stay in the gallery, flagged `other_microphone`, and are not used. The microphone EQ is estimated on the trimmed (20 ms frames, 40 ms margin), level-matched (gain limited to +/-12 dB), 20 ms-crossfaded speech. The speaker embedding comes from the stored samples **as stored** (clean mix, untrimmed), resampled 48 to 16 kHz and aggregated exactly like the training: in recording order, joined with 250 ms of zeros between samples, truncated to 12 s (192 000 samples); under 6 s is refused with `ENROLL_TOO_LITTLE_SPEECH`; the v3 `enrollment.onnx` runs **once** (no averaging of per-sample embeddings). The result is a schema v2 profile (section "Voice profile v2"); it also regenerates an outdated v1 profile from the saved samples.

- **Request:** `{"BuildVoiceProfile":{"name":"My voice"}}`
- **Response Payload (immediate):** `{"success": true, "job_id": "profile-job-1"}`. Profile build jobs use the `profile-job-N` id format.
- **Immediate errors:** `ENROLL_BACKEND_UNSUPPORTED` (the active backend cannot apply a voice profile, see `voice_profile_supported` in `GetStatus`; checked first after the name, before any audio is read; no job is created and samples are kept), `ENROLL_TOO_LITTLE_SPEECH` (no eligible sample group, or under 6 s of speech in it: record more with this microphone; no job is created), `ENROLL_BUSY` (two profile jobs already running; no job is created), `INVALID_COMMAND` for an invalid `name` (empty or over 256 bytes).
- **Job errors:** `ENROLL_MODEL_NOT_CONFIGURED` (the development model is loaded by the job: variables unset, archive missing, unreadable, oversized, or SHA-256 mismatch, stage `enroll`), `ENROLL_BUDGET_EXCEEDED` (more than 90 s found, e.g. data from before the budget; the builder never discards audio on its own), `ENROLL_BACKEND_UNSUPPORTED` (stage `apply`: the backend passed the up-front check but refused the built profile; the previous profile is kept), `ENROLL_FAILED` (including a sample WAV that cannot be read back, and stage `apply` when the profile could not be persisted or no profile store is attached).
- **Input:** the build reads only `samples/<id>.wav` inside the profile store (ids are validated); the `audio_path` stored in a manifest is never used.

#### 3.1.3 `GetEnrollmentJob`
Reads the state of a job started by `AddVoiceSample` or `BuildVoiceProfile`.

- **Request:** `{"GetEnrollmentJob":{"job_id":"sample-job-1"}}`. The service looks the id up in the sample table (`sample-job-N`) and in the profile table (`profile-job-N`); the ids are no longer `job-N`.
- **Response Payload:**
  ```json
  {
    "job_id": "sample-job-1",
    "state": "done",
    "stage": "denoise",
    "error_code": null,
    "remaining_seconds": null,
    "sample_id": "s-1760000000000-1",
    "profile_id": null,
    "take_id": null,
    "recorded": null,
    "reason": null,
    "quality": {"peak": 0.42, "rms_dbfs": -23.1, "active_fraction": 0.71, "speech_seconds": 8.4}
  }
  ```
  All keys are always present; unused ones are `null`.

  | Field | Meaning |
  | :--- | :--- |
  | `job_id` | The job id. |
  | `state` | `running`, `done` or `failed`. |
  | `stage` | Where the job is or stopped: `denoise` (sample jobs), `trim` (build jobs; also where a build reports `ENROLL_BUDGET_EXCEEDED` or an unreadable WAV), `eq`, `enroll`, `apply`, or `timeout` (a job still running after 10 minutes, failed by the watchdog with `ENROLL_FAILED`; see section 3.1.4). The stage of a running job is its starting stage; it is not updated while it runs. An over-load request is refused immediately with `ENROLL_BUSY` rather than as a `queued` job. |
  | `error_code` | Fixed `ENROLL_*` code when `state` is `failed`, otherwise `null`. |
  | `remaining_seconds` | Budget left; present on `ENROLL_BUDGET_EXCEEDED`. |
  | `sample_id` | Id of the stored sample (`AddVoiceSample` jobs, when done). |
  | `take_id` | Id of the stored call take (`AddIntakeSuggestion` jobs, when recorded). |
  | `recorded` | `AddIntakeSuggestion` jobs only: `true` when the take was stored, `false` when it was skipped. |
  | `reason` | `"budget"` when `recorded` is `false`, otherwise `null`. |
  | `profile_id` | Id of the applied profile (build jobs, when done). |
  | `quality` | `peak` (raw), `rms_dbfs` and `active_fraction` (denoised), `speech_seconds` (active speech after trimming). Sample and take jobs once applied, otherwise `null`. |

  An unknown or expired job id (or one without a valid prefix) returns `ENROLL_JOB_NOT_FOUND`. Each table keeps only the 64 most recent finished jobs.

#### 3.1.4 Job lifecycle
- `AddVoiceSample`, `AddIntakeSuggestion` and `BuildVoiceProfile` answer immediately with a `job_id` (`sample-job-N` or `profile-job-N`); the work runs on a worker thread.
- At most **2 jobs run at the same time per job table** (`MAX_RUNNING_JOBS`): two in the sample table (`AddVoiceSample` and `AddIntakeSuggestion` together) and two in the profile table (`BuildVoiceProfile`), so up to four in total. A further request to a full table is refused immediately with `ENROLL_BUSY`; no job is created. Retry after a job finishes.
- **Watchdog:** a job still `running` 10 minutes after it started becomes `failed` with `ENROLL_FAILED` and stage `timeout`, which frees its slot. The worker thread cannot be killed; its late result is discarded.
- A finished job does not change service state by itself: its result is **applied on the daemon thread at the start of the NEXT request** (any request, e.g. the periodic `GetStatus`). The client must therefore call `GetEnrollmentJob` periodically until `state` leaves `running`; the poll itself triggers the application. A job that finishes while no client is talking to the service waits for the next request.
- The profile of a build job is applied through the `SetVoiceProfile` transaction (apply to the backend, persist atomically, roll back on failure).
- Connection limits: the service serves **one client at a time**. Every accepted connection has a 30 s read and write timeout; a peer that stays idle longer, or never finishes a line, has its session ended (the daemon keeps accepting). A request line is read with a cap of 32 MiB; a longer line is discarded up to its newline and answered with `ENROLL_PAYLOAD_TOO_LARGE` (status `InvalidCommand`, request id `unknown`), and the connection stays usable.

#### 3.1.5 Changed commands and the speech budget
- **`ListVoiceSamples`:** `audio_path` is **not exposed** (neither for the stored WAV nor for legacy samples). Reply:
  ```json
  {
    "samples": [
      {"id": "s-1760000000000-1", "name": "Take 1", "timestamp": "1760000000000", "speech_seconds": 8.4,
       "device_label": "Built-in Microphone", "device_id_hash": "3f2a...", "is_active": true,
       "needs_reenroll": false, "used_in_profile": true, "other_microphone": false}
    ],
    "total_count": 1,
    "has_profile": false,
    "selected_device_id_hash": "3f2a...",
    "selected_device_label": "Built-in Microphone",
    "budget": {"used_seconds": 8.4, "max_seconds": 90.0, "remaining_seconds": 81.6}
  }
  ```
  `needs_reenroll` marks a migrated sample with no WAV (counts 0 s and must be recorded again). `other_microphone` marks a sample of a microphone other than the selected group (not used). The selected group is the `device_id_hash` of the most recent active sample that has audio; `selected_device_id_hash` is that hash and `selected_device_label` the label of its most recent sample, both `null` when no sample is eligible. `used_seconds` is the sum of `speech_seconds` of the active samples with audio in the selected group; with no eligible sample the budget is empty (`0` used, `90` remaining).
- **`AddIntakeSuggestion`:** `take_json` is a JSON **string** with the same audio as `AddVoiceSample`: `{"pcm_f32_le_b64":"<base64>","sample_rate":48000,"device_label":"...","device_id_hash":"...","name":"optional"}` (unknown fields are rejected; `device_label`, `device_id_hash` and `name` are optional). The old JSON form without PCM is refused with `INVALID_COMMAND` (`Invalid intake suggestion payload`). Audio errors are the immediate ones of `AddVoiceSample` (`ENROLL_INVALID_AUDIO`, `ENROLL_PAYLOAD_TOO_LARGE`, `ENROLL_BUSY`, and `ENROLL_MODEL_NOT_CONFIGURED` without a base denoiser). The reply is `{"success": true, "job_id": "sample-job-N"}`; the take is denoised like a sample and the outcome is read with `GetEnrollmentJob`: `recorded: true` with `take_id`, or `recorded: false, reason: "budget"` with `state: "done"` and **no error** when the microphone's `remaining_seconds` is under 5 s or the take's speech does not fit in it (nothing is stored). A budget skip is never a `failed` job.
- **`ListIntakeSuggestions`:** items carry `id`, `timestamp`, `duration_secs`, `snr`, `speech_seconds` and `device_label`; the audio path is not exposed. The reply adds `count`.
- **`ApproveIntakeSuggestion`:** rechecks the budget of the take's microphone before touching the take. If the take no longer fits, the call is refused with `ENROLL_BUDGET_EXCEEDED` (status `InvalidCommand`) and **the take is kept** so the user can free budget and approve again. On success: `{"success": true, "approved": true, "sample_id": "...", "has_profile": false}`. An unknown id returns `TAKE_NOT_FOUND`.
- **`DeleteVoiceSample`:** unchanged request; also removes the WAV. The client triggers a rebuild if it wants one. Only the user frees budget; nothing is deleted automatically.
- **`GetVoiceProfileEmbedding`:** **deprecated** (it exposed a placeholder embedding). It always answers the fixed error `DEPRECATED` (status `InvalidCommand`, message `deprecated`) until removed.
- **Legacy samples:** the gallery from before the pipeline is migrated once, in a single pass, into the profile store directory when the daemon starts. Migrated samples carry no audio and appear as `needs_reenroll`; a failed migration only logs a fixed line and never stops the daemon.

#### 3.1.6 Error codes
Codes are fixed strings with no free text and no echo of the payload (`crates/ipc/src/enrollment_codes.rs`).

| Code | Meaning |
| :--- | :--- |
| `ENROLL_CLIPPING` | The recording clips (raw peak at or above 0.99). Re-record at a lower input level. |
| `ENROLL_TOO_QUIET` | The active speech is quieter than -40 dBFS RMS (pauses excluded), at ingest or when the profile is built. |
| `ENROLL_TOO_LITTLE_SPEECH` | Less than 6 s of speech in the recording group (or no group). Immediate response of `BuildVoiceProfile`; record more with the same microphone. |
| `ENROLL_MODEL_NOT_CONFIGURED` | A model the pipeline needs is not available: the development enrollment model is absent, unreadable, oversized or its SHA-256 does not match (see below; reported by the build job, stage `enroll`), or the service has no base denoiser (isolation model) available (immediate response of `AddVoiceSample` and `AddIntakeSuggestion`). |
| `ENROLL_BUDGET_EXCEEDED` | The microphone would exceed 90 s of speech. Delete audio first. |
| `ENROLL_INVALID_AUDIO` | The audio payload is not valid (bad base64, wrong length, non-finite samples, unsupported sample rate). |
| `ENROLL_PAYLOAD_TOO_LARGE` | The request line exceeded 32 MiB (`MAX_REQUEST_LINE_BYTES`), or the PCM exceeded 90 s. |
| `ENROLL_JOB_NOT_FOUND` | Unknown or expired `job_id`. |
| `ENROLL_FAILED` | Generic failure of the pipeline (denoise, enrollment, persistence), including a job failed by the 10-minute watchdog (stage `timeout`). No detail is exposed. |
| `ENROLL_BUSY` | Two enrollment jobs are already running in that table; immediate response, no job is created; retry later. |
| `ENROLL_PROFILE_OUTDATED` | The stored voice profile is schema v1 (`FiLM`) and cannot condition the pDFNet3 Pro v3 (status `InvalidCommand`). Answer of `SetVoiceProfile` with a v1 document, and `GetStatus.voice_profile_error` while one is stored. Regenerate with `BuildVoiceProfile` from the saved samples; no re-recording. |
| `ENROLL_BACKEND_UNSUPPORTED` | The active isolation model cannot apply a voice profile (status `InternalError`). Immediate response of `BuildVoiceProfile` when `voice_profile_supported` is `false` (no job is created), or the `apply` stage of a build job when the backend refused the built profile. Samples and earlier profiles are kept. |

#### 3.1.7 Development model configuration
The enrollment model is loaded only when both environment variables are set for the service:

| Variable | Value |
| :--- | :--- |
| `CLEARCORE_DEV_ENROLLMENT_ASSET` | Absolute path of the pDFNet3 Pro v3 enrollment asset: either the `enrollment.onnx` itself (path ending in `.onnx`, input `audio` `[1, N]` 16 kHz with `N` in 96 000..=192 000, output `speaker_embedding` `[1, 192]`; the SHA-256 is then not required) or an archive that contains it (`voice-enrollment-asset-v1.tar.gz` layout). A v1 asset (outputs `gamma_*`/`beta_*`, no `speaker_embedding`) is refused at load with `ENROLL_MODEL_NOT_CONFIGURED`. |
| `CLEARCORE_DEV_ENROLLMENT_SHA256` | Expected SHA-256 of the **entire file**: 64 lowercase hex characters. |

The hash is checked over the whole file and only an allowlisted archive member (`enrollment.onnx`) is read. Without a valid configuration (variables unset, archive missing, unreadable or oversized, or a hash mismatch), `BuildVoiceProfile` jobs fail with `ENROLL_MODEL_NOT_CONFIGURED`; sample ingestion does not need the enrollment model (it needs only the base denoiser). The asset is not pinned in the registry, not signed and not distributed. Denoising uses the approved base DFNet3. Scope: development-integrated; the packaged virtual microphone does not apply the profile yet, and no improvement of voice isolation is claimed.

**Isolation model (bundled pDFNet3 Pro).** Every package ships the pDFNet3 Pro (FiLM) under `<models>/pdfnet3/` and the daemon loads it by default, with no variable: `pdfnet3-release-asset-v1.tar.gz` (tract export, whole-file SHA-256 `1cfa86c7…82c8` pinned in `crates/model/src/pdfnet3_bundle.rs`). The service checks the size (at most 64 MiB) and the whole-file hash **before decompressing**, then requires exactly the four flat members `enc.onnx`, `erb_dec.onnx`, `df_dec.onnx`, `config.ini`, loads them in tract and requires the FiLM inputs. While loaded, **every backend selection (startup `auto`, `--backend`, `SetBackend`) runs this model**: on `tract` by default (`auto`, `tract`, and any request that cannot run it), or on **OpenVINO** when an OpenVINO backend is requested (`openvino-npu`/`npu`, `openvino-gpu`/`gpu`, `openvino-cpu`, `openvino` = NPU then GPU then CPU): the daemon compiles the stateful export (`pdfnet3-stateful-asset-v1.tar.gz`, same pinned hash as the filter's) with static shapes and the FiLM inputs bound, runs the real-time qualification (5 warm-up hops, 3 timed hops under 9 ms) and installs it as `active_backend: "openvino-npu"` (etc.). Any OpenVINO failure (runtime missing or of an unsupported series, device or plugin missing, compilation error, deadline) installs tract instead and answers `fallback: true` with the reason, also reported by `GetStatus.backend_fallback_reason`. Either way `isolation_model` is `"pdfnet3-pro"` and `voice_profile_supported` is `true`, while `requested_backend` keeps what was asked; a TensorRT/other accelerator request answers `fallback: true` (those backends cannot feed the FiLM inputs). If the archive is missing or fails verification, the service logs a fixed line, installs **no** backend (`active_backend: "none"`, `isolation_model: "none"`, `isolation_model_error: MODEL_*`, `voice_profile_supported: false`): the base DFNet3 is no longer shipped and nothing falls back to it. Sample ingestion denoises with the same pDFNet3 Pro in neutral conditioning (no profile), a fresh backend per take; without it, sample ingestion fails with `ENROLL_MODEL_NOT_CONFIGURED`. The virtual microphone (`libclearcore_filter`) loads the stateful export of the same checkpoint, `pdfnet3-stateful-asset-v1.tar.gz` (SHA-256 `d1b9c2fd…d6a5`), on ONNX Runtime, and is not created without it.

Development override (both or neither):

| Variable | Value |
| :--- | :--- |
| `CLEARCORE_DEV_PDFNET3_ASSET` | Absolute path of another pDFNet3 tract archive for the daemon. |
| `CLEARCORE_DEV_PDFNET3_SHA256` | Expected SHA-256 of the **entire file**: 64 lowercase hex characters (no surrounding spaces, no uppercase). |
| `CLEARCORE_DEV_PDFNET3_STATEFUL_ASSET` / `_SHA256` | Same, for the stateful archive of `libclearcore_filter`. |

With the override, `isolation_model` is `"pdfnet3-dev"` and `dev_base_model` is `"pdfnet3-dev"`. One variable alone, a relative path, a malformed hash or an archive that fails verification is reported (`dev_base_model_error: DEV_MODEL_*`, `isolation_model_error: MODEL_*`) and **no** model is loaded: the service never switches models silently.

#### 3.1.8 Privacy
- Raw PCM exists only in memory and is zeroed after denoising; **the service never writes raw audio to disk**. The stored WAV is the **denoised** one.
- Core dumps of the service are disabled in the supported launches (they would copy the in-memory PCM to disk): the systemd user unit sets `LimitCORE=0`, and the Electron app, `start-realtime-noise.sh` and `dev.sh` start the daemon with `RLIMIT_CORE=0` (`prlimit --core=0`, or `ulimit -c 0` where `prlimit` is missing). A daemon started by hand, or a system-wide crash handler that overrides the limit, is outside this guarantee.
- WAVs (`samples/<sample-id>.wav`), the sample manifest and profiles are created with mode `0600` in directories `0700`; symlinks are refused.
- Voice samples, WAVs and profiles are excluded from diagnostics and logs, and are deleted with their sample or when the profile is cleared.

---

### `SetMode`
Changes active suppression mode: `"Active"`, `"Bypass"`, or `"Mute"`.

- **Request:**
  ```json
  {"version":"realtime-noise.v1","request_id":"c2","command":{"SetMode":"Bypass"},"payload":{}}
  ```
- **Response Payload:**
  ```json
  {
    "mode": "Bypass",
    "success": true
  }
  ```

### `SetNoiseModel` (beta.4)

Selects the neural model: `isolation-v7` (default; pDFNet3 Pro v7 voice isolation, as in beta.3) or
`dfn3` (the original DeepFilterNet3, noise reduction only). Aliases accepted: `isolation`, `v7`,
`pdfnet3-pro-v7`, `deepfilternet3`, `deepfilternet` (case-insensitive). The choice is persisted in
`settings.json` (`noise_model`) and the shared-state generation is bumped so the virtual-mic filter
switches at the next hop (cross-faded, no restart).

```json
{"version":"realtime-noise.v1","request_id":"r1","command":{"SetNoiseModel":{"model":"dfn3"}}}
```

Response (`Ok`): `success`, `noise_model`, `isolation_model_variant` (`deepfilternet3` in `dfn3`),
`active_backend`, `is_voice_profile_active`, `persisted`. An unknown name answers `InvalidCommand`
(`set-noise-model-resp`) and changes nothing.

In `dfn3` the voice profile is optional: `SetVoiceProfile` / `BuildVoiceProfile` still store it
(status `voice_profile_state: "stored"`) but never apply it as isolation; the filter uses it only for
the EQ. `SetVoiceIsolation` is remembered for the v7 and has no effect while `dfn3` is selected.
`GetStatus` adds `noise_model`, `noise_models_available`, `voice_isolation_available` and
`voice_profile_eq_only`.

### `RestartGeneration`
Manually resets supervisor error states, clears `TerminalSafeState`, and re-initializes engine worker pipelines.

- **Request:**
  ```json
  {"version":"realtime-noise.v1","request_id":"c3","command":"RestartGeneration","payload":{}}
  ```
- **Response Payload:**
  ```json
  {
    "restarted": true,
    "state": "Running"
  }
  ```

### `GetDiagnostics`
Fetches crash logs and supervisor diagnostic traces.

- **Request:**
  ```json
  {"version":"realtime-noise.v1","request_id":"c4","command":"GetDiagnostics","payload":{}}
  ```
- **Response Payload:**
  ```json
  {
    "diagnostics": [
      "Crash #1: inference timeout"
    ],
    "total_crashes": 1
  }
  ```

### `Shutdown`
Requests graceful daemon shutdown.

- **Request:**
  ```json
  {"version":"realtime-noise.v1","request_id":"c5","command":"Shutdown","payload":{}}
  ```
- **Response Payload:**
  ```json
  {
    "shutdown": true
  }
  ```

---

## 4. Status Codes (`IpcStatus`)

- `Ok`: Request was processed successfully.
- `VersionMismatch`: Client sent an incompatible `version` string (code `VERSION_MISMATCH`, fixed message, no echo of the sent value). Connection fail-closed.
- `Unauthorized`: Client does not have permissions to execute the command.
- `InvalidCommand`: Malformed JSON or unparseable command structure (`JSON_PARSE_ERROR`, message `"malformed request"`), or a request line over 32 MiB (`ENROLL_PAYLOAD_TOO_LARGE`).
- `InternalError`: Internal error during command processing.

---

## 5. Security & Isolation Boundary

- The IPC endpoint is restricted to the current user's session.
- On Unix, file permissions on the domain socket are set to `0600` (owner read/write only).
- On Windows, the named pipe ACL restricts access to the current logon token (`RunLevel Limited`).
