//! Mitsume v1 (nano) CPU-local conversion adapter for Glint IME v0.1.
//!
//! Loads the upstream `libmitsume_ggml.so` C ABI lazily via `dlopen` so a
//! missing library/model degrades to Core's kana/raw fallback instead of
//! preventing the IME from starting. No Python bridge or HTTP server is used.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::PathBuf;
use std::ptr;

use glint_core::config::default_data_dir;
use glint_core::conversion::ConversionAdapter;
use glint_core::types::{Candidate, ConversionError, ConversionRequest};

/// Model id used when no `[model] id` is configured.
pub const DEFAULT_MODEL_ID: &str = "mitsume-v1-nano";

/// Map a configured model id (`nano`, `mitsume-v1-xsmall`, ...) to the model
/// directory name under `models/`.
pub fn model_dir_name(model_id: &str) -> String {
    let trimmed = model_id.trim();
    if trimmed.is_empty() {
        return DEFAULT_MODEL_ID.to_string();
    }
    if trimmed.starts_with("mitsume-v1-") {
        trimmed.to_string()
    } else {
        format!("mitsume-v1-{trimmed}")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelSpec {
    pub lib_path: String,
    pub model_dir: String,
    pub threads: u32,
    pub lm_quant: i32,
}

impl ModelSpec {
    pub fn new(lib_path: impl Into<String>, model_dir: impl Into<String>) -> Self {
        Self {
            lib_path: lib_path.into(),
            model_dir: model_dir.into(),
            threads: 2,
            lm_quant: 3,
        }
    }

    pub fn with_runtime(mut self, threads: u32, lm_quant: i32) -> Self {
        self.threads = threads.clamp(1, 32);
        self.lm_quant = if (0..=6).contains(&lm_quant) { lm_quant } else { 3 };
        self
    }

    /// Resolve asset paths from explicit config overrides, environment
    /// variables, then the XDG data directory (default model id).
    pub fn resolve(
        lib_override: &str,
        model_override: &str,
        threads: u32,
        lm_quant: i32,
    ) -> Self {
        Self::resolve_for(
            DEFAULT_MODEL_ID,
            lib_override,
            model_override,
            threads,
            lm_quant,
        )
    }

    /// Resolve asset paths for a configured `[model] id`.
    ///
    /// Precedence: explicit `lib_path`/`model_dir` > `GLINT_MITSUME_LIB` /
    /// `GLINT_MITSUME_MODEL` > `$XDG_DATA_HOME/glint-ime/...`. When neither
    /// `model_dir` nor `GLINT_MITSUME_MODEL` is set, the model directory is
    /// derived from the configured model id (`mitsume-v1-<id>`), so selecting
    /// xsmall/small through config reaches the matching directory instead of
    /// always loading `mitsume-v1-nano`.
    pub fn resolve_for(
        model_id: &str,
        lib_override: &str,
        model_override: &str,
        threads: u32,
        lm_quant: i32,
    ) -> Self {
        let data = default_data_dir();
        let lib = if !lib_override.is_empty() {
            lib_override.to_string()
        } else if let Ok(v) = std::env::var("GLINT_MITSUME_LIB") {
            if !v.is_empty() {
                v
            } else {
                data.join("lib/libmitsume_ggml.so").display().to_string()
            }
        } else {
            data.join("lib/libmitsume_ggml.so").display().to_string()
        };
        let model = if !model_override.is_empty() {
            model_override.to_string()
        } else if let Ok(v) = std::env::var("GLINT_MITSUME_MODEL") {
            if !v.is_empty() {
                v
            } else {
                data.join("models")
                    .join(model_dir_name(model_id))
                    .display()
                    .to_string()
            }
        } else {
            data.join("models")
                .join(model_dir_name(model_id))
                .display()
                .to_string()
        };
        Self::new(lib, model).with_runtime(threads, lm_quant)
    }
}

#[derive(Debug, Clone)]
pub struct MitsumeError {
    pub message: String,
}

impl MitsumeError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for MitsumeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for MitsumeError {}

#[repr(C)]
struct MitsumeGgmlConfig {
    model_dir: *const c_char,
    device_mode: i32,
    lm_quant: i32,
    n_threads: i32,
}

#[repr(C)]
struct MitsumeGgmlCandidate {
    text: *mut c_char,
    score: f32,
    english: bool,
    user: bool,
}

#[repr(C)]
struct MitsumeGgmlCandidateList {
    items: *mut MitsumeGgmlCandidate,
    count: usize,
}

// The dynamic loader symbols are provided by libc on modern glibc and by
// libdl on older systems; NixOS glibc exports them directly.
extern "C" {
    fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlclose(handle: *mut c_void) -> c_int;
    fn dlerror() -> *const c_char;
}

const RTLD_NOW: c_int = 2;

type OpenFn = unsafe extern "C" fn(*const MitsumeGgmlConfig) -> *mut c_void;
type ConvertFn = unsafe extern "C" fn(
    *mut c_void,
    *const c_char,
    *const c_char,
    u32,
    *mut MitsumeGgmlCandidateList,
) -> i32;
type FreeFn = unsafe extern "C" fn(*mut MitsumeGgmlCandidateList);
type CloseFn = unsafe extern "C" fn(*mut c_void);

#[derive(Clone, Copy)]
struct LibApi {
    open: OpenFn,
    convert: ConvertFn,
    convert_live: ConvertFn,
    free_list: FreeFn,
    close: CloseFn,
}

struct EngineHandle {
    handle: *mut c_void,
    rt: *mut c_void,
    api: LibApi,
}

unsafe impl Send for EngineHandle {}

impl Drop for EngineHandle {
    fn drop(&mut self) {
        if !self.rt.is_null() {
            unsafe { (self.api.close)(self.rt) };
            self.rt = ptr::null_mut();
        }
        if !self.handle.is_null() {
            unsafe { dlclose(self.handle) };
            self.handle = ptr::null_mut();
        }
    }
}

pub struct GlintMitsume {
    spec: ModelSpec,
    engine: Option<EngineHandle>,
    last_error: Option<String>,
    opened_once: bool,
}

unsafe impl Send for GlintMitsume {}

impl GlintMitsume {
    /// Create a lazy adapter; the shared library and model are loaded on the
    /// worker thread at first conversion so the UI thread never blocks.
    pub fn new(spec: ModelSpec) -> Self {
        Self {
            spec,
            engine: None,
            last_error: None,
            opened_once: false,
        }
    }

    /// Eagerly open the library/model. Used by diagnostics and tests.
    pub fn open(spec: ModelSpec) -> Result<Self, MitsumeError> {
        let mut adapter = Self::new(spec);
        adapter.ensure_open()?;
        Ok(adapter)
    }

    pub fn spec(&self) -> &ModelSpec {
        &self.spec
    }

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    pub fn is_open(&self) -> bool {
        self.engine.is_some()
    }

    /// Replace the model specification; the current engine is closed and the
    /// next conversion opens the new model (settings reload path).
    pub fn reconfigure(&mut self, spec: ModelSpec) {
        self.engine = None;
        self.spec = spec;
        self.last_error = None;
        self.opened_once = false;
    }

    fn ensure_open(&mut self) -> Result<(), MitsumeError> {
        if self.engine.is_some() {
            return Ok(());
        }
        if self.spec.lib_path.is_empty() {
            let err = MitsumeError::new("Mitsume library path is empty");
            self.last_error = Some(err.to_string());
            return Err(err);
        }
        if self.spec.model_dir.is_empty() {
            let err = MitsumeError::new("Mitsume model directory is empty");
            self.last_error = Some(err.to_string());
            return Err(err);
        }
        if !PathBuf::from(&self.spec.lib_path).is_file() {
            let err = MitsumeError::new(format!(
                "Mitsume library not found: {}",
                self.spec.lib_path
            ));
            self.last_error = Some(err.to_string());
            return Err(err);
        }
        if !PathBuf::from(&self.spec.model_dir).is_dir() {
            let err = MitsumeError::new(format!(
                "Mitsume model directory not found: {}",
                self.spec.model_dir
            ));
            self.last_error = Some(err.to_string());
            return Err(err);
        }
        let lib_c = CString::new(self.spec.lib_path.clone())
            .map_err(|_| MitsumeError::new("Mitsume library path contains NUL"))?;
        let handle = unsafe { dlopen(lib_c.as_ptr(), RTLD_NOW) };
        if handle.is_null() {
            let detail = unsafe {
                let ptr = dlerror();
                if ptr.is_null() {
                    "unknown dlopen error".to_string()
                } else {
                    CStr::from_ptr(ptr).to_string_lossy().into_owned()
                }
            };
            let err = MitsumeError::new(format!(
                "dlopen failed for {}: {}",
                self.spec.lib_path, detail
            ));
            self.last_error = Some(err.to_string());
            return Err(err);
        }
        let api = match load_api(handle) {
            Ok(api) => api,
            Err(err) => {
                unsafe { dlclose(handle) };
                self.last_error = Some(err.to_string());
                return Err(err);
            }
        };
        let model_c = CString::new(self.spec.model_dir.clone())
            .map_err(|_| MitsumeError::new("Mitsume model path contains NUL"))?;
        let cfg = MitsumeGgmlConfig {
            model_dir: model_c.as_ptr(),
            device_mode: 1, // CPU only
            lm_quant: self.spec.lm_quant,
            n_threads: self.spec.threads as i32,
        };
        let rt = unsafe { (api.open)(&cfg) };
        if rt.is_null() {
            unsafe { dlclose(handle) };
            let err = MitsumeError::new(format!(
                "mitsume_ggml_open failed for model {}",
                self.spec.model_dir
            ));
            self.last_error = Some(err.to_string());
            return Err(err);
        }
        self.engine = Some(EngineHandle { handle, rt, api });
        self.last_error = None;
        self.opened_once = true;
        Ok(())
    }
}

fn load_api(handle: *mut c_void) -> Result<LibApi, MitsumeError> {
    unsafe fn symbol(handle: *mut c_void, name: &str) -> Result<*mut c_void, MitsumeError> {
        let c = CString::new(name).expect("static symbol");
        let ptr = unsafe { dlsym(handle, c.as_ptr()) };
        if ptr.is_null() {
            let detail = unsafe {
                let err = dlerror();
                if err.is_null() {
                    "not found".to_string()
                } else {
                    CStr::from_ptr(err).to_string_lossy().into_owned()
                }
            };
            return Err(MitsumeError::new(format!(
                "missing symbol {name}: {detail}"
            )));
        }
        Ok(ptr)
    }
    unsafe {
        let open = std::mem::transmute::<*mut c_void, OpenFn>(symbol(handle, "mitsume_ggml_open")?);
        let convert =
            std::mem::transmute::<*mut c_void, ConvertFn>(symbol(handle, "mitsume_ggml_convert")?);
        let convert_live = symbol(handle, "mitsume_ggml_convert_live")
            .map(|ptr| std::mem::transmute::<*mut c_void, ConvertFn>(ptr))
            .unwrap_or(convert);
        let free_list = std::mem::transmute::<*mut c_void, FreeFn>(symbol(
            handle,
            "mitsume_ggml_candidate_list_free",
        )?);
        let close =
            std::mem::transmute::<*mut c_void, CloseFn>(symbol(handle, "mitsume_ggml_close")?);
        Ok(LibApi {
            open,
            convert,
            convert_live,
            free_list,
            close,
        })
    }
}

impl ConversionAdapter for GlintMitsume {
    fn name(&self) -> &str {
        "mitsume-v1-nano"
    }

    fn convert(
        &mut self,
        request: &ConversionRequest,
    ) -> Result<Vec<Candidate>, ConversionError> {
        self.run_conversion(request, false)
    }

    fn convert_live(&mut self, request: &ConversionRequest) -> Result<Vec<Candidate>, ConversionError> {
        self.run_conversion(request, true)
    }
}

impl GlintMitsume {
    fn run_conversion(
        &mut self,
        request: &ConversionRequest,
        live: bool,
    ) -> Result<Vec<Candidate>, ConversionError> {
        self.ensure_open()
            .map_err(|e| ConversionError::Unavailable(e.to_string()))?;
        let engine = self
            .engine
            .as_ref()
            .ok_or_else(|| ConversionError::Unavailable("engine not open".to_string()))?;
        let context = CString::new(request.context.as_str())
            .map_err(|_| ConversionError::Failed("context contains NUL".to_string()))?;
        let reading = CString::new(request.reading.as_str())
            .map_err(|_| ConversionError::Failed("reading contains NUL".to_string()))?;
        let limit = request.limit.clamp(1, 16) as u32;
        let mut out = MitsumeGgmlCandidateList {
            items: ptr::null_mut(),
            count: 0,
        };
        let convert = if live { engine.api.convert_live } else { engine.api.convert };
        let rc = unsafe {
            convert(
                engine.rt,
                context.as_ptr(),
                reading.as_ptr(),
                limit,
                &mut out,
            )
        };
        let mut candidates = Vec::new();
        if rc == 0 && !out.items.is_null() {
            for idx in 0..out.count {
                let item = unsafe { &*out.items.add(idx) };
                let text = if item.text.is_null() {
                    String::new()
                } else {
                    unsafe { CStr::from_ptr(item.text) }
                        .to_string_lossy()
                        .into_owned()
                };
                if text.is_empty() {
                    continue;
                }
                let mut source = "mitsume".to_string();
                if item.english {
                    source.push_str("-english");
                }
                if item.user {
                    source.push_str("-user");
                }
                candidates.push(Candidate {
                    surface: text,
                    reading: request.reading.clone(),
                    score: item.score as f64,
                    source,
                    typo_confidence: None,
                });
            }
        }
        unsafe { (engine.api.free_list)(&mut out) };
        if rc != 0 {
            return Err(ConversionError::Failed(format!(
                "mitsume_ggml_convert returned {rc}"
            )));
        }
        Ok(candidates)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_id_maps_to_model_directory_name() {
        assert_eq!(model_dir_name(""), "mitsume-v1-nano");
        assert_eq!(model_dir_name("nano"), "mitsume-v1-nano");
        assert_eq!(model_dir_name("xsmall"), "mitsume-v1-xsmall");
        assert_eq!(model_dir_name("mitsume-v1-small"), "mitsume-v1-small");
    }

    #[test]
    fn resolve_for_honours_explicit_overrides_before_model_id() {
        let spec = ModelSpec::resolve_for(
            "xsmall",
            "/explicit/libmitsume_ggml.so",
            "/explicit/xsmall-dir",
            2,
            3,
        );
        assert_eq!(spec.lib_path, "/explicit/libmitsume_ggml.so");
        assert_eq!(spec.model_dir, "/explicit/xsmall-dir");
    }

    #[test]
    fn missing_library_returns_unavailable_and_no_panic() {
        let spec = ModelSpec::new("/nonexistent/libmitsume_ggml.so", "/nonexistent/model");
        let mut adapter = GlintMitsume::new(spec);
        let request = ConversionRequest {
            reading: "きょう".to_string(),
            raw: "kyou".to_string(),
            context: String::new(),
            limit: 5,
            deadline_ms: 1000,
            generation: 1,
        };
        let err = adapter.convert(&request).unwrap_err();
        match err {
            ConversionError::Unavailable(msg) => {
                assert!(msg.contains("not found"), "unexpected: {msg}");
            }
            other => panic!("unexpected error: {other}"),
        }
        assert!(adapter.last_error().is_some());
        assert!(!adapter.is_open());
    }

    #[test]
    fn missing_model_directory_returns_unavailable() {
        let spec = ModelSpec::new("/bin/sh", "/nonexistent/model-dir");
        let mut adapter = GlintMitsume::new(spec);
        let request = ConversionRequest {
            reading: "きょう".to_string(),
            raw: "kyou".to_string(),
            context: String::new(),
            limit: 5,
            deadline_ms: 1000,
            generation: 1,
        };
        assert!(matches!(
            adapter.convert(&request),
            Err(ConversionError::Unavailable(_))
        ));
    }

    /// Real Mitsume v1 nano integration test. It runs when the locally
    /// imported assets are pointed to by GLINT_MITSUME_LIB /
    /// GLINT_MITSUME_MODEL (scripts/check sets them). Without them the test
    /// reports an explicit skip marker instead of pretending success.
    #[test]
    fn real_mitsume_nano_conversion_when_assets_present() {
        let lib = std::env::var("GLINT_MITSUME_LIB").unwrap_or_default();
        let model = std::env::var("GLINT_MITSUME_MODEL").unwrap_or_default();
        if lib.is_empty() || model.is_empty() || !PathBuf::from(&lib).is_file() {
            eprintln!("GLINT_MITSUME_REAL_TEST=SKIPPED (set GLINT_MITSUME_LIB and GLINT_MITSUME_MODEL)");
            return;
        }
        let spec = ModelSpec::new(&lib, &model).with_runtime(2, 3);
        let mut adapter = GlintMitsume::open(spec).expect("open real Mitsume");
        assert!(adapter.is_open());
        let request = ConversionRequest {
            reading: "きょう".to_string(),
            raw: "kyou".to_string(),
            context: String::new(),
            limit: 5,
            deadline_ms: 3000,
            generation: 1,
        };
        let started = std::time::Instant::now();
        let candidates = adapter.convert(&request).expect("convert");
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        eprintln!(
            "GLINT_MITSUME_REAL_TEST=PASS elapsed_ms={elapsed_ms:.1} candidates={:?}",
            candidates
                .iter()
                .map(|c| (&c.surface, c.score, &c.source))
                .collect::<Vec<_>>()
        );
        assert!(!candidates.is_empty(), "Mitsume returned no candidates");
        assert!(candidates[0].source.starts_with("mitsume"));
        // Second conversion reuses the already loaded model.
        let started2 = std::time::Instant::now();
        let second = adapter
            .convert(&ConversionRequest {
                reading: "かんじ".to_string(),
                raw: "kanji".to_string(),
                ..request
            })
            .expect("second convert");
        eprintln!(
            "GLINT_MITSUME_REAL_TEST_SECOND={:.1}ms candidates={}",
            started2.elapsed().as_secs_f64() * 1000.0,
            second.len()
        );
        assert!(!second.is_empty());
    }
}
