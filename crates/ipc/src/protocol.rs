#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const PROTOCOL_VERSION: &str = "realtime-noise.v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum DenoiseMode {
    Active,
    Bypass,
    Mute,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum StudioPreset {
    #[default]
    #[serde(alias = "off")]
    Off,
    #[serde(alias = "natural")]
    Natural,
    #[serde(alias = "podcast", alias = "Warm", alias = "warm")]
    Podcast,
    #[serde(alias = "broadcast", alias = "Radio", alias = "radio")]
    Broadcast,
}

impl StudioPreset {
    pub const WARM: Self = Self::Podcast;
    pub const RADIO: Self = Self::Broadcast;

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Natural => "Natural",
            Self::Podcast => "Podcast",
            Self::Broadcast => "Broadcast",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum IpcStatus {
    Ok,
    VersionMismatch,
    Unauthorized,
    InvalidCommand,
    InternalError,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum BackendPayload {
    Named { backend: String },
    Direct(String),
}

impl BackendPayload {
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Named { backend } => backend.as_str(),
            Self::Direct(s) => s.as_str(),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum IpcCommand {
    GetStatus,
    SetMode(DenoiseMode),
    RestartGeneration,
    GetDiagnostics,
    Shutdown,
    /// Activates a voice profile. `profile_json` carries the serialized `VoiceProfile`
    /// (biometric data: it must never be logged or echoed back in responses).
    SetVoiceProfile {
        profile_json: String,
    },
    ClearVoiceProfile,
    SetBackend(BackendPayload),
    GetBackend,
    #[serde(alias = "set_preset", alias = "SetDspPreset", alias = "set_dsp_preset")]
    SetPreset(StudioPreset),
    #[serde(alias = "get_preset", alias = "GetDspPreset", alias = "get_dsp_preset")]
    GetPreset,
    ListVoiceSamples,
    AddVoiceSample {
        name: String,
        pcm_f32_le_b64: String,
        sample_rate: u32,
        device_label: String,
        device_id_hash: String,
    },
    BuildVoiceProfile {
        name: String,
    },
    GetEnrollmentJob {
        job_id: String,
    },
    DeleteVoiceSample {
        id: String,
    },
    GetVoiceProfileEmbedding,
    ListIntakeSuggestions,
    AddIntakeSuggestion {
        take_json: String,
    },
    ApproveIntakeSuggestion {
        id: String,
        name: Option<String>,
    },
    DiscardIntakeSuggestion {
        id: String,
    },
    /// Sets the noise suppression intensity (0–100). Mapped to `post_filter_beta` internally.
    SetFilterIntensity {
        intensity: u8,
    },
    /// Activates or deactivates the stored voice profile without deleting it.
    SetVoiceIsolation {
        enabled: bool,
    },
    /// Sets the voice isolation intensity (0–100).
    #[serde(alias = "set_voice_isolation_intensity")]
    SetVoiceIsolationIntensity {
        intensity: u8,
    },
    /// Sets the voice auto-leveler intensity (0–100). 0 is disabled/bypass, 50 is balanced (-16 LUFS), 100 is firm/max (-12 LUFS).
    #[serde(
        alias = "set_voice_leveler",
        alias = "SetAgcIntensity",
        alias = "set_agc_intensity"
    )]
    SetVoiceLeveler {
        intensity: u8,
    },
    /// Selects the neural model of the virtual microphone: `"isolation-v7"` (voice isolation,
    /// pDFNet3 Pro v7) or `"dfn3"` (the original `DeepFilterNet3`, noise reduction only).
    /// Persisted in `settings.json`; the virtual-mic filter switches on the next hop boundary.
    #[serde(alias = "set_noise_model")]
    SetNoiseModel {
        model: String,
    },
}

impl IpcCommand {
    #[must_use]
    pub fn set_backend(backend: impl Into<String>) -> Self {
        Self::SetBackend(BackendPayload::Direct(backend.into()))
    }

    #[must_use]
    pub const fn set_dsp_preset(preset: StudioPreset) -> Self {
        Self::SetPreset(preset)
    }

    #[must_use]
    pub const fn get_dsp_preset() -> Self {
        Self::GetPreset
    }

    #[must_use]
    pub const fn set_preset(preset: StudioPreset) -> Self {
        Self::SetPreset(preset)
    }

    #[must_use]
    pub const fn get_preset() -> Self {
        Self::GetPreset
    }

    #[must_use]
    pub const fn set_voice_isolation_intensity(intensity: u8) -> Self {
        Self::SetVoiceIsolationIntensity { intensity }
    }

    #[must_use]
    pub const fn set_voice_leveler(intensity: u8) -> Self {
        Self::SetVoiceLeveler { intensity }
    }
}

/// Manual `Debug`: `SetVoiceProfile`, `AddVoiceSample` and `AddIntakeSuggestion` carry biometric data,
/// so their payloads are redacted and can never reach a log through `{:?}` (also reached via `IpcRequest`'s derived `Debug`).
impl std::fmt::Debug for IpcCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::GetStatus => f.write_str("GetStatus"),
            Self::SetMode(mode) => f.debug_tuple("SetMode").field(mode).finish(),
            Self::RestartGeneration => f.write_str("RestartGeneration"),
            Self::GetDiagnostics => f.write_str("GetDiagnostics"),
            Self::Shutdown => f.write_str("Shutdown"),
            Self::SetVoiceProfile { .. } => f
                .debug_struct("SetVoiceProfile")
                .field("profile_json", &format_args!("<redacted>"))
                .finish(),
            Self::ClearVoiceProfile => f.write_str("ClearVoiceProfile"),
            Self::SetBackend(payload) => f
                .debug_tuple("SetBackend")
                .field(&payload.as_str())
                .finish(),
            Self::GetBackend => f.write_str("GetBackend"),
            Self::SetPreset(preset) => f.debug_tuple("SetPreset").field(preset).finish(),
            Self::GetPreset => f.write_str("GetPreset"),
            Self::ListVoiceSamples => f.write_str("ListVoiceSamples"),
            Self::AddVoiceSample { .. } => f
                .debug_struct("AddVoiceSample")
                .field("payload", &format_args!("<redacted>"))
                .finish(),
            Self::BuildVoiceProfile { .. } => f
                .debug_struct("BuildVoiceProfile")
                .field("name", &format_args!("<redacted>"))
                .finish(),
            Self::GetEnrollmentJob { job_id } => f
                .debug_struct("GetEnrollmentJob")
                .field("job_id", job_id)
                .finish(),
            Self::DeleteVoiceSample { id } => {
                f.debug_struct("DeleteVoiceSample").field("id", id).finish()
            }
            Self::GetVoiceProfileEmbedding => f.write_str("GetVoiceProfileEmbedding"),
            Self::ListIntakeSuggestions => f.write_str("ListIntakeSuggestions"),
            Self::AddIntakeSuggestion { .. } => f
                .debug_struct("AddIntakeSuggestion")
                .field("take_json", &format_args!("<redacted>"))
                .finish(),
            Self::ApproveIntakeSuggestion { id, name } => f
                .debug_struct("ApproveIntakeSuggestion")
                .field("id", id)
                .field("name", name)
                .finish(),
            Self::DiscardIntakeSuggestion { id } => f
                .debug_struct("DiscardIntakeSuggestion")
                .field("id", id)
                .finish(),
            Self::SetFilterIntensity { intensity } => f
                .debug_struct("SetFilterIntensity")
                .field("intensity", intensity)
                .finish(),
            Self::SetVoiceIsolation { enabled } => f
                .debug_struct("SetVoiceIsolation")
                .field("enabled", enabled)
                .finish(),
            Self::SetVoiceIsolationIntensity { intensity } => f
                .debug_struct("SetVoiceIsolationIntensity")
                .field("intensity", intensity)
                .finish(),
            Self::SetVoiceLeveler { intensity } => f
                .debug_struct("SetVoiceLeveler")
                .field("intensity", intensity)
                .finish(),
            Self::SetNoiseModel { model } => f
                .debug_struct("SetNoiseModel")
                .field("model", model)
                .finish(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcErrorDetail {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcRequest {
    pub version: String,
    pub request_id: String,
    pub command: IpcCommand,
    pub payload: Value,
}

impl IpcRequest {
    #[must_use]
    pub fn new(command: IpcCommand, payload: Value) -> Self {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        Self {
            version: PROTOCOL_VERSION.to_string(),
            request_id: format!("req-{ts}"),
            command,
            payload,
        }
    }

    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    pub fn from_json(s: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(s)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcResponse {
    pub version: String,
    pub request_id: String,
    pub status: IpcStatus,
    pub payload: Value,
    pub error: Option<IpcErrorDetail>,
}

impl IpcResponse {
    #[must_use]
    pub fn success(request_id: impl Into<String>, payload: Value) -> Self {
        Self {
            version: PROTOCOL_VERSION.to_string(),
            request_id: request_id.into(),
            status: IpcStatus::Ok,
            payload,
            error: None,
        }
    }

    #[must_use]
    pub fn error(
        request_id: impl Into<String>,
        status: IpcStatus,
        code: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            version: PROTOCOL_VERSION.to_string(),
            request_id: request_id.into(),
            status,
            payload: Value::Null,
            error: Some(IpcErrorDetail {
                code: code.into(),
                message: message.into(),
            }),
        }
    }

    #[must_use]
    pub fn version_mismatch(request_id: impl Into<String>, message: impl Into<String>) -> Self {
        Self::error(
            truncate_request_id(&request_id.into()),
            IpcStatus::VersionMismatch,
            "VERSION_MISMATCH",
            message,
        )
    }

    #[must_use]
    pub fn invalid_command(request_id: impl Into<String>, message: impl Into<String>) -> Self {
        Self::error(
            request_id,
            IpcStatus::InvalidCommand,
            "INVALID_COMMAND",
            message,
        )
    }

    #[must_use]
    pub fn internal_error(request_id: impl Into<String>, message: impl Into<String>) -> Self {
        Self::error(
            request_id,
            IpcStatus::InternalError,
            "INTERNAL_ERROR",
            message,
        )
    }

    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    pub fn from_json(s: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(s)
    }
}

/// Maximum number of characters of a client-supplied `request_id` that is echoed
/// back in responses (the id is attacker-controlled and may be huge).
pub const MAX_ECHOED_REQUEST_ID_CHARS: usize = 64;

/// Truncates a client-supplied request id to [`MAX_ECHOED_REQUEST_ID_CHARS`] characters.
#[must_use]
pub fn truncate_request_id(id: &str) -> String {
    id.chars().take(MAX_ECHOED_REQUEST_ID_CHARS).collect()
}

/// Dispatches an IPC request to a handler, enforcing strict protocol version checks.
pub fn handle_request<F>(req: &IpcRequest, mut handler: F) -> IpcResponse
where
    F: FnMut(&IpcCommand, &Value) -> IpcResponse,
{
    if req.version != PROTOCOL_VERSION {
        return IpcResponse::version_mismatch(&req.request_id, "unsupported protocol version");
    }
    handler(&req.command, &req.payload)
}
