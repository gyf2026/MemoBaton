//! Dynamic Sherpa-ONNX speaker embedding (voiceprint) provider via `libloading`.
//!
//! Zero hard link dependency: resolves `libsherpa-onnx-c-api.{dylib,so,dll}` and
//! a speaker embedding `.onnx` model dynamically at runtime.
//! When the library or model is absent, returns an honest `missing_dependency`
//! error and NEVER fabricates speaker embeddings or matches.

use crate::audio::pcm16_le_to_f32;
use crate::ops::VoiceprintProvider;
use crate::sherpa::find_sherpa_library_with_data_dir;
use libloading::{Library, Symbol};
use std::ffi::{c_char, c_void, CString};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[path = "diarizer.rs"]
mod diarizer;
pub use diarizer::initialize_speech_helper;

fn normalized_samples(pcm: &[u8]) -> Vec<f32> {
    let mut samples = pcm16_le_to_f32(pcm);
    let level = (samples.iter().map(|v| v * v).sum::<f32>() / samples.len().max(1) as f32).sqrt();
    if (0.001..0.06).contains(&level) {
        let peak = samples.iter().map(|v| v.abs()).fold(0., f32::max);
        let gain = (0.08 / level).min(10.).min(0.9 / peak).max(1.);
        for v in &mut samples {
            *v *= gain
        }
    }
    samples
}

pub(crate) const DEFAULT_MATCH_THRESHOLD: f32 = 0.65;

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxSpeakerEmbeddingExtractorConfig {
    model: *const c_char,
    num_threads: i32,
    debug: i32,
    provider: *const c_char,
}

struct SpeakerSymbols {
    create_extractor:
        unsafe extern "C" fn(*const SherpaOnnxSpeakerEmbeddingExtractorConfig) -> *const c_void,
    destroy_extractor: unsafe extern "C" fn(*const c_void),
    extractor_dim: unsafe extern "C" fn(*const c_void) -> i32,
    create_stream: unsafe extern "C" fn(*const c_void) -> *const c_void,
    destroy_stream: unsafe extern "C" fn(*const c_void),
    accept_waveform: unsafe extern "C" fn(*const c_void, i32, *const f32, i32),
    input_finished: unsafe extern "C" fn(*const c_void),
    is_ready: unsafe extern "C" fn(*const c_void, *const c_void) -> i32,
    compute_embedding: unsafe extern "C" fn(*const c_void, *const c_void) -> *const f32,
    destroy_embedding: unsafe extern "C" fn(*const f32),
}

struct LoadedSpeakerExtractor {
    diarizer: Mutex<Option<diarizer::Worker>>,
    _lib: Library,
    syms: SpeakerSymbols,
    extractor: *const c_void,
    dim: usize,
    model_path: PathBuf,
    model_key: String,
}

unsafe impl Send for LoadedSpeakerExtractor {}
unsafe impl Sync for LoadedSpeakerExtractor {}

impl Drop for LoadedSpeakerExtractor {
    fn drop(&mut self) {
        if !self.extractor.is_null() {
            unsafe { (self.syms.destroy_extractor)(self.extractor) };
        }
    }
}

impl LoadedSpeakerExtractor {
    fn load(lib_path: &Path, model_path: &Path) -> Result<Self, String> {
        let lib = unsafe { Library::new(lib_path) }.map_err(|e| {
            format!(
                "missing_dependency: failed to load {}: {e}",
                lib_path.display()
            )
        })?;

        macro_rules! load_sym {
            ($name:literal, $ty:ty) => {{
                let sym: Symbol<'_, $ty> = unsafe { lib.get($name) }.map_err(|e| {
                    format!(
                        "missing_dependency: sherpa library missing symbol {}: {e}",
                        String::from_utf8_lossy($name)
                    )
                })?;
                *sym
            }};
        }

        let syms = SpeakerSymbols {
            create_extractor: load_sym!(
                b"SherpaOnnxCreateSpeakerEmbeddingExtractor\0",
                unsafe extern "C" fn(
                    *const SherpaOnnxSpeakerEmbeddingExtractorConfig,
                ) -> *const c_void
            ),
            destroy_extractor: load_sym!(
                b"SherpaOnnxDestroySpeakerEmbeddingExtractor\0",
                unsafe extern "C" fn(*const c_void)
            ),
            extractor_dim: load_sym!(
                b"SherpaOnnxSpeakerEmbeddingExtractorDim\0",
                unsafe extern "C" fn(*const c_void) -> i32
            ),
            create_stream: load_sym!(
                b"SherpaOnnxSpeakerEmbeddingExtractorCreateStream\0",
                unsafe extern "C" fn(*const c_void) -> *const c_void
            ),
            destroy_stream: load_sym!(
                b"SherpaOnnxDestroyOnlineStream\0",
                unsafe extern "C" fn(*const c_void)
            ),
            accept_waveform: load_sym!(
                b"SherpaOnnxOnlineStreamAcceptWaveform\0",
                unsafe extern "C" fn(*const c_void, i32, *const f32, i32)
            ),
            input_finished: load_sym!(
                b"SherpaOnnxOnlineStreamInputFinished\0",
                unsafe extern "C" fn(*const c_void)
            ),
            is_ready: load_sym!(
                b"SherpaOnnxSpeakerEmbeddingExtractorIsReady\0",
                unsafe extern "C" fn(*const c_void, *const c_void) -> i32
            ),
            compute_embedding: load_sym!(
                b"SherpaOnnxSpeakerEmbeddingExtractorComputeEmbedding\0",
                unsafe extern "C" fn(*const c_void, *const c_void) -> *const f32
            ),
            destroy_embedding: load_sym!(
                b"SherpaOnnxSpeakerEmbeddingExtractorDestroyEmbedding\0",
                unsafe extern "C" fn(*const f32)
            ),
        };

        let (_, digest) = crate::guided::sha256_file_hex(model_path)?;
        let model_key = format!("speaker.sherpa_ffi@{digest}");
        let model_c = CString::new(model_path.to_string_lossy().as_bytes())
            .map_err(|_| "invalid voiceprint model path".to_string())?;
        let provider_c = CString::new("cpu").unwrap();
        let cfg = SherpaOnnxSpeakerEmbeddingExtractorConfig {
            model: model_c.as_ptr(),
            num_threads: 2,
            debug: 0,
            provider: provider_c.as_ptr(),
        };
        let extractor = unsafe { (syms.create_extractor)(&cfg) };
        if extractor.is_null() {
            return Err(format!(
                "missing_dependency: failed to initialize voiceprint model {}",
                model_path.display()
            ));
        }
        let dim = unsafe { (syms.extractor_dim)(extractor) };
        if dim <= 0 || dim > 4096 {
            unsafe { (syms.destroy_extractor)(extractor) };
            return Err(format!("invalid voiceprint embedding dim: {dim}"));
        }
        Ok(Self {
            diarizer: Mutex::new(None),
            _lib: lib,
            syms,
            extractor,
            dim: dim as usize,
            model_path: model_path.to_path_buf(),
            model_key,
        })
    }

    fn compute(&self, pcm_s16le: &[u8]) -> Result<Vec<f32>, String> {
        let samples = normalized_samples(pcm_s16le);
        if samples.len() < 1600 {
            return Err("audio sample too short for voiceprint extraction (need >= 0.1s)".into());
        }
        let stream = unsafe { (self.syms.create_stream)(self.extractor) };
        if stream.is_null() {
            return Err("failed to create sherpa speaker embedding stream".into());
        }
        unsafe {
            (self.syms.accept_waveform)(stream, 16_000, samples.as_ptr(), samples.len() as i32);
            (self.syms.input_finished)(stream);
            let ready = (self.syms.is_ready)(self.extractor, stream);
            if ready == 0 {
                (self.syms.destroy_stream)(stream);
                return Err("audio stream not ready for voiceprint extraction".into());
            }
            let ptr = (self.syms.compute_embedding)(self.extractor, stream);
            if ptr.is_null() {
                (self.syms.destroy_stream)(stream);
                return Err("sherpa speaker embedding returned null".into());
            }
            let raw = std::slice::from_raw_parts(ptr, self.dim).to_vec();
            (self.syms.destroy_embedding)(ptr);
            (self.syms.destroy_stream)(stream);
            Ok(normalize_l2(raw))
        }
    }
}

pub(crate) fn normalize_l2(mut v: Vec<f32>) -> Vec<f32> {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 1e-8 && norm.is_finite() {
        for x in &mut v {
            *x /= norm;
        }
    }
    v
}

pub(crate) fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0f32;
    let mut na = 0.0f32;
    let mut nb = 0.0f32;
    for (x, y) in a.iter().zip(b.iter()) {
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    let denom = na.sqrt() * nb.sqrt();
    if denom > 1e-8 {
        dot / denom
    } else {
        0.0
    }
}

/// Discover an active voiceprint `.onnx` model file in:
/// 1) active `"voiceprint"` resource packs under `<data_dir>/resources/`
/// 2) `MEMOBATON_VOICEPRINT_MODEL` / `MEMOPHIN_VOICEPRINT_MODEL` env var
/// 3) `<data_dir>/models/voiceprint/*.onnx`
pub fn discover_voiceprint_model(data_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(data) = data_dir {
        if let Some(pack_dir) = find_active_resource_dir_by_kind(data, "voiceprint") {
            if let Some(onnx) = find_first_onnx(&pack_dir) {
                return Some(onnx);
            }
        }
    }
    if let Some(raw) =
        crate::env_var_compat("MEMOBATON_VOICEPRINT_MODEL", "MEMOPHIN_VOICEPRINT_MODEL")
    {
        let p = PathBuf::from(raw.trim());
        if p.is_file() {
            return Some(p);
        }
        if p.is_dir() {
            if let Some(onnx) = find_first_onnx(&p) {
                return Some(onnx);
            }
        }
    }
    if let Some(data) = data_dir {
        let dir = data.join("models").join("voiceprint");
        if let Some(onnx) = find_first_onnx(&dir) {
            return Some(onnx);
        }
    }
    None
}

fn find_first_onnx(dir: &Path) -> Option<PathBuf> {
    if !dir.is_dir() {
        return None;
    }
    let mut entries: Vec<_> = std::fs::read_dir(dir).ok()?.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let p = entry.path();
        if p.is_file()
            && p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("onnx"))
            && p.metadata().map(|m| m.len() > 0).unwrap_or(false)
        {
            return Some(p);
        }
    }
    None
}

fn find_active_resource_dir_by_kind(data_dir: &Path, kind: &str) -> Option<PathBuf> {
    let primary = data_dir.join(crate::DB_FILENAME);
    let legacy = data_dir.join(crate::LEGACY_DB_FILENAME);
    let db_path = if primary.exists() {
        primary
    } else if legacy.exists() {
        legacy
    } else {
        return None;
    };
    let conn = rusqlite::Connection::open_with_flags(
        db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let install_path: Option<String> = conn
        .query_row(
            "SELECT rp.install_path
             FROM resource_pointers p
             JOIN resource_packs rp ON rp.id = p.id AND rp.version = p.active_version
             WHERE rp.kind = ?1
             ORDER BY p.updated_at DESC
             LIMIT 1",
            rusqlite::params![kind],
            |r| r.get(0),
        )
        .ok();
    install_path.map(PathBuf::from).filter(|p| p.is_dir())
}

pub struct SherpaFfiVoiceprintProvider {
    data_dir: Option<PathBuf>,
    loaded: Mutex<Option<Arc<LoadedSpeakerExtractor>>>,
}

impl SherpaFfiVoiceprintProvider {
    pub fn new(data_dir: Option<PathBuf>) -> Self {
        Self {
            data_dir,
            loaded: Mutex::new(None),
        }
    }

    pub fn is_available_now(&self) -> bool {
        find_sherpa_library_with_data_dir(self.data_dir.as_deref()).is_some()
            && discover_voiceprint_model(self.data_dir.as_deref()).is_some()
    }

    pub fn model_path(&self) -> Option<PathBuf> {
        discover_voiceprint_model(self.data_dir.as_deref())
    }

    fn ensure_loaded(&self) -> Result<Arc<LoadedSpeakerExtractor>, String> {
        let model = discover_voiceprint_model(self.data_dir.as_deref()).ok_or_else(|| {
            "missing_dependency: 未找到声纹识别模型（请安装 voiceprint 资源包或设置 MEMOBATON_VOICEPRINT_MODEL）"
                .to_string()
        })?;
        let mut guard = self.loaded.lock().unwrap();
        if let Some(ref ext) = *guard {
            if ext.model_path == model {
                return Ok(Arc::clone(ext));
            }
        }
        let lib_path = find_sherpa_library_with_data_dir(self.data_dir.as_deref())
            .ok_or_else(|| "missing_dependency: 未找到 libsherpa-onnx-c-api 动态库".to_string())?;
        let ext = Arc::new(LoadedSpeakerExtractor::load(&lib_path, &model)?);
        *guard = Some(Arc::clone(&ext));
        Ok(ext)
    }
}

impl VoiceprintProvider for SherpaFfiVoiceprintProvider {
    fn diarization_loaded(&self) -> bool {
        self.loaded
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|ext| ext.diarizer.lock().is_ok_and(|d| d.is_some()))
    }

    fn diarize(&self, pcm: &[u8]) -> Option<Vec<(usize, usize, i32)>> {
        let path = std::env::var_os("MEMOBATON_SEGMENTATION_MODEL")
            .map(PathBuf::from)
            .or_else(|| {
                Some(
                    self.data_dir
                        .as_ref()?
                        .join("models/segmentation/sherpa-onnx-pyannote-segmentation-3-0.onnx"),
                )
            })?;
        if !path.is_file() || path.metadata().ok()?.len() == 0 {
            return None;
        }
        let ext = self.ensure_loaded().ok()?;
        let mut engine = ext.diarizer.lock().ok()?;
        if engine.is_none() {
            if std::env::var_os("MEMOBATON_SEGMENTATION_MODEL").is_none() {
                crate::guided::verify_builtin_model_integrity(
                    self.data_dir.as_deref()?,
                    &crate::guided::BUILTIN_SEGMENTATION_SPEC,
                )
                .ok()?;
            }
            let runtime =
                crate::sherpa::find_onnxruntime_library_with_data_dir(self.data_dir.as_deref())?;
            *engine = diarizer::Worker::start(&runtime, &path);
        }
        let spans = engine.as_mut()?.process(pcm);
        if spans.is_none() {
            *engine = None;
        }
        spans
    }

    fn model_key(&self) -> String {
        self.ensure_loaded()
            .map(|m| m.model_key.clone())
            .unwrap_or_default()
    }

    fn name(&self) -> &str {
        "speaker.sherpa_ffi"
    }

    fn is_available(&self) -> bool {
        self.is_available_now()
    }

    fn is_loaded(&self) -> bool {
        self.loaded.lock().unwrap().is_some()
    }

    fn asset_bytes(&self) -> u64 {
        discover_voiceprint_model(self.data_dir.as_deref())
            .and_then(|p| std::fs::metadata(p).ok())
            .map(|m| m.len())
            .unwrap_or(0)
    }

    fn enroll_pcm(&self, pcm_s16le: &[u8]) -> Result<Vec<f32>, String> {
        let ext = self.ensure_loaded()?;
        ext.compute(pcm_s16le)
    }

    fn identify_pcm(
        &self,
        pcm_s16le: &[u8],
        profiles: &[(String, Vec<f32>)],
    ) -> Result<Option<(String, f32)>, String> {
        let ext = self.ensure_loaded()?;
        if profiles.is_empty() {
            return Ok(None);
        }
        let query = ext.compute(pcm_s16le)?;
        Ok(crate::speaker::identify(
            &query,
            profiles,
            DEFAULT_MATCH_THRESHOLD,
        ))
    }

    fn unload(&self) {
        *self.loaded.lock().unwrap() = None;
    }
}

pub fn trial_load_segmentation(data_dir: &Path, path: &Path) -> Result<(), String> {
    let runtime = crate::sherpa::find_onnxruntime_library_with_data_dir(Some(data_dir))
        .ok_or("ONNX 运行库未就绪")?;
    let _engine = diarizer::Worker::start(&runtime, path).ok_or("本地说话人分离模型加载失败")?;
    Ok(())
}

/// Trial-load a speaker embedding `.onnx` file using the discovered
/// `libsherpa-onnx-c-api` dynamic library, returning its embedding dimension.
pub fn trial_load_voiceprint_file(
    data_dir: Option<&Path>,
    model_path: &Path,
) -> Result<usize, String> {
    let lib_path = find_sherpa_library_with_data_dir(data_dir)
        .ok_or_else(|| "missing_dependency: 未找到 libsherpa-onnx-c-api 动态库".to_string())?;
    let ext = LoadedSpeakerExtractor::load(&lib_path, model_path)?;
    let dim = ext.dim;
    drop(ext);
    Ok(dim)
}

#[cfg(test)]
mod gain_tests {
    use super::*;

    #[test]
    fn boost_quiet_voice_but_not_noise_or_loud_audio() {
        for level in [7_i16, 4800] {
            let pcm = level.to_le_bytes().repeat(16000);
            assert_eq!(normalized_samples(&pcm), pcm16_le_to_f32(&pcm));
        }
        let quiet = 164_i16.to_le_bytes().repeat(16000);
        let x = normalized_samples(&quiet);
        assert!((0.045..0.085).contains(&x[0]));
        let mut peak = quiet;
        peak.extend(16384_i16.to_le_bytes());
        assert!(normalized_samples(&peak).iter().all(|x| x.abs() <= 0.901));
    }
}
