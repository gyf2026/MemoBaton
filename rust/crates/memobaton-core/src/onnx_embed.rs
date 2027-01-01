//! Minimal local ONNX Runtime text embedding engine via `libloading`.
//!
//! Zero hard link dependency and zero extra Cargo dependencies: resolves
//! `libonnxruntime.{dylib,so,dll}` (e.g. bundled alongside `libsherpa-onnx-c-api`)
//! dynamically at runtime using the ABI-verified `ORT_API_VERSION = 17` C API table
//! from official `onnxruntime` v1.17.1 `onnxruntime_c_api.h`.
//!
//! Verified `OrtApi` field offsets (64-bit, `sizeof(void*) == 8`, clang probe
//! against `microsoft/onnxruntime` tag `v1.17.1`):
//! - `OrtApiBase.GetApi`: offset 0 (idx 0)
//! - `OrtApiBase.GetVersionString`: offset 8 (idx 1)
//! - `OrtApi.GetErrorMessage`: offset 16 (idx 2)
//! - `OrtApi.CreateEnv`: offset 24 (idx 3)
//! - `OrtApi.CreateSession`: offset 56 (idx 7)
//! - `OrtApi.Run`: offset 72 (idx 9)
//! - `OrtApi.CreateSessionOptions`: offset 80 (idx 10)
//! - `OrtApi.SetIntraOpNumThreads`: offset 192 (idx 24)
//! - `OrtApi.SessionGetInputCount`: offset 240 (idx 30)
//! - `OrtApi.SessionGetOutputCount`: offset 248 (idx 31)
//! - `OrtApi.SessionGetInputName`: offset 288 (idx 36)
//! - `OrtApi.SessionGetOutputName`: offset 296 (idx 37)
//! - `OrtApi.CreateTensorWithDataAsOrtValue`: offset 392 (idx 49)
//! - `OrtApi.GetTensorMutableData`: offset 408 (idx 51)
//! - `OrtApi.GetTensorElementType`: offset 480 (idx 60)
//! - `OrtApi.GetDimensionsCount`: offset 488 (idx 61)
//! - `OrtApi.GetDimensions`: offset 496 (idx 62)
//! - `OrtApi.GetTensorTypeAndShape`: offset 520 (idx 65)
//! - `OrtApi.CreateCpuMemoryInfo`: offset 552 (idx 69)
//! - `OrtApi.AllocatorFree`: offset 608 (idx 76)
//! - `OrtApi.GetAllocatorWithDefaultOptions`: offset 624 (idx 78)
//! - `OrtApi.ReleaseEnv`: offset 736 (idx 92)
//! - `OrtApi.ReleaseStatus`: offset 744 (idx 93)
//! - `OrtApi.ReleaseMemoryInfo`: offset 752 (idx 94)
//! - `OrtApi.ReleaseSession`: offset 760 (idx 95)
//! - `OrtApi.ReleaseValue`: offset 768 (idx 96)
//! - `OrtApi.ReleaseTensorTypeAndShapeInfo`: offset 792 (idx 99)
//! - `OrtApi.ReleaseSessionOptions`: offset 800 (idx 100)

use crate::sherpa::find_sherpa_library;
use libloading::{Library, Symbol};
use std::collections::HashMap;
use std::env;
use std::ffi::{c_char, c_void, CStr, CString};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const ORT_API_VERSION: u32 = 17;
const ORT_LOGGING_LEVEL_WARNING: i32 = 2;
const ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT: i32 = 1;
const ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64: i32 = 7;
const ORT_ARENA_ALLOCATOR: i32 = 1;
const ORT_MEM_TYPE_DEFAULT: i32 = 0;

const MAX_SEQ_LEN: usize = 256;
const MAX_WORD_CHARS: usize = 100;
const MAX_BATCH_SIZE: usize = 32;
const DEFAULT_INTRA_OP_THREADS: i32 = 2;

pub(crate) const ORT_LIB_NAME: &str = if cfg!(target_os = "macos") {
    "libonnxruntime.dylib"
} else if cfg!(target_os = "windows") {
    "onnxruntime.dll"
} else {
    "libonnxruntime.so"
};

const MODEL_CANDIDATES: &[&str] = &["model_quantized.onnx", "model_optimized.onnx", "model.onnx"];
const PREFERRED_OUTPUT_NAMES: &[&str] = &[
    "last_hidden_state",
    "sentence_embedding",
    "pooler_output",
    "token_embeddings",
];

// `OrtApi` slot indices verified via clang against ORT v1.17.1 `onnxruntime_c_api.h`.
const IDX_GET_ERROR_MESSAGE: usize = 2;
const IDX_CREATE_ENV: usize = 3;
const IDX_CREATE_SESSION: usize = 7;
const IDX_RUN: usize = 9;
const IDX_CREATE_SESSION_OPTIONS: usize = 10;
const IDX_SET_INTRA_OP_NUM_THREADS: usize = 24;
const IDX_SESSION_GET_INPUT_COUNT: usize = 30;
const IDX_SESSION_GET_OUTPUT_COUNT: usize = 31;
const IDX_SESSION_GET_INPUT_NAME: usize = 36;
const IDX_SESSION_GET_OUTPUT_NAME: usize = 37;
const IDX_CREATE_TENSOR_WITH_DATA_AS_ORT_VALUE: usize = 49;
const IDX_GET_TENSOR_MUTABLE_DATA: usize = 51;
const IDX_GET_TENSOR_ELEMENT_TYPE: usize = 60;
const IDX_GET_DIMENSIONS_COUNT: usize = 61;
const IDX_GET_DIMENSIONS: usize = 62;
const IDX_GET_TENSOR_TYPE_AND_SHAPE: usize = 65;
const IDX_CREATE_CPU_MEMORY_INFO: usize = 69;
const IDX_ALLOCATOR_FREE: usize = 76;
const IDX_GET_ALLOCATOR_WITH_DEFAULT_OPTIONS: usize = 78;
const IDX_RELEASE_ENV: usize = 92;
const IDX_RELEASE_STATUS: usize = 93;
const IDX_RELEASE_MEMORY_INFO: usize = 94;
const IDX_RELEASE_SESSION: usize = 95;
const IDX_RELEASE_VALUE: usize = 96;
const IDX_RELEASE_TENSOR_TYPE_AND_SHAPE_INFO: usize = 99;
const IDX_RELEASE_SESSION_OPTIONS: usize = 100;

#[cfg(windows)]
type OrtChar = u16;
#[cfg(not(windows))]
type OrtChar = c_char;

#[repr(C)]
struct OrtApiBase {
    get_api: unsafe extern "system" fn(version: u32) -> *const *const c_void,
    get_version_string: unsafe extern "system" fn() -> *const c_char,
}

type FnGetErrorMessage = unsafe extern "system" fn(status: *const c_void) -> *const c_char;
type FnCreateEnv =
    unsafe extern "system" fn(level: i32, logid: *const c_char, out: *mut *mut c_void) -> *mut c_void;
type FnCreateSession = unsafe extern "system" fn(
    env: *const c_void,
    model_path: *const OrtChar,
    options: *const c_void,
    out: *mut *mut c_void,
) -> *mut c_void;
type FnRun = unsafe extern "system" fn(
    session: *mut c_void,
    run_options: *const c_void,
    input_names: *const *const c_char,
    inputs: *const *const c_void,
    input_len: usize,
    output_names: *const *const c_char,
    output_names_len: usize,
    outputs: *mut *mut c_void,
) -> *mut c_void;
type FnCreateSessionOptions = unsafe extern "system" fn(out: *mut *mut c_void) -> *mut c_void;
type FnSetIntraOpNumThreads =
    unsafe extern "system" fn(options: *mut c_void, intra_op_num_threads: i32) -> *mut c_void;
type FnSessionGetCount =
    unsafe extern "system" fn(session: *const c_void, out: *mut usize) -> *mut c_void;
type FnSessionGetName = unsafe extern "system" fn(
    session: *const c_void,
    index: usize,
    allocator: *mut c_void,
    value: *mut *mut c_char,
) -> *mut c_void;
type FnCreateTensorWithDataAsOrtValue = unsafe extern "system" fn(
    info: *const c_void,
    p_data: *mut c_void,
    p_data_len: usize,
    shape: *const i64,
    shape_len: usize,
    elem_type: i32,
    out: *mut *mut c_void,
) -> *mut c_void;
type FnGetTensorMutableData =
    unsafe extern "system" fn(value: *mut c_void, out: *mut *mut c_void) -> *mut c_void;
type FnGetTensorElementType =
    unsafe extern "system" fn(info: *const c_void, out: *mut i32) -> *mut c_void;
type FnGetDimensionsCount =
    unsafe extern "system" fn(info: *const c_void, out: *mut usize) -> *mut c_void;
type FnGetDimensions = unsafe extern "system" fn(
    info: *const c_void,
    dim_values: *mut i64,
    dim_values_length: usize,
) -> *mut c_void;
type FnGetTensorTypeAndShape =
    unsafe extern "system" fn(value: *const c_void, out: *mut *mut c_void) -> *mut c_void;
type FnCreateCpuMemoryInfo = unsafe extern "system" fn(
    alloc_type: i32,
    mem_type: i32,
    out: *mut *mut c_void,
) -> *mut c_void;
type FnAllocatorFree =
    unsafe extern "system" fn(ort_allocator: *mut c_void, p: *mut c_void) -> *mut c_void;
type FnGetAllocatorWithDefaultOptions =
    unsafe extern "system" fn(out: *mut *mut c_void) -> *mut c_void;
type FnRelease = unsafe extern "system" fn(ptr: *mut c_void);

#[derive(Clone, Copy)]
struct OrtApiTable {
    get_error_message: FnGetErrorMessage,
    create_env: FnCreateEnv,
    create_session: FnCreateSession,
    run: FnRun,
    create_session_options: FnCreateSessionOptions,
    set_intra_op_num_threads: FnSetIntraOpNumThreads,
    session_get_input_count: FnSessionGetCount,
    session_get_output_count: FnSessionGetCount,
    session_get_input_name: FnSessionGetName,
    session_get_output_name: FnSessionGetName,
    create_tensor_with_data_as_ort_value: FnCreateTensorWithDataAsOrtValue,
    get_tensor_mutable_data: FnGetTensorMutableData,
    get_tensor_element_type: FnGetTensorElementType,
    get_dimensions_count: FnGetDimensionsCount,
    get_dimensions: FnGetDimensions,
    get_tensor_type_and_shape: FnGetTensorTypeAndShape,
    create_cpu_memory_info: FnCreateCpuMemoryInfo,
    allocator_free: FnAllocatorFree,
    get_allocator_with_default_options: FnGetAllocatorWithDefaultOptions,
    release_env: FnRelease,
    release_status: FnRelease,
    release_memory_info: FnRelease,
    release_session: FnRelease,
    release_value: FnRelease,
    release_tensor_type_and_shape_info: FnRelease,
    release_session_options: FnRelease,
}

impl OrtApiTable {
    unsafe fn from_raw(table: *const *const c_void) -> Result<Self, String> {
        if table.is_null() {
            return Err("ONNX Runtime returned null OrtApi table".into());
        }

        unsafe fn load_fn<T: Copy>(
            table: *const *const c_void,
            idx: usize,
            name: &str,
        ) -> Result<T, String> {
            let ptr = *table.add(idx);
            if ptr.is_null() {
                return Err(format!("ONNX Runtime OrtApi slot {idx} ({name}) is null"));
            }
            Ok(std::mem::transmute_copy(&ptr))
        }

        Ok(Self {
            get_error_message: load_fn(table, IDX_GET_ERROR_MESSAGE, "GetErrorMessage")?,
            create_env: load_fn(table, IDX_CREATE_ENV, "CreateEnv")?,
            create_session: load_fn(table, IDX_CREATE_SESSION, "CreateSession")?,
            run: load_fn(table, IDX_RUN, "Run")?,
            create_session_options: load_fn(
                table,
                IDX_CREATE_SESSION_OPTIONS,
                "CreateSessionOptions",
            )?,
            set_intra_op_num_threads: load_fn(
                table,
                IDX_SET_INTRA_OP_NUM_THREADS,
                "SetIntraOpNumThreads",
            )?,
            session_get_input_count: load_fn(
                table,
                IDX_SESSION_GET_INPUT_COUNT,
                "SessionGetInputCount",
            )?,
            session_get_output_count: load_fn(
                table,
                IDX_SESSION_GET_OUTPUT_COUNT,
                "SessionGetOutputCount",
            )?,
            session_get_input_name: load_fn(
                table,
                IDX_SESSION_GET_INPUT_NAME,
                "SessionGetInputName",
            )?,
            session_get_output_name: load_fn(
                table,
                IDX_SESSION_GET_OUTPUT_NAME,
                "SessionGetOutputName",
            )?,
            create_tensor_with_data_as_ort_value: load_fn(
                table,
                IDX_CREATE_TENSOR_WITH_DATA_AS_ORT_VALUE,
                "CreateTensorWithDataAsOrtValue",
            )?,
            get_tensor_mutable_data: load_fn(
                table,
                IDX_GET_TENSOR_MUTABLE_DATA,
                "GetTensorMutableData",
            )?,
            get_tensor_element_type: load_fn(
                table,
                IDX_GET_TENSOR_ELEMENT_TYPE,
                "GetTensorElementType",
            )?,
            get_dimensions_count: load_fn(
                table,
                IDX_GET_DIMENSIONS_COUNT,
                "GetDimensionsCount",
            )?,
            get_dimensions: load_fn(table, IDX_GET_DIMENSIONS, "GetDimensions")?,
            get_tensor_type_and_shape: load_fn(
                table,
                IDX_GET_TENSOR_TYPE_AND_SHAPE,
                "GetTensorTypeAndShape",
            )?,
            create_cpu_memory_info: load_fn(
                table,
                IDX_CREATE_CPU_MEMORY_INFO,
                "CreateCpuMemoryInfo",
            )?,
            allocator_free: load_fn(table, IDX_ALLOCATOR_FREE, "AllocatorFree")?,
            get_allocator_with_default_options: load_fn(
                table,
                IDX_GET_ALLOCATOR_WITH_DEFAULT_OPTIONS,
                "GetAllocatorWithDefaultOptions",
            )?,
            release_env: load_fn(table, IDX_RELEASE_ENV, "ReleaseEnv")?,
            release_status: load_fn(table, IDX_RELEASE_STATUS, "ReleaseStatus")?,
            release_memory_info: load_fn(table, IDX_RELEASE_MEMORY_INFO, "ReleaseMemoryInfo")?,
            release_session: load_fn(table, IDX_RELEASE_SESSION, "ReleaseSession")?,
            release_value: load_fn(table, IDX_RELEASE_VALUE, "ReleaseValue")?,
            release_tensor_type_and_shape_info: load_fn(
                table,
                IDX_RELEASE_TENSOR_TYPE_AND_SHAPE_INFO,
                "ReleaseTensorTypeAndShapeInfo",
            )?,
            release_session_options: load_fn(
                table,
                IDX_RELEASE_SESSION_OPTIONS,
                "ReleaseSessionOptions",
            )?,
        })
    }

    fn check_status(&self, status: *mut c_void, context: &str) -> Result<(), String> {
        if status.is_null() {
            return Ok(());
        }
        unsafe {
            let msg_ptr = (self.get_error_message)(status);
            let msg = if msg_ptr.is_null() {
                "unknown ONNX Runtime error".to_string()
            } else {
                CStr::from_ptr(msg_ptr).to_string_lossy().into_owned()
            };
            (self.release_status)(status);
            Err(format!("ONNX Runtime {context}: {msg}"))
        }
    }
}

struct OrtValueGuard<'a> {
    api: &'a OrtApiTable,
    ptr: *mut c_void,
}

impl Drop for OrtValueGuard<'_> {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { (self.api.release_value)(self.ptr) };
        }
    }
}

struct ShapeInfoGuard<'a> {
    api: &'a OrtApiTable,
    ptr: *mut c_void,
}

impl Drop for ShapeInfoGuard<'_> {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { (self.api.release_tensor_type_and_shape_info)(self.ptr) };
        }
    }
}

pub(crate) struct OrtSession {
    api: OrtApiTable,
    env: *mut c_void,
    memory_info: *mut c_void,
    session: *mut c_void,
    input_names: Vec<CString>,
    output_name: CString,
    // Keep the loaded shared library alive until after Drop releases ORT handles.
    _lib: Library,
}

unsafe impl Send for OrtSession {}
unsafe impl Sync for OrtSession {}

impl Drop for OrtSession {
    fn drop(&mut self) {
        unsafe {
            if !self.session.is_null() {
                (self.api.release_session)(self.session);
            }
            if !self.memory_info.is_null() {
                (self.api.release_memory_info)(self.memory_info);
            }
            if !self.env.is_null() {
                (self.api.release_env)(self.env);
            }
        }
    }
}

impl OrtSession {
    pub(crate) fn open(model_path: &Path, ort_lib_path: &Path) -> Result<Self, String> {
        let lib = unsafe { Library::new(ort_lib_path) }.map_err(|e| {
            format!(
                "missing_dependency: failed to load {}: {e}",
                ort_lib_path.display()
            )
        })?;

        let get_api_base: Symbol<'_, unsafe extern "system" fn() -> *const OrtApiBase> = unsafe {
            lib.get(b"OrtGetApiBase\0")
        }
        .map_err(|e| format!("missing_dependency: OrtGetApiBase symbol missing: {e}"))?;

        let base_ptr = unsafe { get_api_base() };
        if base_ptr.is_null() {
            return Err("ONNX Runtime OrtGetApiBase returned null".into());
        }
        let base = unsafe { &*base_ptr };
        let version = unsafe {
            let v = (base.get_version_string)();
            if v.is_null() {
                "unknown".to_string()
            } else {
                CStr::from_ptr(v).to_string_lossy().into_owned()
            }
        };
        let api_ptr = unsafe { (base.get_api)(ORT_API_VERSION) };
        if api_ptr.is_null() {
            return Err(format!(
                "ONNX Runtime {version} does not support required ORT_API_VERSION={ORT_API_VERSION}"
            ));
        }
        let api = unsafe { OrtApiTable::from_raw(api_ptr)? };

        let mut env: *mut c_void = std::ptr::null_mut();
        let log_id = CString::new("memobaton").unwrap();
        let status = unsafe { (api.create_env)(ORT_LOGGING_LEVEL_WARNING, log_id.as_ptr(), &mut env) };
        api.check_status(status, "CreateEnv")?;
        if env.is_null() {
            return Err("ONNX Runtime CreateEnv returned null handle".into());
        }

        let mut options: *mut c_void = std::ptr::null_mut();
        let status = unsafe { (api.create_session_options)(&mut options) };
        if let Err(e) = api.check_status(status, "CreateSessionOptions") {
            unsafe { (api.release_env)(env) };
            return Err(e);
        }
        let status = unsafe { (api.set_intra_op_num_threads)(options, DEFAULT_INTRA_OP_THREADS) };
        if let Err(e) = api.check_status(status, "SetIntraOpNumThreads") {
            unsafe {
                (api.release_session_options)(options);
                (api.release_env)(env);
            }
            return Err(e);
        }

        let mut session: *mut c_void = std::ptr::null_mut();
        let create_res = create_session_with_path(&api, env, model_path, options, &mut session);
        unsafe { (api.release_session_options)(options) };
        if let Err(e) = create_res {
            unsafe { (api.release_env)(env) };
            return Err(e);
        }
        if session.is_null() {
            unsafe { (api.release_env)(env) };
            return Err("ONNX Runtime CreateSession returned null handle".into());
        }

        let mut memory_info: *mut c_void = std::ptr::null_mut();
        let status = unsafe {
            (api.create_cpu_memory_info)(ORT_ARENA_ALLOCATOR, ORT_MEM_TYPE_DEFAULT, &mut memory_info)
        };
        if let Err(e) = api.check_status(status, "CreateCpuMemoryInfo") {
            unsafe {
                (api.release_session)(session);
                (api.release_env)(env);
            }
            return Err(e);
        }

        let io_res = inspect_session_io(&api, session);
        let (input_names, output_name) = match io_res {
            Ok(pair) => pair,
            Err(e) => {
                unsafe {
                    (api.release_memory_info)(memory_info);
                    (api.release_session)(session);
                    (api.release_env)(env);
                }
                return Err(e);
            }
        };

        Ok(Self { api, env, memory_info, session, input_names, output_name, _lib: lib })
    }

    fn run_f32(
        &self, input_name_ptrs: &[*const c_char], input_val_ptrs: &[*const c_void],
    ) -> Result<(OrtValueGuard<'_>, Vec<i64>, *const f32), String> {
        let output_name_ptrs = [self.output_name.as_ptr()];
        let mut output_ptrs: [*mut c_void; 1] = [std::ptr::null_mut()];
        let status = unsafe {
            (self.api.run)(
                self.session,
                std::ptr::null(),
                input_name_ptrs.as_ptr(),
                input_val_ptrs.as_ptr(),
                input_val_ptrs.len(),
                output_name_ptrs.as_ptr(),
                output_name_ptrs.len(),
                output_ptrs.as_mut_ptr(),
            )
        };
        self.api.check_status(status, "Run")?;

        let output_guard = OrtValueGuard {
            api: &self.api,
            ptr: output_ptrs[0],
        };
        if output_guard.ptr.is_null() {
            return Err("ONNX Runtime Run returned null output tensor".into());
        }

        let mut info_ptr: *mut c_void = std::ptr::null_mut();
        let status = unsafe { (self.api.get_tensor_type_and_shape)(output_guard.ptr, &mut info_ptr) };
        self.api.check_status(status, "GetTensorTypeAndShape")?;
        let info_guard = ShapeInfoGuard {
            api: &self.api,
            ptr: info_ptr,
        };

        let mut elem_type: i32 = 0;
        let status = unsafe { (self.api.get_tensor_element_type)(info_guard.ptr, &mut elem_type) };
        self.api.check_status(status, "GetTensorElementType")?;
        if elem_type != ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT {
            return Err(format!(
                "unsupported ONNX output element type: {elem_type} (expected float32={ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT})"
            ));
        }

        let mut dims_count: usize = 0;
        let status = unsafe { (self.api.get_dimensions_count)(info_guard.ptr, &mut dims_count) };
        self.api.check_status(status, "GetDimensionsCount")?;
        if dims_count != 2 && dims_count != 3 {
            return Err(format!(
                "unsupported ONNX output rank: {dims_count} (expected 2 or 3)"
            ));
        }
        let mut dims = vec![0i64; dims_count];
        let status =
            unsafe { (self.api.get_dimensions)(info_guard.ptr, dims.as_mut_ptr(), dims_count) };
        self.api.check_status(status, "GetDimensions")?;

        let mut raw_data_ptr: *mut c_void = std::ptr::null_mut();
        let status = unsafe { (self.api.get_tensor_mutable_data)(output_guard.ptr, &mut raw_data_ptr) };
        self.api.check_status(status, "GetTensorMutableData")?;
        if raw_data_ptr.is_null() {
            return Err("ONNX Runtime GetTensorMutableData returned null".into());
        }

        Ok((output_guard, dims, raw_data_ptr.cast()))
    }

    /// One mono float waveform in, one frame-by-class score matrix out.
    pub(crate) fn frame_scores<const N: usize>(
        &self, samples: &mut [f32], frames: usize,
    ) -> Result<Vec<[f32; N]>, String> {
        let [input] = self.input_names.as_slice() else {
            return Err("segmentation requires a single waveform".into());
        };
        let shape = [1_i64, 1, samples.len() as i64];
        let mut tensor = OrtValueGuard { api: &self.api, ptr: std::ptr::null_mut() };
        let status = unsafe {
            (self.api.create_tensor_with_data_as_ort_value)(
                self.memory_info, samples.as_mut_ptr().cast(), std::mem::size_of_val(samples),
                shape.as_ptr(), shape.len(), ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT, &mut tensor.ptr,
            )
        };
        self.api.check_status(status, "CreateWaveformTensor")?;
        let (_output, dims, data) = self.run_f32(&[input.as_ptr()], &[tensor.ptr])?;
        if dims != [1, frames as i64, N as i64] {
            return Err(format!("unexpected segmentation scores shape {dims:?}"));
        }
        // The checked shape and float type guarantee a contiguous matrix.
        Ok(unsafe { std::slice::from_raw_parts(data.cast::<[f32; N]>(), frames) }.to_vec())
    }
}

struct LoadedOrtSession {
    runtime: OrtSession,
    uses_cls_pooling: bool,
    tokenizer: WordPieceTokenizer,
}

impl LoadedOrtSession {
    fn load(
        model_path: &Path,
        vocab_path: &Path,
        model_name: &str,
        ort_lib_path: &Path,
    ) -> Result<Self, String> {
        if !is_onnx_embedder_compatible(model_path, vocab_path) {
            return Err(format!(
                "missing_dependency: semantic model or vocab missing/empty ({}, {})",
                model_path.display(),
                vocab_path.display()
            ));
        }

        let tokenizer = WordPieceTokenizer::from_file(vocab_path)?;

        Ok(Self {
            runtime: OrtSession::open(model_path, ort_lib_path)?,
            uses_cls_pooling: model_name.to_ascii_lowercase().contains("bge"),
            tokenizer,
        })
    }

    fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, String> {
        let batch = texts.len();
        if batch == 0 {
            return Ok(Vec::new());
        }

        let encoded = self.tokenizer.encode_batch(texts);
        let seq_len = encoded.seq_len;
        let shape = [batch as i64, seq_len as i64];

        // Keep backing Vecs alive until Run finishes and input OrtValue guards drop.
        let mut input_ids = encoded.input_ids;
        let mut attention_mask = encoded.attention_mask;
        let mut token_type_ids = encoded.token_type_ids;

        let mut input_guards: Vec<OrtValueGuard<'_>> = Vec::with_capacity(self.runtime.input_names.len());
        let mut input_name_ptrs: Vec<*const c_char> = Vec::with_capacity(self.runtime.input_names.len());
        let mut input_val_ptrs: Vec<*const c_void> = Vec::with_capacity(self.runtime.input_names.len());

        for name in &self.runtime.input_names {
            let data_buf = match name.to_str().unwrap_or("") {
                "input_ids" => &mut input_ids,
                "attention_mask" => &mut attention_mask,
                "token_type_ids" => &mut token_type_ids,
                other => {
                    return Err(format!("unsupported ONNX semantic model input tensor: {other}"));
                }
            };
            let byte_len = data_buf.len() * std::mem::size_of::<i64>();
            let mut tensor_ptr: *mut c_void = std::ptr::null_mut();
            let status = unsafe {
                (self.runtime.api.create_tensor_with_data_as_ort_value)(
                    self.runtime.memory_info,
                    data_buf.as_mut_ptr() as *mut c_void,
                    byte_len,
                    shape.as_ptr(),
                    shape.len(),
                    ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64,
                    &mut tensor_ptr,
                )
            };
            self.runtime.api
                .check_status(status, "CreateTensorWithDataAsOrtValue")?;
            input_name_ptrs.push(name.as_ptr());
            input_val_ptrs.push(tensor_ptr as *const c_void);
            input_guards.push(OrtValueGuard {
                api: &self.runtime.api,
                ptr: tensor_ptr,
            });
        }

        let (output_guard, dims, raw_data_ptr) = self.runtime.run_f32(&input_name_ptrs, &input_val_ptrs)?;
        let dims_count = dims.len();
        let out_batch = dims[0];
        if out_batch != batch as i64 {
            return Err(format!(
                "ONNX output batch mismatch: expected {batch}, got {out_batch}"
            ));
        }

        let vectors = if dims_count == 2 {
            let dim = usize::try_from(dims[1])
                .map_err(|_| format!("invalid embedding dim: {}", dims[1]))?;
            if dim == 0 {
                return Err("ONNX output embedding dimension is 0".into());
            }
            let total = batch
                .checked_mul(dim)
                .ok_or_else(|| "ONNX output size overflow".to_string())?;
            let data = unsafe { std::slice::from_raw_parts(raw_data_ptr as *const f32, total) };
            let mut out = Vec::with_capacity(batch);
            for b in 0..batch {
                let row = data[b * dim..(b + 1) * dim].to_vec();
                out.push(l2_normalize(row, b)?);
            }
            out
        } else {
            let out_seq = usize::try_from(dims[1])
                .map_err(|_| format!("invalid output seq_len: {}", dims[1]))?;
            let dim = usize::try_from(dims[2])
                .map_err(|_| format!("invalid embedding dim: {}", dims[2]))?;
            if out_seq == 0 || dim == 0 {
                return Err(format!("invalid ONNX 3D output shape: {dims:?}"));
            }
            let total = batch
                .checked_mul(out_seq)
                .and_then(|v| v.checked_mul(dim))
                .ok_or_else(|| "ONNX output size overflow".to_string())?;
            let data = unsafe { std::slice::from_raw_parts(raw_data_ptr as *const f32, total) };

            let mut out = Vec::with_capacity(batch);
            for b in 0..batch {
                let base = b * out_seq * dim;
                let pooled = if self.uses_cls_pooling {
                    data[base..base + dim].to_vec()
                } else {
                    let mask_len = out_seq.min(seq_len);
                    let mut sum = vec![0.0f64; dim];
                    let mut count = 0.0f64;
                    for t in 0..mask_len {
                        if attention_mask[b * seq_len + t] > 0 {
                            let row = &data[base + t * dim..base + (t + 1) * dim];
                            for (dst, &src) in sum.iter_mut().zip(row.iter()) {
                                *dst += src as f64;
                            }
                            count += 1.0;
                        }
                    }
                    let denom = if count > 0.0 { count } else { 1.0 };
                    sum.into_iter().map(|v| (v / denom) as f32).collect()
                };
                out.push(l2_normalize(pooled, b)?);
            }
            out
        };

        drop(output_guard);
        drop(input_guards);
        Ok(vectors)
    }
}

#[cfg(windows)]
fn create_session_with_path(
    api: &OrtApiTable,
    env: *mut c_void,
    model_path: &Path,
    options: *const c_void,
    out: &mut *mut c_void,
) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = model_path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let status = unsafe { (api.create_session)(env, wide.as_ptr(), options, out) };
    api.check_status(status, "CreateSession")
}

#[cfg(not(windows))]
fn create_session_with_path(
    api: &OrtApiTable,
    env: *mut c_void,
    model_path: &Path,
    options: *const c_void,
    out: &mut *mut c_void,
) -> Result<(), String> {
    let c_path = CString::new(model_path.as_os_str().to_string_lossy().as_bytes())
        .map_err(|_| "invalid ONNX model path containing NUL byte".to_string())?;
    let status = unsafe { (api.create_session)(env, c_path.as_ptr(), options, out) };
    api.check_status(status, "CreateSession")
}

fn inspect_session_io(api: &OrtApiTable, session: *const c_void) -> Result<(Vec<CString>, CString), String> {
    let mut allocator: *mut c_void = std::ptr::null_mut();
    let status = unsafe { (api.get_allocator_with_default_options)(&mut allocator) };
    api.check_status(status, "GetAllocatorWithDefaultOptions")?;
    if allocator.is_null() {
        return Err("ONNX Runtime returned null default allocator".into());
    }

    let mut input_count: usize = 0;
    let status = unsafe { (api.session_get_input_count)(session, &mut input_count) };
    api.check_status(status, "SessionGetInputCount")?;
    if input_count == 0 {
        return Err("ONNX semantic model has zero inputs".into());
    }

    let mut input_names = Vec::with_capacity(input_count);
    for i in 0..input_count {
        let mut name_ptr: *mut c_char = std::ptr::null_mut();
        let status = unsafe { (api.session_get_input_name)(session, i, allocator, &mut name_ptr) };
        api.check_status(status, "SessionGetInputName")?;
        if name_ptr.is_null() {
            return Err(format!("ONNX input name at index {i} is null"));
        }
        let name = unsafe { CStr::from_ptr(name_ptr).to_owned() };
        let free_status = unsafe { (api.allocator_free)(allocator, name_ptr as *mut c_void) };
        api.check_status(free_status, "AllocatorFree")?;
        input_names.push(name);
    }

    let mut output_count: usize = 0;
    let status = unsafe { (api.session_get_output_count)(session, &mut output_count) };
    api.check_status(status, "SessionGetOutputCount")?;
    if output_count == 0 {
        return Err("ONNX semantic model has zero outputs".into());
    }

    let mut output_names = Vec::with_capacity(output_count);
    for i in 0..output_count {
        let mut name_ptr: *mut c_char = std::ptr::null_mut();
        let status = unsafe { (api.session_get_output_name)(session, i, allocator, &mut name_ptr) };
        api.check_status(status, "SessionGetOutputName")?;
        if name_ptr.is_null() {
            return Err(format!("ONNX output name at index {i} is null"));
        }
        let name = unsafe { CStr::from_ptr(name_ptr).to_owned() };
        let free_status = unsafe { (api.allocator_free)(allocator, name_ptr as *mut c_void) };
        api.check_status(free_status, "AllocatorFree")?;
        output_names.push(name);
    }

    let selected_output = PREFERRED_OUTPUT_NAMES
        .iter()
        .find_map(|preferred| {
            output_names
                .iter()
                .find(|candidate| candidate.to_str().ok() == Some(*preferred))
                .cloned()
        })
        .unwrap_or_else(|| output_names[0].clone());

    Ok((input_names, selected_output))
}

fn l2_normalize(mut vec: Vec<f32>, row_idx: usize) -> Result<Vec<f32>, String> {
    if vec.is_empty() {
        return Err(format!("empty embedding vector (row {row_idx})"));
    }
    let mut sq_sum = 0.0f64;
    for &v in &vec {
        if !v.is_finite() {
            return Err(format!("embedding contains NaN/Inf (row {row_idx})"));
        }
        sq_sum += (v as f64) * (v as f64);
    }
    if !sq_sum.is_finite() || sq_sum <= 0.0 {
        return Err(format!("embedding has zero norm (row {row_idx})"));
    }
    let inv = 1.0 / sq_sum.sqrt();
    for v in &mut vec {
        *v = ((*v as f64) * inv) as f32;
    }
    Ok(vec)
}

// ---------------------------------------------------------------------------
// Pure-Rust BERT WordPiece tokenizer
// ---------------------------------------------------------------------------

struct EncodedBatch {
    input_ids: Vec<i64>,
    attention_mask: Vec<i64>,
    token_type_ids: Vec<i64>,
    seq_len: usize,
}

struct WordPieceTokenizer {
    vocab: HashMap<String, i64>,
    cls_id: i64,
    sep_id: i64,
    unk_id: i64,
    pad_id: i64,
    max_seq_len: usize,
}

impl WordPieceTokenizer {
    fn from_file(vocab_path: &Path) -> Result<Self, String> {
        let content = std::fs::read_to_string(vocab_path)
            .map_err(|e| format!("failed to read vocab {}: {e}", vocab_path.display()))?;
        Ok(Self::from_vocab_str(&content))
    }

    fn from_vocab_str(content: &str) -> Self {
        let mut vocab = HashMap::new();
        for (idx, line) in content.lines().enumerate() {
            let token = line.trim_end_matches('\r');
            if !token.is_empty() {
                vocab.entry(token.to_string()).or_insert(idx as i64);
            }
        }
        let cls_id = vocab.get("[CLS]").copied().unwrap_or(101);
        let sep_id = vocab.get("[SEP]").copied().unwrap_or(102);
        let unk_id = vocab.get("[UNK]").copied().unwrap_or(100);
        let pad_id = vocab.get("[PAD]").copied().unwrap_or(0);
        Self {
            vocab,
            cls_id,
            sep_id,
            unk_id,
            pad_id,
            max_seq_len: MAX_SEQ_LEN,
        }
    }

    fn encode_single(&self, text: &str) -> Vec<i64> {
        let mut ids = Vec::with_capacity(32);
        ids.push(self.cls_id);
        let max_content = self.max_seq_len.saturating_sub(2);

        for word in basic_tokenize(text) {
            if ids.len() - 1 >= max_content {
                break;
            }
            let subwords = self.wordpiece_word(&word);
            for id in subwords {
                if ids.len() - 1 >= max_content {
                    break;
                }
                ids.push(id);
            }
        }
        ids.push(self.sep_id);
        ids
    }

    fn wordpiece_word(&self, word: &str) -> Vec<i64> {
        if word.chars().count() > MAX_WORD_CHARS {
            return vec![self.unk_id];
        }
        let chars: Vec<char> = word.chars().collect();
        let mut out = Vec::new();
        let mut start = 0usize;
        let mut buf = String::with_capacity(word.len() + 2);

        while start < chars.len() {
            let mut end = chars.len();
            let mut matched = None;
            while end > start {
                buf.clear();
                if start > 0 {
                    buf.push_str("##");
                }
                for &ch in &chars[start..end] {
                    buf.push(ch);
                }
                if let Some(&id) = self.vocab.get(&buf) {
                    matched = Some(id);
                    break;
                }
                end -= 1;
            }
            if let Some(id) = matched {
                out.push(id);
                start = end;
            } else {
                return vec![self.unk_id];
            }
        }
        out
    }

    fn encode_batch(&self, texts: &[String]) -> EncodedBatch {
        let encoded_rows: Vec<Vec<i64>> = texts.iter().map(|t| self.encode_single(t)).collect();
        let seq_len = encoded_rows
            .iter()
            .map(|r| r.len())
            .max()
            .unwrap_or(2)
            .clamp(2, self.max_seq_len);
        let batch = encoded_rows.len();

        let mut input_ids = vec![self.pad_id; batch * seq_len];
        let mut attention_mask = vec![0i64; batch * seq_len];
        let token_type_ids = vec![0i64; batch * seq_len];

        for (b, row) in encoded_rows.iter().enumerate() {
            let base = b * seq_len;
            for (t, &id) in row.iter().enumerate().take(seq_len) {
                input_ids[base + t] = id;
                attention_mask[base + t] = 1;
            }
        }

        EncodedBatch {
            input_ids,
            attention_mask,
            token_type_ids,
            seq_len,
        }
    }
}

fn basic_tokenize(text: &str) -> Vec<String> {
    let mut spaced = String::with_capacity(text.len() + 16);
    for raw in text.chars() {
        if raw == '\0' || raw == '\u{FFFD}' {
            continue;
        }
        if raw.is_whitespace() {
            spaced.push(' ');
            continue;
        }
        if raw.is_control() {
            continue;
        }
        if is_cjk_char(raw) || is_bert_punctuation(raw) {
            spaced.push(' ');
            for lc in raw.to_lowercase() {
                spaced.push(lc);
            }
            spaced.push(' ');
        } else {
            for lc in raw.to_lowercase() {
                spaced.push(lc);
            }
        }
    }
    spaced
        .split_whitespace()
        .map(|s| s.to_string())
        .collect()
}

fn is_cjk_char(c: char) -> bool {
    let cp = c as u32;
    matches!(
        cp,
        0x4E00..=0x9FFF
            | 0x3400..=0x4DBF
            | 0x20000..=0x2A6DF
            | 0x2A700..=0x2B73F
            | 0x2B740..=0x2B81F
            | 0x2B820..=0x2CEAF
            | 0xF900..=0xFAFF
            | 0x2F800..=0x2FA1F
    )
}

fn is_bert_punctuation(c: char) -> bool {
    let cp = c as u32;
    if matches!(cp, 33..=47 | 58..=64 | 91..=96 | 123..=126) {
        return true;
    }
    matches!(
        cp,
        0x2000..=0x206F // general punctuation
            | 0x3000..=0x303F // CJK symbols and punctuation
            | 0xFF00..=0xFF0F // fullwidth ASCII punctuation
            | 0xFF1A..=0xFF20
            | 0xFF3B..=0xFF40
            | 0xFF5B..=0xFF65
    )
}

// ---------------------------------------------------------------------------
// Public embedder & discovery helpers
// ---------------------------------------------------------------------------

/// Lazy-loading local ONNX Runtime text embedder backed by a BERT-style WordPiece
/// tokenizer (`vocab.txt`) and an `.onnx` encoder model (e.g. `bge-small-zh-v1.5`).
pub struct LocalOnnxEmbedder {
    model_path: PathBuf,
    vocab_path: PathBuf,
    model_name: String,
    ort_lib_path: PathBuf,
    session: Mutex<Option<Arc<LoadedOrtSession>>>,
}

impl LocalOnnxEmbedder {
    pub fn new(
        model_path: PathBuf,
        vocab_path: PathBuf,
        model_name: impl Into<String>,
        ort_lib_path: PathBuf,
    ) -> Self {
        Self {
            model_path,
            vocab_path,
            model_name: model_name.into(),
            ort_lib_path,
            session: Mutex::new(None),
        }
    }

    pub fn model_name(&self) -> &str {
        &self.model_name
    }

    pub fn model_path(&self) -> &Path {
        &self.model_path
    }

    pub fn vocab_path(&self) -> &Path {
        &self.vocab_path
    }

    pub fn ort_lib_path(&self) -> &Path {
        &self.ort_lib_path
    }

    pub fn is_loaded(&self) -> bool {
        self.session.lock().unwrap().is_some()
    }

    pub fn unload(&self) {
        *self.session.lock().unwrap() = None;
    }

    fn ensure_loaded(&self) -> Result<Arc<LoadedOrtSession>, String> {
        let mut guard = self.session.lock().unwrap();
        if let Some(ref s) = *guard {
            return Ok(Arc::clone(s));
        }
        let s = Arc::new(LoadedOrtSession::load(
            &self.model_path,
            &self.vocab_path,
            &self.model_name,
            &self.ort_lib_path,
        )?);
        *guard = Some(Arc::clone(&s));
        Ok(s)
    }

    pub fn embed_texts(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, String> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let session = self.ensure_loaded()?;
        let mut out = Vec::with_capacity(texts.len());
        for chunk in texts.chunks(MAX_BATCH_SIZE) {
            out.extend(session.embed_batch(chunk)?);
        }
        Ok(out)
    }
}

/// Trial-load an ONNX text embedding model and run a single inference probe to
/// confirm the runtime library, model weights, and vocabulary work end-to-end.
pub fn trial_load_onnx_embedder(
    ort_lib_path: &Path,
    model_path: &Path,
    vocab_path: &Path,
    model_name: &str,
) -> Result<usize, String> {
    let embedder = LocalOnnxEmbedder::new(
        model_path.to_path_buf(),
        vocab_path.to_path_buf(),
        model_name,
        ort_lib_path.to_path_buf(),
    );
    let vecs = embedder.embed_texts(&["测试".to_string()])?;
    embedder.unload();
    if vecs.len() != 1 || vecs[0].is_empty() || !vecs[0].iter().all(|v| v.is_finite()) {
        return Err("ONNX 语义模型试加载返回了无效向量".to_string());
    }
    Ok(vecs[0].len())
}

/// Returns true if both `model_path` and `vocab_path` exist as non-empty regular files.
pub fn is_onnx_embedder_compatible(model_path: &Path, vocab_path: &Path) -> bool {
    is_non_empty_file(model_path) && is_non_empty_file(vocab_path)
}

fn is_non_empty_file(path: &Path) -> bool {
    path.is_file() && path.metadata().map(|m| m.len() > 0).unwrap_or(false)
}

/// Discover a local `libonnxruntime.{dylib,so,dll}` shared library.
pub fn find_ort_library() -> Option<PathBuf> {
    if let Some(raw) = crate::env_var_os_compat("MEMOBATON_ORT_LIB_PATH", "MEMOPHIN_ORT_LIB_PATH") {
        let p = PathBuf::from(raw);
        if p.is_file() {
            return Some(p);
        }
        if p.is_dir() {
            let inside = p.join(ORT_LIB_NAME);
            if inside.is_file() {
                return Some(inside);
            }
        }
    }

    if let Some(sherpa) = find_sherpa_library() {
        if let Some(dir) = sherpa.parent() {
            let sibling = dir.join(ORT_LIB_NAME);
            if sibling.is_file() {
                return Some(sibling);
            }
        }
    }

    if let Some(dir) = crate::env_var_os_compat("MEMOBATON_SHERPA_LIB_DIR", "MEMOPHIN_SHERPA_LIB_DIR") {
        let inside = PathBuf::from(dir).join(ORT_LIB_NAME);
        if inside.is_file() {
            return Some(inside);
        }
    }

    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            let inside = dir.join(ORT_LIB_NAME);
            if inside.is_file() {
                return Some(inside);
            }
        }
    }

    for env_key in ["LD_LIBRARY_PATH", "DYLD_LIBRARY_PATH"] {
        if let Some(val) = env::var_os(env_key) {
            for dir in env::split_paths(&val) {
                let inside = dir.join(ORT_LIB_NAME);
                if inside.is_file() {
                    return Some(inside);
                }
            }
        }
    }

    None
}

/// Discover a local ONNX semantic embedding model directory containing an `.onnx`
/// model (`model_quantized.onnx` | `model_optimized.onnx` | `model.onnx`) and `vocab.txt`.
///
/// Search order:
/// 1. Active `"semantic"` or `"embedding"` resource pack directory in sqlite
/// 2. `MEMOBATON_SEMANTIC_MODEL_DIR` / `MEMOPHIN_SEMANTIC_MODEL_DIR` env var
/// 3. `<data_dir>/models/semantic/bge-small-zh-v1.5/`, `<data_dir>/models/semantic/`,
///    or any direct subdirectory under `<data_dir>/models/semantic/`
pub fn discover_local_onnx_semantic_model(data_dir: Option<&Path>) -> Option<(PathBuf, PathBuf, String)> {
    if let Some(data) = data_dir {
        for kind in ["semantic", "embedding"] {
            if let Some(pack_dir) = find_active_resource_dir_by_kind(data, kind) {
                if let Some(found) = inspect_model_dir(&pack_dir) {
                    return Some(found);
                }
            }
        }
    }

    if let Some(raw) =
        crate::env_var_compat("MEMOBATON_SEMANTIC_MODEL_DIR", "MEMOPHIN_SEMANTIC_MODEL_DIR")
    {
        let dir = PathBuf::from(raw.trim());
        if let Some(found) = inspect_model_dir(&dir) {
            return Some(found);
        }
    }

    if let Some(data) = data_dir {
        let semantic_root = data.join("models").join("semantic");
        let preferred = semantic_root.join("bge-small-zh-v1.5");
        if let Some(found) = inspect_model_dir(&preferred) {
            return Some(found);
        }
        if let Some(found) = inspect_model_dir(&semantic_root) {
            return Some(found);
        }
        if semantic_root.is_dir() {
            if let Ok(entries) = std::fs::read_dir(&semantic_root) {
                let mut subdirs: Vec<PathBuf> = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_dir())
                    .collect();
                subdirs.sort();
                for sub in subdirs {
                    if let Some(found) = inspect_model_dir(&sub) {
                        return Some(found);
                    }
                }
            }
        }
    }

    None
}

fn inspect_model_dir(dir: &Path) -> Option<(PathBuf, PathBuf, String)> {
    if !dir.is_dir() {
        return None;
    }
    let vocab_path = dir.join("vocab.txt");
    if !is_non_empty_file(&vocab_path) {
        return None;
    }
    for candidate in MODEL_CANDIDATES {
        let model_path = dir.join(candidate);
        if is_non_empty_file(&model_path) {
            let model_name = dir
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("onnx-semantic")
                .to_string();
            return Some((model_path, vocab_path, model_name));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wordpiece_tokenizes_cjk_and_ascii_subwords() {
        let vocab = "[PAD]\n[UNK]\n[CLS]\n[SEP]\nhello\nworld\nplay\n##ing\n中\n文\n";
        let tok = WordPieceTokenizer::from_vocab_str(vocab);
        let ids = tok.encode_single("Hello, 中文! playing");
        // [CLS]=2, hello=4, 中=8, 文=9, play=6, ##ing=7, [SEP]=3
        // punctuation `,` and `!` map to [UNK]=1 when absent from tiny test vocab
        assert_eq!(ids, vec![2, 4, 1, 8, 9, 1, 6, 7, 3]);
    }

    #[test]
    fn batch_padding_and_attention_mask() {
        let vocab = "[PAD]\n[UNK]\n[CLS]\n[SEP]\na\nb\n";
        let tok = WordPieceTokenizer::from_vocab_str(vocab);
        let batch = tok.encode_batch(&["a".to_string(), "a b".to_string()]);
        assert_eq!(batch.seq_len, 4);
        assert_eq!(batch.input_ids, vec![2, 4, 3, 0, 2, 4, 5, 3]);
        assert_eq!(batch.attention_mask, vec![1, 1, 1, 0, 1, 1, 1, 1]);
        assert_eq!(batch.token_type_ids, vec![0; 8]);
    }

    #[test]
    fn ort_api_table_offsets_match_v1_17_1() {
        assert_eq!(IDX_GET_ERROR_MESSAGE * 8, 16);
        assert_eq!(IDX_CREATE_ENV * 8, 24);
        assert_eq!(IDX_CREATE_SESSION * 8, 56);
        assert_eq!(IDX_RUN * 8, 72);
        assert_eq!(IDX_CREATE_SESSION_OPTIONS * 8, 80);
        assert_eq!(IDX_SET_INTRA_OP_NUM_THREADS * 8, 192);
        assert_eq!(IDX_SESSION_GET_INPUT_COUNT * 8, 240);
        assert_eq!(IDX_SESSION_GET_OUTPUT_COUNT * 8, 248);
        assert_eq!(IDX_SESSION_GET_INPUT_NAME * 8, 288);
        assert_eq!(IDX_SESSION_GET_OUTPUT_NAME * 8, 296);
        assert_eq!(IDX_CREATE_TENSOR_WITH_DATA_AS_ORT_VALUE * 8, 392);
        assert_eq!(IDX_GET_TENSOR_MUTABLE_DATA * 8, 408);
        assert_eq!(IDX_GET_TENSOR_ELEMENT_TYPE * 8, 480);
        assert_eq!(IDX_GET_DIMENSIONS_COUNT * 8, 488);
        assert_eq!(IDX_GET_DIMENSIONS * 8, 496);
        assert_eq!(IDX_GET_TENSOR_TYPE_AND_SHAPE * 8, 520);
        assert_eq!(IDX_CREATE_CPU_MEMORY_INFO * 8, 552);
        assert_eq!(IDX_ALLOCATOR_FREE * 8, 608);
        assert_eq!(IDX_GET_ALLOCATOR_WITH_DEFAULT_OPTIONS * 8, 624);
        assert_eq!(IDX_RELEASE_ENV * 8, 736);
        assert_eq!(IDX_RELEASE_STATUS * 8, 744);
        assert_eq!(IDX_RELEASE_MEMORY_INFO * 8, 752);
        assert_eq!(IDX_RELEASE_SESSION * 8, 760);
        assert_eq!(IDX_RELEASE_VALUE * 8, 768);
        assert_eq!(IDX_RELEASE_TENSOR_TYPE_AND_SHAPE_INFO * 8, 792);
        assert_eq!(IDX_RELEASE_SESSION_OPTIONS * 8, 800);
    }
}
