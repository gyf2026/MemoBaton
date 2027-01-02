//! Memo Core library for MemoBaton.

pub mod access;
pub mod asr;
pub mod audio;
pub mod audio_stitch;
pub mod center_agents;
pub mod center_organize;
pub mod center_sync;
pub mod centers;
pub use store::handoff;
pub use store::handoff::projects;
pub mod guided;
pub mod host;
pub mod llm;
pub mod network;
pub mod onnx_embed;
pub mod ops;
pub mod organizer;
pub mod pairing;
pub mod plugin_contract;
pub mod plugins;
pub mod profile;
pub mod project_organizer;
pub mod recovery;
pub mod resources;
pub mod rule_package;
pub mod rules;
pub mod semantic;
pub mod sherpa;
pub mod store;
mod speaker;
pub mod transcript_polish;
pub mod transcription_worker;
pub mod updates;
pub mod voice_context;
pub mod voice_review;
pub mod voiceprint_ffi;

pub const CORE_VERSION: &str = "1.1.0";
/// Release version injected at build time (`MEMOBATON_RELEASE_VERSION`), falling back to the Cargo package version.
pub const RELEASE_VERSION: &str = match option_env!("MEMOBATON_RELEASE_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};
pub const DB_FILENAME: &str = "memobaton.sqlite3";
pub const LEGACY_DB_FILENAME: &str = "memophin.sqlite3";

/// Read an environment variable preferring the new `MEMOBATON_*` name and falling
/// back to the legacy `MEMOPHIN_*` name when unset or empty.
pub fn env_var_compat(primary: &str, legacy: &str) -> Option<String> {
    if let Ok(val) = std::env::var(primary) {
        if !val.trim().is_empty() {
            return Some(val);
        }
    }
    if let Ok(val) = std::env::var(legacy) {
        if !val.trim().is_empty() {
            return Some(val);
        }
    }
    None
}

/// OS-string variant of [`env_var_compat`] for paths.
pub fn env_var_os_compat(primary: &str, legacy: &str) -> Option<std::ffi::OsString> {
    if let Some(val) = std::env::var_os(primary) {
        if !val.is_empty() {
            return Some(val);
        }
    }
    if let Some(val) = std::env::var_os(legacy) {
        if !val.is_empty() {
            return Some(val);
        }
    }
    None
}
