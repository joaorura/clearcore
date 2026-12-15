#![forbid(unsafe_code)]
#![allow(clippy::missing_errors_doc, clippy::missing_const_for_fn)]

//! Configuração persistida do serviço (`settings.json`).
//!
//! Leitura tolerante (qualquer problema vira os padrões) e escrita atômica
//! (arquivo temporário + `rename`), com permissão 0600 em unix.

use crate::{log_error, log_info, log_warn};
use realtime_noise_ipc::StudioPreset;
pub use realtime_noise_supervisor::{convert_dsp_preset_to_ipc, convert_ipc_preset_to_dsp};
use serde::{Deserialize, Serialize};
use std::ffi::{OsStr, OsString};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use studio_dsp::Preset;

/// Current settings file version.
///
/// v2: the voice profile (pDFNet3 Pro v3 speaker conditioning) is OFF by default. A v1 file's
/// `voice_isolation_enabled` was written from the old `true` default, not by the user, so it is
/// ignored and the profile stays off until the user turns it on.
pub const SETTINGS_VERSION: u32 = 2;
/// First version whose `voice_isolation_enabled` is an explicit user choice.
const VOICE_ISOLATION_OPT_IN_VERSION: u32 = 2;
pub const SETTINGS_FILE_NAME: &str = "settings.json";

const SETTINGS_DIR_NAME: &str = "clearcore";
const FALLBACK_FILE_NAME: &str = "clearcore-settings.json";
const TEMP_SUFFIX: &str = ".tmp";

/// Which neural model processes the virtual microphone (persisted as `noise_model`).
///
/// - [`NoiseModel::IsolationV7`] (`"isolation-v7"`, the default and what beta.3 shipped): the
///   pDFNet3 Pro v7 voice isolation (A2-300k + gate C + H8 voice protection) while a v7 voice
///   profile is applied, the pDFNet3 Pro v3 full in neutral conditioning otherwise.
/// - [`NoiseModel::Dfn3`] (`"dfn3"`): the original `DeepFilterNet3`, noise reduction only. Voice
///   isolation is off; a stored voice profile is optional and only sets the spectral EQ.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum NoiseModel {
    #[default]
    #[serde(rename = "isolation-v7")]
    IsolationV7,
    #[serde(rename = "dfn3")]
    Dfn3,
}

impl NoiseModel {
    /// Wire and settings name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::IsolationV7 => "isolation-v7",
            Self::Dfn3 => "dfn3",
        }
    }

    /// Parses a wire name (case-insensitive; `v7`/`isolation` and `deepfilternet3` are accepted).
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().replace('_', "-").as_str() {
            "isolation-v7" | "isolation" | "v7" | "pdfnet3-pro-v7" => Some(Self::IsolationV7),
            "dfn3" | "deepfilternet3" | "deepfilternet" => Some(Self::Dfn3),
            _ => None,
        }
    }

    /// Whether this model can isolate the user's voice (uses the speaker conditioning).
    #[must_use]
    pub const fn isolates_voice(self) -> bool {
        matches!(self, Self::IsolationV7)
    }
}

/// Configuração persistida. Contém o preset de acabamento de estúdio e o backend selecionado.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub version: u32,
    pub preset: Preset,
    pub backend: Option<String>,
    /// Suppression intensity 0–100 (maps to `post_filter_beta` 0.0–0.10).
    pub filter_intensity: u8,
    /// Whether the user turned the voice profile (speaker conditioning) on. Off by default: a
    /// stored profile is never applied without this explicit opt-in.
    pub voice_isolation_enabled: bool,
    /// Voice isolation intensity 0–100 (percentage scale for `FiLM` vectors).
    pub voice_isolation_intensity: u8,
    /// Voice auto-leveler intensity 0–100 (0 = bypass, 50 = balanced, 100 = firm).
    pub voice_leveler: u8,
    /// The neural model of the virtual microphone (default: voice isolation v7).
    pub noise_model: NoiseModel,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: SETTINGS_VERSION,
            preset: Preset::Off,
            backend: None,
            filter_intensity: 50,
            voice_isolation_enabled: false,
            voice_isolation_intensity: 100,
            voice_leveler: 0,
            noise_model: NoiseModel::IsolationV7,
        }
    }
}

/// Forma em disco. Usa o tipo de fio `StudioPreset` como única fonte dos nomes.
#[derive(Serialize, Deserialize)]
struct SettingsFile {
    version: u32,
    #[serde(default)]
    preset: StudioPreset,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backend: Option<String>,
    #[serde(default = "default_filter_intensity")]
    filter_intensity: u8,
    #[serde(default = "default_voice_isolation")]
    voice_isolation_enabled: bool,
    #[serde(default = "default_voice_isolation_intensity")]
    voice_isolation_intensity: u8,
    #[serde(default = "default_voice_leveler")]
    voice_leveler: u8,
    /// Kept as raw JSON so an unknown name (a newer build) or a value of the wrong type falls
    /// back to the default model instead of discarding the whole file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    noise_model: Option<serde_json::Value>,
}

fn default_filter_intensity() -> u8 {
    50
}

fn default_voice_isolation() -> bool {
    false
}

fn default_voice_isolation_intensity() -> u8 {
    100
}

fn default_voice_leveler() -> u8 {
    0
}

impl Settings {
    /// Interpreta o texto de um `settings.json`; qualquer problema vira os padrões.
    #[must_use]
    pub fn parse_or_default(text: &str) -> Self {
        match serde_json::from_str::<SettingsFile>(text) {
            Ok(file) if (1..=SETTINGS_VERSION).contains(&file.version) => Self {
                version: SETTINGS_VERSION,
                preset: convert_ipc_preset_to_dsp(file.preset),
                backend: file.backend,
                filter_intensity: file.filter_intensity.min(100),
                voice_isolation_enabled: file.version >= VOICE_ISOLATION_OPT_IN_VERSION
                    && file.voice_isolation_enabled,
                voice_isolation_intensity: file.voice_isolation_intensity.min(100),
                voice_leveler: file.voice_leveler.min(100),
                noise_model: file
                    .noise_model
                    .as_ref()
                    .and_then(serde_json::Value::as_str)
                    .and_then(NoiseModel::parse)
                    .unwrap_or_default(),
            },
            _ => Self::default(),
        }
    }

    /// Lê o arquivo; ausente, ilegível ou inválido resulta nos padrões.
    #[must_use]
    pub fn load(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(text) => {
                let parsed = Self::parse_or_default(&text);
                log_info!(
                    "SETTINGS",
                    "Loaded settings from {}: preset={:?}, backend={:?}, noise_model={}",
                    path.display(),
                    parsed.preset,
                    parsed.backend,
                    parsed.noise_model.as_str()
                );
                parsed
            }
            Err(err) => {
                if err.kind() == io::ErrorKind::NotFound {
                    log_info!(
                        "SETTINGS",
                        "Settings file not found at {}; using defaults",
                        path.display()
                    );
                } else {
                    log_warn!(
                        "SETTINGS",
                        "Could not read settings file {}: {err}; using defaults",
                        path.display()
                    );
                    eprintln!(
                        "Could not read settings file {}: {err}; using defaults",
                        path.display()
                    );
                }
                Self::default()
            }
        }
    }

    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(&SettingsFile {
            version: SETTINGS_VERSION,
            preset: convert_dsp_preset_to_ipc(self.preset),
            backend: self.backend.clone(),
            filter_intensity: self.filter_intensity,
            voice_isolation_enabled: self.voice_isolation_enabled,
            voice_isolation_intensity: self.voice_isolation_intensity,
            voice_leveler: self.voice_leveler,
            noise_model: Some(serde_json::Value::String(
                self.noise_model.as_str().to_owned(),
            )),
        })
    }

    /// Escrita atômica: temporário no mesmo diretório + `rename`.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let json = self
            .to_json()
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;

        match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => fs::create_dir_all(parent)?,
            _ => {}
        }

        let temp_path = temp_path_for(path);
        let _ = fs::remove_file(&temp_path);
        let result = write_private_file(&temp_path, json.as_bytes())
            .and_then(|()| fs::rename(&temp_path, path));
        if result.is_err() {
            let _ = fs::remove_file(&temp_path);
        }
        result
    }
}

/// Persiste sem propagar erro: devolve `true` se gravou. `None` desliga a persistência.
#[must_use]
pub fn persist_settings(settings: &Settings, path: Option<&Path>) -> bool {
    let Some(path) = path else {
        return false;
    };
    match settings.save(path) {
        Ok(()) => {
            log_info!(
                "SETTINGS",
                "Saved settings to {}: preset={:?}, backend={:?}",
                path.display(),
                settings.preset,
                settings.backend
            );
            true
        }
        Err(err) => {
            log_error!(
                "SETTINGS",
                "Could not persist settings to {}: {err}",
                path.display()
            );
            eprintln!("Could not persist settings to {}: {err}", path.display());
            false
        }
    }
}

fn temp_path_for(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map_or_else(|| OsString::from(SETTINGS_FILE_NAME), OsStr::to_os_string);
    name.push(TEMP_SUFFIX);
    path.with_file_name(name)
}

fn write_private_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Caminho do `settings.json` a partir da base de configuração do usuário.
#[must_use]
pub fn settings_path_from(config_base: Option<PathBuf>, temp_dir: &Path) -> PathBuf {
    config_base.map_or_else(
        || temp_dir.join(FALLBACK_FILE_NAME),
        |base| base.join(SETTINGS_DIR_NAME).join(SETTINGS_FILE_NAME),
    )
}

#[cfg(windows)]
fn config_base() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(PathBuf::from)
}

#[cfg(target_os = "macos")]
fn config_base() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|home| {
        PathBuf::from(home)
            .join("Library")
            .join("Application Support")
    })
}

#[cfg(all(unix, not(target_os = "macos")))]
fn config_base() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
}

/// Returns the default settings path.
///
/// Looks in `$XDG_CONFIG_HOME/clearcore/settings.json` (or `~/.config/...`), `~/Library/Application Support/...`
/// on macOS, `%APPDATA%\clearcore\settings.json` on Windows; without a base, a file in the temp directory.
#[must_use]
pub fn default_settings_path() -> PathBuf {
    settings_path_from(config_base(), &std::env::temp_dir())
}

/// Maps noise suppression intensity percentage (0–100%) to `DeepFilterNet3` `post_filter_beta`.
///
/// Mappings:
/// - 0%   = 0.00 (Minimal / Natural)
/// - 50%  = 0.02 (Standard balanced default)
/// - 75%  = 0.05 (Aggressive)
/// - 100% = 0.10 (Maximum)
#[must_use]
pub fn intensity_to_post_filter_beta(intensity: u8) -> f32 {
    let intensity = intensity.min(100);
    match intensity {
        0 => 0.0,
        1..=50 => (f32::from(intensity) / 50.0) * 0.02,
        51..=75 => (f32::from(intensity - 50) / 25.0).mul_add(0.03, 0.02),
        76..=100 => (f32::from(intensity - 75) / 25.0).mul_add(0.05, 0.05),
        _ => 0.02,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_intensity_to_post_filter_beta() {
        assert!(intensity_to_post_filter_beta(0).abs() < f32::EPSILON);
        assert!((intensity_to_post_filter_beta(50) - 0.02).abs() < f32::EPSILON);
        assert!((intensity_to_post_filter_beta(75) - 0.05).abs() < f32::EPSILON);
        assert!((intensity_to_post_filter_beta(100) - 0.10).abs() < f32::EPSILON);
        assert!((intensity_to_post_filter_beta(150) - 0.10).abs() < f32::EPSILON);
    }

    #[test]
    fn the_noise_model_defaults_to_isolation_and_round_trips() -> Result<(), serde_json::Error> {
        assert_eq!(Settings::default().noise_model, NoiseModel::IsolationV7);
        // A file written by beta.3 (no `noise_model`) keeps the isolation model.
        let beta3 = r#"{"version":2,"preset":"Off","voice_isolation_enabled":true}"#;
        let parsed = Settings::parse_or_default(beta3);
        assert_eq!(parsed.noise_model, NoiseModel::IsolationV7);
        assert!(parsed.voice_isolation_enabled);

        let dfn3 = Settings {
            noise_model: NoiseModel::Dfn3,
            ..Settings::default()
        };
        let json = dfn3.to_json()?;
        assert!(json.contains(r#""noise_model": "dfn3""#), "{json}");
        assert_eq!(Settings::parse_or_default(&json), dfn3);
        Ok(())
    }

    #[test]
    fn an_unknown_noise_model_keeps_the_rest_of_the_file() {
        let text =
            r#"{"version":2,"preset":"Podcast","noise_model":"future-model","voice_leveler":40}"#;
        let parsed = Settings::parse_or_default(text);
        assert_eq!(parsed.noise_model, NoiseModel::IsolationV7);
        assert_eq!(parsed.preset, Preset::Podcast);
        assert_eq!(parsed.voice_leveler, 40);
    }

    #[test]
    fn a_noise_model_of_the_wrong_type_keeps_the_rest_of_the_file() {
        for value in ["7", "true", "null", r#"["dfn3"]"#, r#"{"model":"dfn3"}"#] {
            let text = format!(
                r#"{{"version":2,"preset":"Podcast","noise_model":{value},"voice_leveler":40}}"#
            );
            let parsed = Settings::parse_or_default(&text);
            assert_eq!(parsed.noise_model, NoiseModel::IsolationV7, "{value}");
            assert_eq!(parsed.preset, Preset::Podcast, "{value}");
            assert_eq!(parsed.voice_leveler, 40, "{value}");
        }
    }

    #[test]
    fn noise_model_names_parse() {
        for (text, model) in [
            ("dfn3", NoiseModel::Dfn3),
            ("DeepFilterNet3", NoiseModel::Dfn3),
            ("isolation-v7", NoiseModel::IsolationV7),
            ("isolation_v7", NoiseModel::IsolationV7),
            ("v7", NoiseModel::IsolationV7),
        ] {
            assert_eq!(NoiseModel::parse(text), Some(model), "{text}");
            assert_eq!(NoiseModel::parse(model.as_str()), Some(model));
        }
        assert_eq!(NoiseModel::parse("tract"), None);
        assert!(NoiseModel::IsolationV7.isolates_voice());
        assert!(!NoiseModel::Dfn3.isolates_voice());
    }
}
