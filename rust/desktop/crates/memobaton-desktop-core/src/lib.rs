//! Shared cross-platform desktop core for MemoBaton (macOS & Windows).
//!
//! Owns:
//! - Audio normalization (16kHz / 16-bit LE / mono PCM), WAV encoding, chunking, monotonic clip clock.
//! - Persistent offline recording queue strictly bound to `(target_url, instance_id, credential_fingerprint, session_id, recorded_at)`.
//! - Local server process lifecycle (`memobaton-server`) with optional `--web-dir` detection.
//! - Local pairing (`pair-local --json`) and remote one-time `#pair=` link preview/claim.
//! - Cross-platform adapter traits (`SecretStore`, `AutostartAdapter`, `TrayAdapter`, `DeviceMonitor`, `PermissionsAdapter`).
//! - `DesktopController` coordinating independent local server and microphone capture modes.

pub mod audio;
pub mod capture;
pub mod config;
pub mod controller;
pub mod pairing;
pub mod platform;
pub mod queue;
pub mod server;
pub mod updater;
pub mod voice;

pub use audio::{
    decode_wav_pcm16_mono_16k, downmix_to_mono_f32, duration_secs, encode_wav, f32_to_pcm16_le,
    generate_recording_id, is_valid_recording_id, normalize_i16_to_pcm16_mono_16k,
    normalize_to_pcm16_mono_16k, resample_linear_f32, AudioCaptureSource, AudioError,
    CapturedFrame, ClipClock, DeterministicTestSource, PcmChunk, PcmChunker, BYTES_PER_SECOND,
    CHANNELS, MAX_CLIP_BYTES, MAX_CLIP_DURATION_SECS, SAMPLE_RATE, SAMPLE_WIDTH,
};
pub use capture::{
    f64_samples_to_f32, i16_samples_to_f32, i32_samples_to_f32, u16_samples_to_f32,
    CaptureStats, CpalCaptureSource, FrameQueue, DEFAULT_MAX_QUEUED_FRAMES,
};
pub use config::{
    credential_fingerprint, is_loopback_url, is_private_lan_host, normalize_server_origin,
    validate_device_name, validate_server_url, DesktopConfig, DesktopMode, RecordingPolicy,
    TargetBinding, TargetMode, TargetStatus,
};
pub use controller::{
    ControllerError, ControllerSnapshot, DesktopController, RecordingState, RuntimeModeSummary,
};
pub use pairing::{
    claim_pairing_link, claim_pairing_link_expected, fetch_hub_name, pair_local_cli,
    parse_pairing_link, preview_pairing_link, probe_remote_hub, HubProbeResult, LocalPairResult,
    PairingError, PairingLinkParts, PairingPreview, PairingResult, RedactedSecret,
};
pub use platform::{
    AutostartAdapter, DeviceEvent, DeviceMonitor, FileSecretStore, InMemoryAutostart,
    InMemoryDeviceMonitor, InMemoryPermissions, InMemorySecretStore, InMemoryTray, MicPermission,
    PermissionsAdapter, PlatformError, SecretStore, TrayAction, TrayAdapter, TrayMenuState,
};
pub use queue::{
    QueueConfig, QueueError, QueueItem, QueuePauseReason, QueueStatus, RecordingQueue,
    UploadOutcome, DEFAULT_MAX_QUEUE_BYTES, MAX_QUEUE_CLIPS,
};
pub use server::{
    locate_server_binary, locate_web_dist, LocalServerConfig, LocalServerManager,
    LocalServerStatus, ServerError,
};
