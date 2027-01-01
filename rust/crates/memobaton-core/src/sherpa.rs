//! Dynamic Sherpa-ONNX C-API loader and ASR provider.
//!
//! Zero hard link dependency: `libsherpa-onnx-c-api.{dylib,so,dll}` is resolved
//! and loaded at runtime via `libloading`.
//!
//! C-API layouts verified against official headers:
//! - `v1.12.7` (desktop) and `v1.12.40` (Android)
//! - `v2.0.x` (e.g. macOS `sherpa-onnx 2.0.3`)
//!
//! Selected automatically at runtime using `SherpaOnnxGetVersionStr()`.

use crate::asr::{AsrCancelToken, AsrError, AsrErrorCode, AsrProvider, AsrRequest, AsrUtterance};
use crate::audio::{pcm16_le_to_f32, SAMPLE_RATE};
use libloading::{Library, Symbol};
use std::env;
use std::ffi::{c_char, c_void, CStr, CString};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SHERPA_LIB_NAME: &str = if cfg!(target_os = "macos") {
    "libsherpa-onnx-c-api.dylib"
} else if cfg!(target_os = "windows") {
    "sherpa-onnx-c-api.dll"
} else {
    "libsherpa-onnx-c-api.so"
};

const ORT_LIB_NAME: &str = if cfg!(target_os = "macos") {
    "libonnxruntime.dylib"
} else if cfg!(target_os = "windows") {
    "onnxruntime.dll"
} else {
    "libonnxruntime.so"
};

// ---------------------------------------------------------------------------
// ABI-verified C structs shared across v1.12.x and v2.0.x
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxFeatureConfig {
    sample_rate: i32,
    feature_dim: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflineTransducerModelConfig {
    encoder: *const c_char,
    decoder: *const c_char,
    joiner: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflineParaformerModelConfig {
    model: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflineNemoEncDecCtcModelConfig {
    model: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflineTdnnModelConfig {
    model: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflineLMConfig {
    model: *const c_char,
    scale: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflineSenseVoiceModelConfig {
    model: *const c_char,
    language: *const c_char,
    use_itn: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflineFireRedAsrModelConfig {
    encoder: *const c_char,
    decoder: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflineDolphinModelConfig {
    model: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflineZipformerCtcModelConfig {
    model: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflineCanaryModelConfig {
    encoder: *const c_char,
    decoder: *const c_char,
    src_lang: *const c_char,
    tgt_lang: *const c_char,
    use_pnc: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxHomophoneReplacerConfig {
    dict_dir: *const c_char,
    lexicon: *const c_char,
    rule_fsts: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOnlineTransducerModelConfig {
    encoder: *const c_char,
    decoder: *const c_char,
    joiner: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOnlineParaformerModelConfig {
    encoder: *const c_char,
    decoder: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOnlineZipformer2CtcModelConfig {
    model: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOnlineNemoCtcModelConfig {
    model: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOnlineToneCtcModelConfig {
    model: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOnlineCtcFstDecoderConfig {
    graph: *const c_char,
    max_active: i32,
}

// ---------------------------------------------------------------------------
// Profile: v1.12.x (Android sherpa-onnx v1.12.7)
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy)]
struct OfflineWhisperV112 {
    encoder: *const c_char,
    decoder: *const c_char,
    language: *const c_char,
    task: *const c_char,
    tail_paddings: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct OfflineMoonshineV112 {
    preprocessor: *const c_char,
    encoder: *const c_char,
    uncached_decoder: *const c_char,
    cached_decoder: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct OfflineModelConfigV112 {
    transducer: SherpaOnnxOfflineTransducerModelConfig,
    paraformer: SherpaOnnxOfflineParaformerModelConfig,
    nemo_ctc: SherpaOnnxOfflineNemoEncDecCtcModelConfig,
    whisper: OfflineWhisperV112,
    tdnn: SherpaOnnxOfflineTdnnModelConfig,
    tokens: *const c_char,
    num_threads: i32,
    debug: i32,
    provider: *const c_char,
    model_type: *const c_char,
    modeling_unit: *const c_char,
    bpe_vocab: *const c_char,
    telespeech_ctc: *const c_char,
    sense_voice: SherpaOnnxOfflineSenseVoiceModelConfig,
    moonshine: OfflineMoonshineV112,
    fire_red_asr: SherpaOnnxOfflineFireRedAsrModelConfig,
    dolphin: SherpaOnnxOfflineDolphinModelConfig,
    zipformer_ctc: SherpaOnnxOfflineZipformerCtcModelConfig,
    canary: SherpaOnnxOfflineCanaryModelConfig,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct OfflineRecognizerConfigV112 {
    feat_config: SherpaOnnxFeatureConfig,
    model_config: OfflineModelConfigV112,
    lm_config: SherpaOnnxOfflineLMConfig,
    decoding_method: *const c_char,
    max_active_paths: i32,
    hotwords_file: *const c_char,
    hotwords_score: f32,
    rule_fsts: *const c_char,
    rule_fars: *const c_char,
    blank_penalty: f32,
    hr: SherpaOnnxHomophoneReplacerConfig,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct OnlineModelConfigV112 {
    transducer: SherpaOnnxOnlineTransducerModelConfig,
    paraformer: SherpaOnnxOnlineParaformerModelConfig,
    zipformer2_ctc: SherpaOnnxOnlineZipformer2CtcModelConfig,
    tokens: *const c_char,
    num_threads: i32,
    provider: *const c_char,
    debug: i32,
    model_type: *const c_char,
    modeling_unit: *const c_char,
    bpe_vocab: *const c_char,
    tokens_buf: *const c_char,
    tokens_buf_size: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct OnlineRecognizerConfigV112 {
    feat_config: SherpaOnnxFeatureConfig,
    model_config: OnlineModelConfigV112,
    decoding_method: *const c_char,
    max_active_paths: i32,
    enable_endpoint: i32,
    rule1_min_trailing_silence: f32,
    rule2_min_trailing_silence: f32,
    rule3_min_utterance_length: f32,
    hotwords_file: *const c_char,
    hotwords_score: f32,
    ctc_fst_decoder_config: SherpaOnnxOnlineCtcFstDecoderConfig,
    rule_fsts: *const c_char,
    rule_fars: *const c_char,
    blank_penalty: f32,
    hotwords_buf: *const c_char,
    hotwords_buf_size: i32,
    hr: SherpaOnnxHomophoneReplacerConfig,
}

// ---------------------------------------------------------------------------
// Profile: v2.0.x (macOS sherpa-onnx 2.0.3)
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy)]
struct OfflineWhisperV20 {
    encoder: *const c_char,
    decoder: *const c_char,
    language: *const c_char,
    task: *const c_char,
    tail_paddings: i32,
    enable_token_timestamps: i32,
    enable_segment_timestamps: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct OfflineMoonshineV20 {
    preprocessor: *const c_char,
    encoder: *const c_char,
    uncached_decoder: *const c_char,
    cached_decoder: *const c_char,
    merged_decoder: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct OfflineWenetCtcV20 {
    model: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct OfflineOmnilingualAsrCtcV20 {
    model: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct OfflineMedAsrCtcV20 {
    model: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct OfflineFunAsrNanoV20 {
    encoder_adaptor: *const c_char,
    llm: *const c_char,
    embedding: *const c_char,
    tokenizer: *const c_char,
    system_prompt: *const c_char,
    user_prompt: *const c_char,
    max_new_tokens: i32,
    temperature: f32,
    top_p: f32,
    seed: i32,
    language: *const c_char,
    itn: i32,
    hotwords: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct OfflineFireRedAsrCtcV20 {
    model: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct OfflineQwen3AsrV20 {
    conv_frontend: *const c_char,
    encoder: *const c_char,
    decoder: *const c_char,
    tokenizer: *const c_char,
    max_total_len: i32,
    max_new_tokens: i32,
    temperature: f32,
    top_p: f32,
    seed: i32,
    hotwords: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct OfflineCohereTranscribeV20 {
    encoder: *const c_char,
    decoder: *const c_char,
    language: *const c_char,
    use_punct: i32,
    use_itn: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct OfflineCtcFstDecoderV20 {
    graph: *const c_char,
    max_active: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct OfflineModelConfigV20 {
    transducer: SherpaOnnxOfflineTransducerModelConfig,
    paraformer: SherpaOnnxOfflineParaformerModelConfig,
    nemo_ctc: SherpaOnnxOfflineNemoEncDecCtcModelConfig,
    whisper: OfflineWhisperV20,
    tdnn: SherpaOnnxOfflineTdnnModelConfig,
    tokens: *const c_char,
    num_threads: i32,
    debug: i32,
    provider: *const c_char,
    model_type: *const c_char,
    modeling_unit: *const c_char,
    bpe_vocab: *const c_char,
    telespeech_ctc: *const c_char,
    sense_voice: SherpaOnnxOfflineSenseVoiceModelConfig,
    moonshine: OfflineMoonshineV20,
    fire_red_asr: SherpaOnnxOfflineFireRedAsrModelConfig,
    dolphin: SherpaOnnxOfflineDolphinModelConfig,
    zipformer_ctc: SherpaOnnxOfflineZipformerCtcModelConfig,
    canary: SherpaOnnxOfflineCanaryModelConfig,
    wenet_ctc: OfflineWenetCtcV20,
    omnilingual: OfflineOmnilingualAsrCtcV20,
    medasr: OfflineMedAsrCtcV20,
    funasr_nano: OfflineFunAsrNanoV20,
    fire_red_asr_ctc: OfflineFireRedAsrCtcV20,
    qwen3_asr: OfflineQwen3AsrV20,
    cohere_transcribe: OfflineCohereTranscribeV20,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct OfflineRecognizerConfigV11240 {
    feat_config: SherpaOnnxFeatureConfig,
    model_config: OfflineModelConfigV20,
    lm_config: SherpaOnnxOfflineLMConfig,
    decoding_method: *const c_char,
    max_active_paths: i32,
    hotwords_file: *const c_char,
    hotwords_score: f32,
    rule_fsts: *const c_char,
    rule_fars: *const c_char,
    blank_penalty: f32,
    hr: SherpaOnnxHomophoneReplacerConfig,
}

// The 2.0.3 header adds a decoder after the complete 1.12.40 layout.
#[repr(C)]
#[derive(Clone, Copy)]
struct OfflineRecognizerConfigV20 {
    base: OfflineRecognizerConfigV11240,
    ctc_fst_decoder_config: OfflineCtcFstDecoderV20,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct OnlineModelConfigV20 {
    transducer: SherpaOnnxOnlineTransducerModelConfig,
    paraformer: SherpaOnnxOnlineParaformerModelConfig,
    zipformer2_ctc: SherpaOnnxOnlineZipformer2CtcModelConfig,
    tokens: *const c_char,
    num_threads: i32,
    provider: *const c_char,
    debug: i32,
    model_type: *const c_char,
    modeling_unit: *const c_char,
    bpe_vocab: *const c_char,
    tokens_buf: *const c_char,
    tokens_buf_size: i32,
    nemo_ctc: SherpaOnnxOnlineNemoCtcModelConfig,
    t_one_ctc: SherpaOnnxOnlineToneCtcModelConfig,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct OnlineRecognizerConfigV20 {
    feat_config: SherpaOnnxFeatureConfig,
    model_config: OnlineModelConfigV20,
    decoding_method: *const c_char,
    max_active_paths: i32,
    enable_endpoint: i32,
    rule1_min_trailing_silence: f32,
    rule2_min_trailing_silence: f32,
    rule3_min_utterance_length: f32,
    hotwords_file: *const c_char,
    hotwords_score: f32,
    ctc_fst_decoder_config: SherpaOnnxOnlineCtcFstDecoderConfig,
    rule_fsts: *const c_char,
    rule_fars: *const c_char,
    blank_penalty: f32,
    hotwords_buf: *const c_char,
    hotwords_buf_size: i32,
    hr: SherpaOnnxHomophoneReplacerConfig,
}

// Prefix fields of SherpaOnnxOfflineRecognizerResult are identical in v1.12.7 and v2.0.3.
#[repr(C)]
struct OfflineRecognizerResultPrefix {
    text: *const c_char,
    timestamps: *mut f32,
    count: i32,
    tokens: *const c_char,
    tokens_arr: *const *const c_char,
    json: *const c_char,
    lang: *const c_char,
    emotion: *const c_char,
    event: *const c_char,
}

#[repr(C)]
struct OnlineRecognizerResult {
    text: *const c_char,
    tokens: *const c_char,
    tokens_arr: *const *const c_char,
    timestamps: *mut f32,
    count: i32,
    json: *const c_char,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SherpaAbiProfile {
    V1_12,
    V1_12_40,
    V2_0,
}

impl SherpaAbiProfile {
    pub fn from_version_str(ver: &str) -> Self {
        if matches!(ver.trim(), "1.12.40" | "v1.12.40") {
            return Self::V1_12_40;
        }
        let major: u32 = ver
            .trim()
            .split('.')
            .next()
            .and_then(|s| s.parse().ok())
            .unwrap_or(1);
        if major >= 2 {
            SherpaAbiProfile::V2_0
        } else {
            SherpaAbiProfile::V1_12
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            SherpaAbiProfile::V1_12 => "v1.12",
            SherpaAbiProfile::V1_12_40 => "v1.12.40",
            SherpaAbiProfile::V2_0 => "v2.0",
        }
    }
}

// ---------------------------------------------------------------------------
// Dynamic function table
// ---------------------------------------------------------------------------

struct SherpaSymbols {
    get_version_str: Option<unsafe extern "C" fn() -> *const c_char>,

    create_offline_recognizer: unsafe extern "C" fn(*const c_void) -> *const c_void,
    destroy_offline_recognizer: unsafe extern "C" fn(*const c_void),
    create_offline_stream: unsafe extern "C" fn(*const c_void) -> *const c_void,
    destroy_offline_stream: unsafe extern "C" fn(*const c_void),
    accept_waveform_offline: unsafe extern "C" fn(*const c_void, i32, *const f32, i32),
    decode_offline_stream: unsafe extern "C" fn(*const c_void, *const c_void),
    get_offline_stream_result:
        unsafe extern "C" fn(*const c_void) -> *const OfflineRecognizerResultPrefix,
    destroy_offline_recognizer_result: unsafe extern "C" fn(*const OfflineRecognizerResultPrefix),

    create_online_recognizer: unsafe extern "C" fn(*const c_void) -> *const c_void,
    destroy_online_recognizer: unsafe extern "C" fn(*const c_void),
    create_online_stream: unsafe extern "C" fn(*const c_void) -> *const c_void,
    destroy_online_stream: unsafe extern "C" fn(*const c_void),
    online_stream_accept_waveform: unsafe extern "C" fn(*const c_void, i32, *const f32, i32),
    online_stream_input_finished: unsafe extern "C" fn(*const c_void),
    is_online_stream_ready: unsafe extern "C" fn(*const c_void, *const c_void) -> i32,
    decode_online_stream: unsafe extern "C" fn(*const c_void, *const c_void),
    get_online_stream_result:
        unsafe extern "C" fn(*const c_void, *const c_void) -> *const OnlineRecognizerResult,
    destroy_online_recognizer_result: unsafe extern "C" fn(*const OnlineRecognizerResult),
}

struct SherpaLib {
    // Keep onnxruntime loaded first (when colocated) so dependent symbols resolve cleanly.
    _ort_lib: Option<Library>,
    _lib: Library,
    syms: SherpaSymbols,
    pub path: PathBuf,
    pub version: String,
    pub abi: SherpaAbiProfile,
}

unsafe impl Send for SherpaLib {}
unsafe impl Sync for SherpaLib {}

impl SherpaLib {
    fn load(path: &Path) -> Result<Self, AsrError> {
        let ort_lib = path.parent().and_then(|dir| {
            let candidate = dir.join(ORT_LIB_NAME);
            if candidate.is_file() {
                unsafe { Library::new(&candidate).ok() }
            } else {
                None
            }
        });

        let lib = unsafe { Library::new(path) }.map_err(|e| AsrError {
            code: AsrErrorCode::Unavailable,
            message: format!("failed to load {}: {e}", path.display()),
        })?;

        macro_rules! load_sym {
            ($name:literal, $ty:ty) => {{
                let sym: Symbol<'_, $ty> = unsafe { lib.get($name) }.map_err(|e| AsrError {
                    code: AsrErrorCode::Unavailable,
                    message: format!("missing symbol in {}: {e}", path.display()),
                })?;
                *sym
            }};
        }

        let get_version_str = unsafe {
            lib.get::<unsafe extern "C" fn() -> *const c_char>(b"SherpaOnnxGetVersionStr\0")
                .ok()
                .map(|s| *s)
        };

        let version = match get_version_str {
            Some(f) => unsafe {
                let p = f();
                if p.is_null() {
                    "unknown".to_string()
                } else {
                    CStr::from_ptr(p).to_string_lossy().into_owned()
                }
            },
            None => "unknown".to_string(),
        };
        let abi = SherpaAbiProfile::from_version_str(&version);

        let syms = SherpaSymbols {
            get_version_str,
            create_offline_recognizer: load_sym!(
                b"SherpaOnnxCreateOfflineRecognizer\0",
                unsafe extern "C" fn(*const c_void) -> *const c_void
            ),
            destroy_offline_recognizer: load_sym!(
                b"SherpaOnnxDestroyOfflineRecognizer\0",
                unsafe extern "C" fn(*const c_void)
            ),
            create_offline_stream: load_sym!(
                b"SherpaOnnxCreateOfflineStream\0",
                unsafe extern "C" fn(*const c_void) -> *const c_void
            ),
            destroy_offline_stream: load_sym!(
                b"SherpaOnnxDestroyOfflineStream\0",
                unsafe extern "C" fn(*const c_void)
            ),
            accept_waveform_offline: load_sym!(
                b"SherpaOnnxAcceptWaveformOffline\0",
                unsafe extern "C" fn(*const c_void, i32, *const f32, i32)
            ),
            decode_offline_stream: load_sym!(
                b"SherpaOnnxDecodeOfflineStream\0",
                unsafe extern "C" fn(*const c_void, *const c_void)
            ),
            get_offline_stream_result: load_sym!(
                b"SherpaOnnxGetOfflineStreamResult\0",
                unsafe extern "C" fn(*const c_void) -> *const OfflineRecognizerResultPrefix
            ),
            destroy_offline_recognizer_result: load_sym!(
                b"SherpaOnnxDestroyOfflineRecognizerResult\0",
                unsafe extern "C" fn(*const OfflineRecognizerResultPrefix)
            ),
            create_online_recognizer: load_sym!(
                b"SherpaOnnxCreateOnlineRecognizer\0",
                unsafe extern "C" fn(*const c_void) -> *const c_void
            ),
            destroy_online_recognizer: load_sym!(
                b"SherpaOnnxDestroyOnlineRecognizer\0",
                unsafe extern "C" fn(*const c_void)
            ),
            create_online_stream: load_sym!(
                b"SherpaOnnxCreateOnlineStream\0",
                unsafe extern "C" fn(*const c_void) -> *const c_void
            ),
            destroy_online_stream: load_sym!(
                b"SherpaOnnxDestroyOnlineStream\0",
                unsafe extern "C" fn(*const c_void)
            ),
            online_stream_accept_waveform: load_sym!(
                b"SherpaOnnxOnlineStreamAcceptWaveform\0",
                unsafe extern "C" fn(*const c_void, i32, *const f32, i32)
            ),
            online_stream_input_finished: load_sym!(
                b"SherpaOnnxOnlineStreamInputFinished\0",
                unsafe extern "C" fn(*const c_void)
            ),
            is_online_stream_ready: load_sym!(
                b"SherpaOnnxIsOnlineStreamReady\0",
                unsafe extern "C" fn(*const c_void, *const c_void) -> i32
            ),
            decode_online_stream: load_sym!(
                b"SherpaOnnxDecodeOnlineStream\0",
                unsafe extern "C" fn(*const c_void, *const c_void)
            ),
            get_online_stream_result: load_sym!(
                b"SherpaOnnxGetOnlineStreamResult\0",
                unsafe extern "C" fn(*const c_void, *const c_void) -> *const OnlineRecognizerResult
            ),
            destroy_online_recognizer_result: load_sym!(
                b"SherpaOnnxDestroyOnlineRecognizerResult\0",
                unsafe extern "C" fn(*const OnlineRecognizerResult)
            ),
        };

        let _ = syms.get_version_str;

        Ok(Self {
            _ort_lib: ort_lib,
            _lib: lib,
            syms,
            path: path.to_path_buf(),
            version,
            abi,
        })
    }
}

// ---------------------------------------------------------------------------
// Library & model discovery
// ---------------------------------------------------------------------------

/// Find `libsherpa-onnx-c-api.{dylib,so,dll}` without loading it.
pub fn find_sherpa_library() -> Option<PathBuf> {
    find_sherpa_library_with_data_dir(None)
}

/// Find `libsherpa-onnx-c-api.{dylib,so,dll}`, also checking `<data_dir>/runtime/`.
pub fn find_sherpa_library_with_data_dir(data_dir: Option<&Path>) -> Option<PathBuf> {
    find_named_runtime_lib(
        SHERPA_LIB_NAME,
        ("MEMOBATON_SHERPA_LIB_PATH", "MEMOPHIN_SHERPA_LIB_PATH"),
        ("MEMOBATON_SHERPA_LIB_DIR", "MEMOPHIN_SHERPA_LIB_DIR"),
        data_dir,
    )
}

/// Find `libonnxruntime.{dylib,so,dll}` without loading it.
pub fn find_onnxruntime_library() -> Option<PathBuf> {
    find_onnxruntime_library_with_data_dir(None)
}

/// Find `libonnxruntime.{dylib,so,dll}`, also checking `<data_dir>/runtime/`.
pub fn find_onnxruntime_library_with_data_dir(data_dir: Option<&Path>) -> Option<PathBuf> {
    find_named_runtime_lib(
        ORT_LIB_NAME,
        ("MEMOBATON_ORT_LIB_PATH", "MEMOPHIN_ORT_LIB_PATH"),
        ("MEMOBATON_SHERPA_LIB_DIR", "MEMOPHIN_SHERPA_LIB_DIR"),
        data_dir,
    )
}

fn find_named_runtime_lib(
    lib_name: &str,
    path_env: (&str, &str),
    dir_env: (&str, &str),
    data_dir: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(raw) = crate::env_var_os_compat(path_env.0, path_env.1) {
        let p = PathBuf::from(raw);
        if p.is_file() {
            return Some(p);
        }
        if p.is_dir() {
            let inside = p.join(lib_name);
            if inside.is_file() {
                return Some(inside);
            }
        }
    }

    if let Some(dir) = crate::env_var_os_compat(dir_env.0, dir_env.1) {
        let inside = PathBuf::from(dir).join(lib_name);
        if inside.is_file() {
            return Some(inside);
        }
    }

    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            let inside = dir.join(lib_name);
            if inside.is_file() {
                return Some(inside);
            }
        }
    }

    if let Some(data) = data_dir {
        let inside = data.join("runtime").join(lib_name);
        if inside.is_file() {
            return Some(inside);
        }
    }

    for env_key in ["LD_LIBRARY_PATH", "DYLD_LIBRARY_PATH"] {
        if let Some(val) = env::var_os(env_key) {
            for dir in env::split_paths(&val) {
                let inside = dir.join(lib_name);
                if inside.is_file() {
                    return Some(inside);
                }
            }
        }
    }

    let system_dirs = [
        "/opt/homebrew/lib",
        "/usr/local/lib",
        "/usr/lib",
        "/usr/lib/aarch64-linux-gnu",
        "/usr/lib/x86_64-linux-gnu",
    ];
    for dir in system_dirs {
        let inside = Path::new(dir).join(lib_name);
        if inside.is_file() {
            return Some(inside);
        }
    }

    None
}

#[derive(Debug, Clone)]
pub enum SherpaModelSpec {
    SenseVoice {
        dir: PathBuf,
        model: PathBuf,
        tokens: PathBuf,
        language: String,
    },
    ZipformerTransducer {
        dir: PathBuf,
        encoder: PathBuf,
        decoder: PathBuf,
        joiner: PathBuf,
        tokens: PathBuf,
    },
}

impl SherpaModelSpec {
    pub fn name(&self) -> &'static str {
        match self {
            SherpaModelSpec::SenseVoice { .. } => "sensevoice-small-int8",
            SherpaModelSpec::ZipformerTransducer { .. } => "zh14m",
        }
    }

    pub fn dir(&self) -> &Path {
        match self {
            SherpaModelSpec::SenseVoice { dir, .. } => dir,
            SherpaModelSpec::ZipformerTransducer { dir, .. } => dir,
        }
    }

    pub fn asset_bytes(&self) -> u64 {
        dir_size_bytes(self.dir())
    }
}

fn non_empty_file(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|m| m.is_file() && m.len() > 0)
        .unwrap_or(false)
}

fn dir_size_bytes(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        if let Ok(meta) = std::fs::metadata(&path) {
            if meta.is_file() {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

pub(crate) fn inspect_model_dir(dir: &Path, default_lang: &str) -> Option<SherpaModelSpec> {
    if !dir.is_dir() {
        return None;
    }

    // Check SenseVoice: (model.int8.onnx | model.onnx) + tokens.txt
    // Also support Android asset naming (asr-model.int8.onnx + asr-tokens.txt).
    let sv_pairs = [
        ("model.int8.onnx", "tokens.txt"),
        ("model.onnx", "tokens.txt"),
        ("asr-model.int8.onnx", "asr-tokens.txt"),
    ];
    for (model_name, tokens_name) in sv_pairs {
        let model = dir.join(model_name);
        let tokens = dir.join(tokens_name);
        if non_empty_file(&model) && non_empty_file(&tokens) {
            // Avoid misclassifying directories that also contain encoder/decoder/joiner.
            if !dir.join("encoder.onnx").is_file() {
                return Some(SherpaModelSpec::SenseVoice {
                    dir: dir.to_path_buf(),
                    model,
                    tokens,
                    language: default_lang.to_string(),
                });
            }
        }
    }

    // Check Zipformer transducer (online): encoder + decoder + joiner + tokens.txt
    let enc_candidates = ["encoder.onnx", "encoder.int8.onnx"];
    let dec_candidates = ["decoder.onnx", "decoder.int8.onnx"];
    let join_candidates = ["joiner.onnx", "joiner.int8.onnx"];
    let tokens = dir.join("tokens.txt");
    if non_empty_file(&tokens) {
        let encoder = enc_candidates
            .iter()
            .map(|n| dir.join(n))
            .find(|p| non_empty_file(p));
        let decoder = dec_candidates
            .iter()
            .map(|n| dir.join(n))
            .find(|p| non_empty_file(p));
        let joiner = join_candidates
            .iter()
            .map(|n| dir.join(n))
            .find(|p| non_empty_file(p));
        if let (Some(encoder), Some(decoder), Some(joiner)) = (encoder, decoder, joiner) {
            return Some(SherpaModelSpec::ZipformerTransducer {
                dir: dir.to_path_buf(),
                encoder,
                decoder,
                joiner,
                tokens,
            });
        }
    }

    None
}

/// Discover an ASR model directory from:
/// 1) explicit path
/// 2) active `"asr"` / `"sherpa"` resource packs under `<data_dir>/resources/`
/// 3) `MEMOBATON_ASR_MODEL_DIR` (fallback `MEMOPHIN_ASR_MODEL_DIR`)
/// 4) `<data_dir>/models/...`
pub fn discover_asr_model(explicit_dir: Option<&Path>, data_dir: Option<&Path>) -> Option<SherpaModelSpec> {
    let default_lang = crate::env_var_compat("MEMOBATON_ASR_LANGUAGE", "MEMOPHIN_ASR_LANGUAGE")
        .unwrap_or_else(|| "auto".to_string());

    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(d) = explicit_dir {
        candidates.push(d.to_path_buf());
        candidates.push(d.join("asr").join("sensevoice-small-int8"));
        candidates.push(d.join("sensevoice-small-int8"));
        candidates.push(d.join("asr").join("zh14m"));
        candidates.push(d.join("zh14m"));
    }
    if let Some(data) = data_dir {
        for active_dir in active_asr_resource_dirs(data) {
            candidates.push(active_dir);
        }
    }
    if let Some(env_dir) = crate::env_var_compat("MEMOBATON_ASR_MODEL_DIR", "MEMOPHIN_ASR_MODEL_DIR") {
        let d = PathBuf::from(env_dir);
        candidates.push(d.clone());
        candidates.push(d.join("asr").join("sensevoice-small-int8"));
        candidates.push(d.join("sensevoice-small-int8"));
        candidates.push(d.join("asr").join("zh14m"));
        candidates.push(d.join("zh14m"));
    }
    if let Some(data) = data_dir {
        let models = data.join("models");
        candidates.push(models.join("asr").join("sensevoice-small-int8"));
        candidates.push(models.join("sensevoice-small-int8"));
        candidates.push(models.join("asr").join("zh14m"));
        candidates.push(models.join("zh14m"));
        candidates.push(models.join("asr"));
    }

    for dir in candidates {
        if let Some(spec) = inspect_model_dir(&dir, &default_lang) {
            return Some(spec);
        }
    }
    None
}

fn active_asr_resource_dirs(data_dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let primary = data_dir.join(crate::DB_FILENAME);
    let legacy = data_dir.join(crate::LEGACY_DB_FILENAME);
    let db_path = if primary.exists() {
        primary
    } else if legacy.exists() {
        legacy
    } else {
        return out;
    };
    let Ok(conn) = rusqlite::Connection::open_with_flags(
        db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return out;
    };
    if let Ok(mut stmt) = conn.prepare(
        "SELECT rp.install_path
         FROM resource_pointers p
         JOIN resource_packs rp ON rp.id = p.id AND rp.version = p.active_version
         WHERE rp.kind IN ('asr', 'sherpa')
         ORDER BY p.updated_at DESC",
    ) {
        if let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0)) {
            for p in rows.flatten() {
                let pb = PathBuf::from(p);
                if pb.is_dir() {
                    out.push(pb);
                }
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Loaded recognizer handle
// ---------------------------------------------------------------------------

enum RecognizerHandle {
    Offline {
        lib: Arc<SherpaLib>,
        ptr: *const c_void,
    },
    Online {
        lib: Arc<SherpaLib>,
        ptr: *const c_void,
    },
}

unsafe impl Send for RecognizerHandle {}

impl Drop for RecognizerHandle {
    fn drop(&mut self) {
        match self {
            RecognizerHandle::Offline { lib, ptr } => {
                if !ptr.is_null() {
                    unsafe { (lib.syms.destroy_offline_recognizer)(*ptr) };
                }
            }
            RecognizerHandle::Online { lib, ptr } => {
                if !ptr.is_null() {
                    unsafe { (lib.syms.destroy_online_recognizer)(*ptr) };
                }
            }
        }
    }
}

fn cstr_from_path(p: &Path) -> Result<CString, AsrError> {
    CString::new(p.to_string_lossy().as_bytes()).map_err(|_| AsrError {
        code: AsrErrorCode::InvalidInput,
        message: format!("path contains interior NUL byte: {}", p.display()),
    })
}

fn clean_tag(raw: &str) -> String {
    let trimmed = raw.trim();
    trimmed
        .trim_start_matches("<|")
        .trim_end_matches("|>")
        .trim()
        .to_string()
}

fn create_offline_sensevoice(
    lib: &Arc<SherpaLib>,
    model: &Path,
    tokens: &Path,
    language: &str,
    num_threads: i32,
) -> Result<RecognizerHandle, AsrError> {
    let model_c = cstr_from_path(model)?;
    let tokens_c = cstr_from_path(tokens)?;
    let lang_c = CString::new(language).unwrap_or_else(|_| CString::new("auto").unwrap());
    let provider_c = CString::new("cpu").unwrap();
    let decoding_c = CString::new("greedy_search").unwrap();
    let empty_c = CString::new("").unwrap();

    let ptr = match lib.abi {
        SherpaAbiProfile::V1_12 => {
            let mut cfg: OfflineRecognizerConfigV112 = unsafe { std::mem::zeroed() };
            cfg.feat_config.sample_rate = SAMPLE_RATE as i32;
            cfg.feat_config.feature_dim = 80;
            cfg.model_config.sense_voice.model = model_c.as_ptr();
            cfg.model_config.sense_voice.language = lang_c.as_ptr();
            cfg.model_config.sense_voice.use_itn = 1;
            cfg.model_config.tokens = tokens_c.as_ptr();
            cfg.model_config.num_threads = num_threads;
            cfg.model_config.debug = 0;
            cfg.model_config.provider = provider_c.as_ptr();
            cfg.decoding_method = decoding_c.as_ptr();
            cfg.max_active_paths = 4;
            cfg.hotwords_file = empty_c.as_ptr();
            cfg.hotwords_score = 1.5;
            cfg.rule_fsts = empty_c.as_ptr();
            cfg.rule_fars = empty_c.as_ptr();
            unsafe {
                (lib.syms.create_offline_recognizer)(
                    &cfg as *const OfflineRecognizerConfigV112 as *const c_void,
                )
            }
        }
        SherpaAbiProfile::V1_12_40 | SherpaAbiProfile::V2_0 => {
            let mut cfg: OfflineRecognizerConfigV11240 = unsafe { std::mem::zeroed() };
            cfg.feat_config.sample_rate = SAMPLE_RATE as i32;
            cfg.feat_config.feature_dim = 80;
            cfg.model_config.sense_voice.model = model_c.as_ptr();
            cfg.model_config.sense_voice.language = lang_c.as_ptr();
            cfg.model_config.sense_voice.use_itn = 1;
            cfg.model_config.tokens = tokens_c.as_ptr();
            cfg.model_config.num_threads = num_threads;
            cfg.model_config.debug = 0;
            cfg.model_config.provider = provider_c.as_ptr();
            cfg.decoding_method = decoding_c.as_ptr();
            cfg.max_active_paths = 4;
            cfg.hotwords_file = empty_c.as_ptr();
            cfg.hotwords_score = 1.5;
            cfg.rule_fsts = empty_c.as_ptr();
            cfg.rule_fars = empty_c.as_ptr();
            unsafe {
                if lib.abi == SherpaAbiProfile::V1_12_40 {
                    (lib.syms.create_offline_recognizer)(std::ptr::from_ref(&cfg).cast())
                } else {
                    let extended = OfflineRecognizerConfigV20 {
                        base: cfg,
                        ctc_fst_decoder_config: std::mem::zeroed(),
                    };
                    (lib.syms.create_offline_recognizer)(std::ptr::from_ref(&extended).cast())
                }
            }
        }
    };

    if ptr.is_null() {
        return Err(AsrError {
            code: AsrErrorCode::InternalError,
            message: format!(
                "SherpaOnnxCreateOfflineRecognizer returned null (abi={}, ver={})",
                lib.abi.as_str(),
                lib.version
            ),
        });
    }

    Ok(RecognizerHandle::Offline {
        lib: Arc::clone(lib),
        ptr,
    })
}

fn create_online_zipformer(
    lib: &Arc<SherpaLib>,
    encoder: &Path,
    decoder: &Path,
    joiner: &Path,
    tokens: &Path,
    num_threads: i32,
) -> Result<RecognizerHandle, AsrError> {
    let enc_c = cstr_from_path(encoder)?;
    let dec_c = cstr_from_path(decoder)?;
    let join_c = cstr_from_path(joiner)?;
    let tokens_c = cstr_from_path(tokens)?;
    let provider_c = CString::new("cpu").unwrap();
    let decoding_c = CString::new("greedy_search").unwrap();
    let empty_c = CString::new("").unwrap();

    let ptr = match lib.abi {
        SherpaAbiProfile::V1_12 => {
            let mut cfg: OnlineRecognizerConfigV112 = unsafe { std::mem::zeroed() };
            cfg.feat_config.sample_rate = SAMPLE_RATE as i32;
            cfg.feat_config.feature_dim = 80;
            cfg.model_config.transducer.encoder = enc_c.as_ptr();
            cfg.model_config.transducer.decoder = dec_c.as_ptr();
            cfg.model_config.transducer.joiner = join_c.as_ptr();
            cfg.model_config.tokens = tokens_c.as_ptr();
            cfg.model_config.num_threads = num_threads;
            cfg.model_config.provider = provider_c.as_ptr();
            cfg.model_config.debug = 0;
            cfg.decoding_method = decoding_c.as_ptr();
            cfg.max_active_paths = 4;
            cfg.enable_endpoint = 0;
            cfg.hotwords_file = empty_c.as_ptr();
            cfg.hotwords_score = 1.5;
            cfg.rule_fsts = empty_c.as_ptr();
            cfg.rule_fars = empty_c.as_ptr();
            unsafe {
                (lib.syms.create_online_recognizer)(
                    &cfg as *const OnlineRecognizerConfigV112 as *const c_void,
                )
            }
        }
        SherpaAbiProfile::V1_12_40 | SherpaAbiProfile::V2_0 => {
            let mut cfg: OnlineRecognizerConfigV20 = unsafe { std::mem::zeroed() };
            cfg.feat_config.sample_rate = SAMPLE_RATE as i32;
            cfg.feat_config.feature_dim = 80;
            cfg.model_config.transducer.encoder = enc_c.as_ptr();
            cfg.model_config.transducer.decoder = dec_c.as_ptr();
            cfg.model_config.transducer.joiner = join_c.as_ptr();
            cfg.model_config.tokens = tokens_c.as_ptr();
            cfg.model_config.num_threads = num_threads;
            cfg.model_config.provider = provider_c.as_ptr();
            cfg.model_config.debug = 0;
            cfg.decoding_method = decoding_c.as_ptr();
            cfg.max_active_paths = 4;
            cfg.enable_endpoint = 0;
            cfg.hotwords_file = empty_c.as_ptr();
            cfg.hotwords_score = 1.5;
            cfg.rule_fsts = empty_c.as_ptr();
            cfg.rule_fars = empty_c.as_ptr();
            unsafe {
                (lib.syms.create_online_recognizer)(
                    &cfg as *const OnlineRecognizerConfigV20 as *const c_void,
                )
            }
        }
    };

    if ptr.is_null() {
        return Err(AsrError {
            code: AsrErrorCode::InternalError,
            message: format!(
                "SherpaOnnxCreateOnlineRecognizer returned null (abi={}, ver={})",
                lib.abi.as_str(),
                lib.version
            ),
        });
    }

    Ok(RecognizerHandle::Online {
        lib: Arc::clone(lib),
        ptr,
    })
}

// ---------------------------------------------------------------------------
// Public SherpaFfiAsrProvider
// ---------------------------------------------------------------------------

struct ProviderState {
    lib: Option<Arc<SherpaLib>>,
    recognizer: Option<RecognizerHandle>,
    active_model: Option<SherpaModelSpec>,
    last_used: Option<Instant>,
}

pub struct SherpaFfiAsrProvider {
    pub model_dir: Option<PathBuf>,
    pub data_dir: Option<PathBuf>,
    pub num_threads: i32,
    pub idle_timeout: Option<Duration>,
    state: Mutex<ProviderState>,
}

impl std::fmt::Debug for SherpaFfiAsrProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let loaded = self.is_loaded();
        f.debug_struct("SherpaFfiAsrProvider")
            .field("model_dir", &self.model_dir)
            .field("data_dir", &self.data_dir)
            .field("num_threads", &self.num_threads)
            .field("loaded", &loaded)
            .finish()
    }
}

impl Default for SherpaFfiAsrProvider {
    fn default() -> Self {
        Self::new(None, None)
    }
}

impl SherpaFfiAsrProvider {
    pub fn new(model_dir: Option<PathBuf>, data_dir: Option<PathBuf>) -> Self {
        let num_threads = crate::env_var_compat("MEMOBATON_ASR_THREADS", "MEMOPHIN_ASR_THREADS")
            .and_then(|s| s.parse::<i32>().ok())
            .filter(|n| *n > 0)
            .unwrap_or(2);
        let idle_timeout =
            crate::env_var_compat("MEMOBATON_ASR_IDLE_TIMEOUT_SECS", "MEMOPHIN_ASR_IDLE_TIMEOUT_SECS")
                .and_then(|s| s.parse::<u64>().ok())
                .filter(|s| *s > 0)
                .map(Duration::from_secs);

        Self {
            model_dir,
            data_dir,
            num_threads,
            idle_timeout,
            state: Mutex::new(ProviderState {
                lib: None,
                recognizer: None,
                active_model: None,
                last_used: None,
            }),
        }
    }

    pub fn discovered_model(&self) -> Option<SherpaModelSpec> {
        discover_asr_model(self.model_dir.as_deref(), self.data_dir.as_deref())
    }

    pub fn is_library_present(&self) -> bool {
        find_sherpa_library_with_data_dir(self.data_dir.as_deref()).is_some()
    }

    pub fn runtime_info(&self) -> (Option<String>, Option<String>, Option<String>) {
        let st = self.state.lock().unwrap();
        let ver = st.lib.as_ref().map(|l| l.version.clone());
        let abi = st.lib.as_ref().map(|l| l.abi.as_str().to_string());
        let model = st
            .active_model
            .as_ref()
            .map(|m| m.name().to_string())
            .or_else(|| self.discovered_model().map(|m| m.name().to_string()));
        (ver, abi, model)
    }

    /// Unload the recognizer if it has been idle longer than `idle_timeout`.
    pub fn maybe_unload_idle(&self) -> bool {
        let Some(timeout) = self.idle_timeout else {
            return false;
        };
        let mut st = self.state.lock().unwrap();
        if st.recognizer.is_some() {
            if let Some(last) = st.last_used {
                if last.elapsed() >= timeout {
                    st.recognizer = None;
                    st.active_model = None;
                    return true;
                }
            }
        }
        false
    }
}

impl AsrProvider for SherpaFfiAsrProvider {
    fn id(&self) -> &'static str {
        "asr.local_sherpa"
    }

    fn is_available(&self) -> bool {
        self.is_library_present() && self.discovered_model().is_some()
    }

    fn asset_bytes(&self) -> u64 {
        self.discovered_model().map(|m| m.asset_bytes()).unwrap_or(0)
    }

    fn is_loaded(&self) -> bool {
        self.state.lock().unwrap().recognizer.is_some()
    }

    fn load(&self) -> Result<(), AsrError> {
        let mut st = self.state.lock().unwrap();
        if st.recognizer.is_some() {
            st.last_used = Some(Instant::now());
            return Ok(());
        }

        let lib_path = find_sherpa_library_with_data_dir(self.data_dir.as_deref()).ok_or_else(|| AsrError {
            code: AsrErrorCode::Unavailable,
            message: format!("{SHERPA_LIB_NAME} not found"),
        })?;

        let model_spec = self.discovered_model().ok_or_else(|| AsrError {
            code: AsrErrorCode::ModelMissing,
            message: "no sherpa-onnx ASR model found (checked active resources, MEMOBATON_ASR_MODEL_DIR, and data_dir/models)"
                .to_string(),
        })?;

        let lib = match &st.lib {
            Some(existing) if existing.path == lib_path => Arc::clone(existing),
            _ => {
                let loaded = Arc::new(SherpaLib::load(&lib_path)?);
                st.lib = Some(Arc::clone(&loaded));
                loaded
            }
        };

        let recognizer = match &model_spec {
            SherpaModelSpec::SenseVoice {
                model,
                tokens,
                language,
                ..
            } => create_offline_sensevoice(&lib, model, tokens, language, self.num_threads)?,
            SherpaModelSpec::ZipformerTransducer {
                encoder,
                decoder,
                joiner,
                tokens,
                ..
            } => create_online_zipformer(&lib, encoder, decoder, joiner, tokens, self.num_threads)?,
        };

        st.recognizer = Some(recognizer);
        st.active_model = Some(model_spec);
        st.last_used = Some(Instant::now());
        Ok(())
    }

    fn unload(&self) {
        let mut st = self.state.lock().unwrap();
        st.recognizer = None;
        st.active_model = None;
        st.last_used = None;
    }

    fn transcribe(
        &self,
        req: &AsrRequest,
        cancel: &AsrCancelToken,
    ) -> Result<Vec<AsrUtterance>, AsrError> {
        self.transcribe_aligned(req,cancel).map(|(rows,_)| rows)
    }
    fn transcribe_aligned(
        &self,
        req: &AsrRequest,
        cancel: &AsrCancelToken,
    ) -> Result<(Vec<AsrUtterance>, Vec<AsrUtterance>), AsrError> {
        if cancel.is_cancelled() {
            return Err(AsrError {
                code: AsrErrorCode::Cancelled,
                message: "transcription cancelled before start".to_string(),
            });
        }
        if req.pcm.is_empty() || req.pcm.len() % 2 != 0 {
            return Err(AsrError {
                code: AsrErrorCode::InvalidInput,
                message: "PCM must be non-empty even-length 16kHz 16-bit mono".to_string(),
            });
        }

        // Lazy load on first transcription request.
        if !self.is_loaded() {
            self.load()?;
        }

        let samples = pcm16_le_to_f32(&req.pcm);
        let duration_ms = ((samples.len() as u64) * 1000) / (SAMPLE_RATE as u64);

        let mut st = self.state.lock().unwrap();
        st.last_used = Some(Instant::now());

        let Some(rec) = st.recognizer.as_ref() else {
            return Err(AsrError {
                code: AsrErrorCode::NotLoaded,
                message: "sherpa-onnx recognizer was unloaded before decode".to_string(),
            });
        };

        let mut words = Vec::new();
        let (text, lang) = match rec {
            RecognizerHandle::Offline { lib, ptr } => {
                if cancel.is_cancelled() {
                    return Err(AsrError {
                        code: AsrErrorCode::Cancelled,
                        message: "transcription cancelled".to_string(),
                    });
                }
                let stream = unsafe { (lib.syms.create_offline_stream)(*ptr) };
                if stream.is_null() {
                    return Err(AsrError {
                        code: AsrErrorCode::InternalError,
                        message: "SherpaOnnxCreateOfflineStream returned null".to_string(),
                    });
                }
                unsafe {
                    (lib.syms.accept_waveform_offline)(
                        stream,
                        SAMPLE_RATE as i32,
                        samples.as_ptr(),
                        samples.len() as i32,
                    );
                    (lib.syms.decode_offline_stream)(*ptr, stream);
                }
                let res = unsafe { (lib.syms.get_offline_stream_result)(stream) };
                let (text, lang) = if res.is_null() {
                    (String::new(), None)
                } else {
                    let r = unsafe { &*res };
                    let text = if r.text.is_null() {
                        String::new()
                    } else {
                        unsafe { CStr::from_ptr(r.text) }
                            .to_string_lossy()
                            .trim()
                            .to_string()
                    };
                    let lang = if r.lang.is_null() {
                        None
                    } else {
                        let cleaned =
                            clean_tag(&unsafe { CStr::from_ptr(r.lang) }.to_string_lossy());
                        if cleaned.is_empty() {
                            None
                        } else {
                            Some(cleaned)
                        }
                    };
                    if !r.json.is_null() {
                        let bytes = unsafe { CStr::from_ptr(r.json) }.to_bytes();
                        if let Ok(payload) = serde_json::from_slice(bytes) {
                            words = crate::asr::alignment::words(
                                &text,
                                lang.clone().or_else(|| req.language.clone()),
                                duration_ms,
                                &payload,
                            )
                            .unwrap_or_default();
                        }
                    }
                    unsafe { (lib.syms.destroy_offline_recognizer_result)(res) };
                    (text, lang)
                };
                unsafe { (lib.syms.destroy_offline_stream)(stream) };
                (text, lang)
            }
            RecognizerHandle::Online { lib, ptr } => {
                let stream = unsafe { (lib.syms.create_online_stream)(*ptr) };
                if stream.is_null() {
                    return Err(AsrError {
                        code: AsrErrorCode::InternalError,
                        message: "SherpaOnnxCreateOnlineStream returned null".to_string(),
                    });
                }
                let start = Instant::now();
                let chunk_len = (SAMPLE_RATE as usize) / 2; // 500ms chunks for responsive cancel/timeout
                for chunk in samples.chunks(chunk_len) {
                    if cancel.is_cancelled() {
                        unsafe { (lib.syms.destroy_online_stream)(stream) };
                        return Err(AsrError {
                            code: AsrErrorCode::Cancelled,
                            message: "transcription cancelled".to_string(),
                        });
                    }
                    if start.elapsed() > req.timeout {
                        unsafe { (lib.syms.destroy_online_stream)(stream) };
                        return Err(AsrError {
                            code: AsrErrorCode::Timeout,
                            message: "transcription timed out".to_string(),
                        });
                    }
                    unsafe {
                        (lib.syms.online_stream_accept_waveform)(
                            stream,
                            SAMPLE_RATE as i32,
                            chunk.as_ptr(),
                            chunk.len() as i32,
                        );
                        while (lib.syms.is_online_stream_ready)(*ptr, stream) != 0 {
                            (lib.syms.decode_online_stream)(*ptr, stream);
                        }
                    }
                }
                // Flush trailing syllable with 0.5s silence tail padding.
                let tail_pad = vec![0.0f32; (SAMPLE_RATE as usize) / 2];
                unsafe {
                    (lib.syms.online_stream_accept_waveform)(
                        stream,
                        SAMPLE_RATE as i32,
                        tail_pad.as_ptr(),
                        tail_pad.len() as i32,
                    );
                    (lib.syms.online_stream_input_finished)(stream);
                    while (lib.syms.is_online_stream_ready)(*ptr, stream) != 0 {
                        (lib.syms.decode_online_stream)(*ptr, stream);
                    }
                }
                let res = unsafe { (lib.syms.get_online_stream_result)(*ptr, stream) };
                let text = if res.is_null() {
                    String::new()
                } else {
                    let r = unsafe { &*res };
                    let text = if r.text.is_null() {
                        String::new()
                    } else {
                        unsafe { CStr::from_ptr(r.text) }
                            .to_string_lossy()
                            .trim()
                            .to_string()
                    };
                    unsafe { (lib.syms.destroy_online_recognizer_result)(res) };
                    text
                };
                unsafe { (lib.syms.destroy_online_stream)(stream) };
                (
                    text,
                    req.language.clone().or_else(|| Some("zh".to_string())),
                )
            }
        };

        st.last_used = Some(Instant::now());

        if !text.chars().any(char::is_alphanumeric) {
            return Ok((Vec::new(), Vec::new()));
        }

        Ok((
            vec![AsrUtterance {
                start_ms: 0,
                end_ms: duration_ms,
                text,
                language: lang.or_else(|| req.language.clone()),
            }],
            words,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    #[test]
    fn abi_layouts_match_pinned_sherpa_headers() {
        // Measured with clang against official v1.12.7 c-api.h
        assert_eq!(size_of::<SherpaOnnxFeatureConfig>(), 8);
        assert_eq!(size_of::<OfflineWhisperV112>(), 40);
        assert_eq!(size_of::<OfflineMoonshineV112>(), 32);
        assert_eq!(size_of::<SherpaOnnxOfflineSenseVoiceModelConfig>(), 24);
        assert_eq!(size_of::<OfflineModelConfigV112>(), 272);
        assert_eq!(offset_of!(OfflineModelConfigV112, tokens), 88);
        assert_eq!(offset_of!(OfflineModelConfigV112, num_threads), 96);
        assert_eq!(offset_of!(OfflineModelConfigV112, provider), 104);
        assert_eq!(offset_of!(OfflineModelConfigV112, sense_voice), 144);
        assert_eq!(size_of::<OfflineRecognizerConfigV112>(), 376);
        assert_eq!(offset_of!(OfflineRecognizerConfigV112, model_config), 8);
        assert_eq!(offset_of!(OfflineRecognizerConfigV112, lm_config), 280);
        assert_eq!(offset_of!(OfflineRecognizerConfigV112, decoding_method), 296);
        assert_eq!(offset_of!(OfflineRecognizerConfigV112, hr), 352);
        assert_eq!(size_of::<OnlineModelConfigV112>(), 120);
        assert_eq!(offset_of!(OnlineModelConfigV112, tokens), 48);
        assert_eq!(offset_of!(OnlineModelConfigV112, provider), 64);
        assert_eq!(offset_of!(OnlineModelConfigV112, model_type), 80);
        assert_eq!(size_of::<OnlineRecognizerConfigV112>(), 256);
        assert_eq!(offset_of!(OnlineRecognizerConfigV112, decoding_method), 128);
        assert_eq!(offset_of!(OnlineRecognizerConfigV112, enable_endpoint), 140);
        assert_eq!(offset_of!(OnlineRecognizerConfigV112, hr), 232);

        // Measured with clang against official 2.0.3 c-api.h
        assert_eq!(size_of::<OfflineWhisperV20>(), 48);
        assert_eq!(size_of::<OfflineMoonshineV20>(), 40);
        assert_eq!(size_of::<OfflineModelConfigV20>(), 504);
        assert_eq!(offset_of!(OfflineModelConfigV20, tokens), 96);
        assert_eq!(offset_of!(OfflineModelConfigV20, num_threads), 104);
        assert_eq!(offset_of!(OfflineModelConfigV20, provider), 112);
        assert_eq!(offset_of!(OfflineModelConfigV20, sense_voice), 152);
        // NDK clang record layouts, aarch64-linux-android26, v1.12.40 and v2.0.3.
        assert_eq!(size_of::<OfflineRecognizerConfigV20>(), 624);
        assert_eq!(offset_of!(OfflineRecognizerConfigV20, base), 0);
        assert_eq!(offset_of!(OfflineRecognizerConfigV20, ctc_fst_decoder_config), 608);
        assert_eq!(size_of::<OfflineRecognizerConfigV11240>(), 608);
        assert_eq!(offset_of!(OfflineRecognizerConfigV11240, model_config), 8);
        assert_eq!(offset_of!(OfflineRecognizerConfigV11240, lm_config), 512);
        assert_eq!(offset_of!(OfflineRecognizerConfigV11240, decoding_method), 528);
        assert_eq!(offset_of!(OfflineRecognizerConfigV11240, hr), 584);
        assert_eq!(offset_of!(OfflineRecognizerConfigV11240, hotwords_file), 544);
        assert_eq!(offset_of!(OfflineRecognizerConfigV11240, rule_fsts), 560);
        assert_eq!(size_of::<OnlineModelConfigV20>(), 136);
        assert_eq!(offset_of!(OnlineRecognizerConfigV20, model_config), 8);
        assert_eq!(offset_of!(OnlineModelConfigV20, transducer), 0);
        assert_eq!(offset_of!(OnlineModelConfigV20, num_threads), 56);
        assert_eq!(offset_of!(OnlineRecognizerConfigV20, hotwords_file), 176);
        assert_eq!(offset_of!(OnlineRecognizerConfigV20, rule_fsts), 208);
        assert_eq!(offset_of!(OnlineModelConfigV20, tokens), 48);
        assert_eq!(offset_of!(OnlineModelConfigV20, provider), 64);
        assert_eq!(offset_of!(OnlineModelConfigV20, model_type), 80);
        assert_eq!(size_of::<OnlineRecognizerConfigV20>(), 272);
        assert_eq!(offset_of!(OnlineRecognizerConfigV20, decoding_method), 144);
        assert_eq!(offset_of!(OnlineRecognizerConfigV20, enable_endpoint), 156);
        assert_eq!(offset_of!(OnlineRecognizerConfigV20, hr), 248);

        assert_eq!(size_of::<OfflineRecognizerResultPrefix>(), 72);
        assert_eq!(size_of::<OnlineRecognizerResult>(), 48);
    }

    #[test]
    fn abi_profile_detection() {
        for version in ["1.12.40", "v1.12.40"] {
            assert_eq!(SherpaAbiProfile::from_version_str(version), SherpaAbiProfile::V1_12_40);
        }
        assert_eq!(SherpaAbiProfile::from_version_str("1.12.4"), SherpaAbiProfile::V1_12);
        assert_eq!(SherpaAbiProfile::from_version_str("1.12.7"), SherpaAbiProfile::V1_12);
        assert_eq!(SherpaAbiProfile::from_version_str("1.10.30"), SherpaAbiProfile::V1_12);
        assert_eq!(SherpaAbiProfile::from_version_str("2.0.3"), SherpaAbiProfile::V2_0);
    }
}
