//! C ABI surface for Glint IME (W1 vertical slice).
//!
//! This crate is the sole C ABI (`include/glint.h`). Every exported function
//! catches panics at the boundary and converts them to error codes / NULL.

use std::ffi::{c_char, c_void, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

/// Acquire a mutex even if a previous panic poisoned it. Poisoning must never
/// permanently disable an IME process; state invariants are recovered inside
/// the guarded critical sections instead.
pub(crate) fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

use glint_core::config::{default_config_path, parse_switch_key, Config};
mod integrated;
pub use integrated::build_session;
use integrated::load_dictionary;
use glint_core::session::Session;
use glint_core::types::{
    InputClass, KeyInput, Mode, EVENT_CANDIDATES, EVENT_COMMIT, EVENT_FALLBACK,
    EVENT_STALE_DISCARDED, MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_SUPER,
};
pub const GLINT_OK: i32 = 0;
pub const GLINT_ERR_INVALID_ARGUMENT: i32 = 1;
pub const GLINT_ERR_PANIC: i32 = 2;
pub const GLINT_ERR_CONFIG: i32 = 3;
pub const GLINT_ERR_NOT_FOUND: i32 = 4;
pub const GLINT_ERR_UNAVAILABLE: i32 = 5;

pub const GLINT_KEY_PASSTHROUGH: i32 = 0;
pub const GLINT_KEY_HANDLED: i32 = 1;
pub const GLINT_MODE_DIRECT: i32 = 1;
pub const GLINT_CLASS_OFF: u32 = 0;

const ABI_VERSION: i32 = 1;
const VERSION_CSTR: &[u8] = concat!(env!("CARGO_PKG_VERSION"), "\0").as_bytes();

pub struct GlintSession {
    session: Session,
    pending_commit: Option<String>,
    config_path: Option<PathBuf>,
    edit_cursor: usize,
    config_warnings: Vec<String>,
}

fn to_c_string(value: &str) -> *mut c_char {
    match CString::new(value) {
        Ok(c) => c.into_raw(),
        Err(_) => CString::new("").expect("empty").into_raw(),
    }
}

fn cstr_to_string(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(ptr) }
        .to_str()
        .ok()
        .map(|s| s.to_string())
}

fn catch_ptr<T>(f: impl FnOnce() -> *mut T) -> *mut T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(std::ptr::null_mut())
}

fn catch_int(f: impl FnOnce() -> i32) -> i32 {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(-GLINT_ERR_PANIC)
}

fn load_config_with_warnings(path: Option<&Path>) -> Result<(Config, Vec<String>), i32> {
    let effective = match path {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => default_config_path(),
    };
    let mut config = Config::load(&effective).map_err(|e| {
        eprintln!("glint-ffi: config error: {e}");
        GLINT_ERR_CONFIG
    })?;
    let warnings = sanitize_config(&mut config);
    Ok((config, warnings))
}

/// Normalize/validate switch keys so arbitrary user configuration can never
/// swallow normal text input or duplicate an existing switch key. US layout
/// is the default and does not require any JIS-specific keys.
fn sanitize_config(config: &mut Config) -> Vec<String> {
    let mut warnings = config.warnings.clone();
    let mut kept_raw = Vec::new();
    let mut kept_keys = Vec::new();
    let mut seen: Vec<(KeyInput, u32)> = Vec::new();
    for raw in config.switch_keys_raw.clone() {
        let Some(mut parsed) = parse_switch_key(&raw) else {
            warnings.push(format!("invalid switch key ignored: {raw}"));
            continue;
        };
        if let KeyInput::Char(c) = parsed.key {
            if c.is_ascii_uppercase() {
                parsed.key = KeyInput::Char(c.to_ascii_lowercase());
            }
        }
        if parsed.modifiers == 0 {
            warnings.push(format!(
                "switch key without modifier conflicts with text input and was ignored: {raw}"
            ));
            continue;
        }
        if seen
            .iter()
            .any(|(k, m)| *k == parsed.key && *m == parsed.modifiers)
        {
            warnings.push(format!("duplicate switch key ignored: {raw}"));
            continue;
        }
        seen.push((parsed.key.clone(), parsed.modifiers));
        kept_raw.push(raw);
        kept_keys.push(parsed);
    }
    config.switch_keys_raw = kept_raw;
    config.switch_keys = kept_keys;
    if config.layout.trim().is_empty() {
        config.layout = "us".to_string();
    }
    config.warnings = warnings.clone();
    warnings
}

fn key_eq_case_insensitive(a: &KeyInput, b: &KeyInput) -> bool {
    match (a, b) {
        (KeyInput::Char(x), KeyInput::Char(y)) => x.eq_ignore_ascii_case(y),
        _ => a == b,
    }
}

fn exact_switch_key(session: &Session, key: &KeyInput, mods: u32) -> Option<KeyInput> {
    session
        .config()
        .switch_keys
        .iter()
        .find(|sk| sk.modifiers == mods && key_eq_case_insensitive(&sk.key, key))
        .map(|sk| sk.key.clone())
}

fn raw_chars(session: &Session) -> Vec<char> {
    session.raw().chars().collect()
}

fn clear_session_composition(session: &mut Session, now_ms: u64) {
    for _ in 0..4 {
        let done = session.raw().is_empty()
            && session.candidates().is_empty()
            && !session.is_converting();
        if done {
            break;
        }
        if !session.cancel(now_ms) {
            break;
        }
    }
}

/// Rebuild the raw composition at the FFI layer for mid-input editing without
/// touching W1 core internals: cancel/clear then replay the edited raw keys.
fn rebuild_raw(session: &mut Session, new_raw: &str, now_ms: u64) -> bool {
    if new_raw.len() > 256 || new_raw.chars().any(|c| c.is_control()) {
        return false;
    }
    clear_session_composition(session, now_ms);
    for c in new_raw.chars() {
        if !session.key(KeyInput::Char(c), 0, now_ms) {
            return false;
        }
    }
    true
}

fn move_cursor(
    session: &mut Session,
    cursor: &mut usize,
    new_cursor: usize,
    raw_chars_vec: &[char],
    now_ms: u64,
) -> i32 {
    let target = new_cursor.min(raw_chars_vec.len());
    if session.is_converting() || !session.candidates().is_empty() {
        let raw: String = raw_chars_vec.iter().collect();
        let _ = rebuild_raw(session, &raw, now_ms);
    }
    *cursor = target;
    GLINT_KEY_HANDLED
}

fn handle_edit_key(
    session: &mut Session,
    cursor: &mut usize,
    key: &str,
    now_ms: u64,
) -> i32 {
    let cls = session.classification();
    if !matches!(cls, InputClass::Composing | InputClass::Converting) {
        return GLINT_KEY_PASSTHROUGH;
    }
    let chars = raw_chars(session);
    if chars.is_empty() {
        return GLINT_KEY_PASSTHROUGH;
    }
    let len = chars.len();
    let cur = (*cursor).min(len);
    match key {
        "home" => move_cursor(session, cursor, 0, &chars, now_ms),
        "end" => move_cursor(session, cursor, len, &chars, now_ms),
        "delete" => {
            if cur < len {
                let mut new_chars = chars;
                new_chars.remove(cur);
                let new_raw: String = new_chars.into_iter().collect();
                if rebuild_raw(session, &new_raw, now_ms) {
                    *cursor = cur;
                }
            }
            GLINT_KEY_HANDLED
        }
        _ => GLINT_KEY_PASSTHROUGH,
    }
}

fn floor_char_boundary(text: &str, mut index: usize) -> usize {
    index = index.min(text.len());
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn compute_preedit_cursor(session: &Session, cursor: usize) -> i32 {
    let preedit = session.preedit();
    if preedit.is_empty() {
        return -1;
    }
    let raw: String = session.raw().to_string();
    let chars: Vec<char> = raw.chars().collect();
    let cur = cursor.min(chars.len());
    if preedit == raw {
        let bytes: usize = chars[..cur].iter().map(|c| c.len_utf8()).sum();
        return bytes.min(preedit.len()) as i32;
    }
    // Map the raw-key cursor to the displayed kana preedit by composing the
    // typed prefix with the same romaji parser.
    let prefix: String = chars[..cur].iter().collect();
    let mut prefix_composer = glint_core::romaji::Composer::new();
    prefix_composer.push_str(&prefix);
    let prefix_preedit = prefix_composer.preedit();
    let bytes = prefix_preedit.len();
    if bytes <= preedit.len() {
        return floor_char_boundary(&preedit, bytes) as i32;
    }
    let raw_bytes: usize = chars[..cur].iter().map(|c| c.len_utf8()).sum();
    floor_char_boundary(&preedit, raw_bytes) as i32
}

fn default_config_path_opt(ptr: *const c_char) -> Result<Option<PathBuf>, i32> {
    match cstr_to_string(ptr) {
        Some(s) if !s.is_empty() => Ok(Some(PathBuf::from(s))),
        Some(_) => Ok(None),
        None if ptr.is_null() => Ok(None),
        None => Err(GLINT_ERR_INVALID_ARGUMENT),
    }
}

// ---------------------------------------------------------------------------
// Metadata
// ---------------------------------------------------------------------------

#[no_mangle]
pub extern "C" fn glint_abi_version() -> i32 {
    ABI_VERSION
}

#[no_mangle]
pub extern "C" fn glint_version() -> *const c_char {
    VERSION_CSTR.as_ptr() as *const c_char
}

#[no_mangle]
pub extern "C" fn glint_error_string(code: i32) -> *const c_char {
    let text: &'static [u8] = match code {
        GLINT_OK => b"ok\0",
        GLINT_ERR_INVALID_ARGUMENT => b"invalid argument\0",
        GLINT_ERR_PANIC => b"panic at FFI boundary\0",
        GLINT_ERR_CONFIG => b"config error\0",
        GLINT_ERR_NOT_FOUND => b"not found\0",
        GLINT_ERR_UNAVAILABLE => b"unavailable\0",
        _ => b"unknown error\0",
    };
    text.as_ptr() as *const c_char
}

#[no_mangle]
pub extern "C" fn glint_string_free(string: *mut c_char) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if !string.is_null() {
            unsafe {
                drop(CString::from_raw(string));
            }
        }
    }));
}

// ---------------------------------------------------------------------------
// Session lifecycle
// ---------------------------------------------------------------------------

#[no_mangle]
pub extern "C" fn glint_session_new(config_path: *const c_char) -> *mut GlintSession {
    catch_ptr(|| {
        let Ok(path) = default_config_path_opt(config_path) else {
            return std::ptr::null_mut();
        };
        let Ok((config, warnings)) = load_config_with_warnings(path.as_deref()) else {
            return std::ptr::null_mut();
        };
        let session = build_session(config);
        Box::into_raw(Box::new(GlintSession {
            session,
            pending_commit: None,
            config_path: path,
            edit_cursor: 0,
            config_warnings: warnings,
        }))
    })
}

#[no_mangle]
pub extern "C" fn glint_session_free(session: *mut GlintSession) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if !session.is_null() {
            unsafe {
                drop(Box::from_raw(session));
            }
        }
    }));
}

#[no_mangle]
pub extern "C" fn glint_session_reload_config(
    session: *mut GlintSession,
    config_path: *const c_char,
) -> i32 {
    catch_int(|| {
        if session.is_null() {
            return GLINT_ERR_INVALID_ARGUMENT;
        }
        let Ok(path) = default_config_path_opt(config_path) else {
            return GLINT_ERR_INVALID_ARGUMENT;
        };
        let Ok((config, warnings)) = load_config_with_warnings(path.as_deref()) else {
            return GLINT_ERR_CONFIG;
        };
        let wrapper = unsafe { &mut *session };
        let old = wrapper.session.config().clone();
        let model_changed = old.model_lib_path != config.model_lib_path
            || old.model_dir != config.model_dir
            || old.model_threads != config.model_threads
            || old.model_lm_quant != config.model_lm_quant
            || old.model_id != config.model_id;
        wrapper.session.update_config(config.clone());
        wrapper.session.replace_dictionary(load_dictionary());
        wrapper.config_warnings = warnings;
        let raw_len = wrapper.session.raw().chars().count();
        wrapper.edit_cursor = wrapper.edit_cursor.min(raw_len);
        if model_changed || old.typo_auto != config.typo_auto || old.typo_show != config.typo_show {
            wrapper.session.replace_adapter(integrated::backend(&config));
        }
        wrapper.config_path = path;
        GLINT_OK
    })
}

// ---------------------------------------------------------------------------
// Key input / polling
// ---------------------------------------------------------------------------

fn map_modifiers(modifiers: u32) -> u32 {
    let mut out = 0u32;
    if modifiers & 1 != 0 {
        out |= MOD_SHIFT;
    }
    if modifiers & 2 != 0 {
        out |= MOD_CTRL;
    }
    if modifiers & 4 != 0 {
        out |= MOD_ALT;
    }
    if modifiers & 8 != 0 {
        out |= MOD_SUPER;
    }
    out
}

#[no_mangle]
pub extern "C" fn glint_session_key(
    session: *mut GlintSession,
    key: *const c_char,
    modifiers: u32,
    now_ms: u64,
) -> i32 {
    catch_int(|| {
        if session.is_null() || key.is_null() {
            return -GLINT_ERR_INVALID_ARGUMENT;
        }
        let Some(name) = cstr_to_string(key) else {
            return -GLINT_ERR_INVALID_ARGUMENT;
        };
        let mapped_mods = map_modifiers(modifiers);
        let wrapper = unsafe { &mut *session };
        let trimmed = name.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower == "delete" || lower == "home" || lower == "end" {
            if mapped_mods != 0 {
                return GLINT_KEY_PASSTHROUGH;
            }
            return handle_edit_key(&mut wrapper.session, &mut wrapper.edit_cursor, &lower, now_ms);
        }
        let Some(key_input) = KeyInput::parse(&name) else {
            return -GLINT_ERR_INVALID_ARGUMENT;
        };
        let exact = exact_switch_key(&wrapper.session, &key_input, mapped_mods);
        if exact.is_none() {
            // Conflict handling: a modifier superset of a configured switch key
            // is never swallowed. Any Ctrl/Alt/Super combination that is not an
            // exact configured switch key passes through untouched. Shift-only
            // on non-character keys also passes through unless configured.
            if wrapper
                .session
                .config()
                .matches_switch_key(&key_input, mapped_mods)
            {
                return GLINT_KEY_PASSTHROUGH;
            }
            if mapped_mods & (MOD_CTRL | MOD_ALT | MOD_SUPER) != 0 {
                return GLINT_KEY_PASSTHROUGH;
            }
            if mapped_mods == MOD_SHIFT && !matches!(key_input, KeyInput::Char(_)) {
                return GLINT_KEY_PASSTHROUGH;
            }
        }
        if exact.is_none()
            && matches!(key_input, KeyInput::Escape)
            && wrapper.session.raw().is_empty()
            && wrapper.session.candidates().is_empty()
            && !wrapper.session.is_converting()
        {
            // Nothing to cancel: let the application receive Escape.
            return GLINT_KEY_PASSTHROUGH;
        }
        let sending_key = exact.clone().unwrap_or_else(|| key_input.clone());
        let cls = wrapper.session.classification();
        let raw_chars_vec = raw_chars(&wrapper.session);
        let raw_len = raw_chars_vec.len();
        let composing_raw =
            matches!(cls, InputClass::Composing | InputClass::Converting) && raw_len > 0;
        if exact.is_none() && composing_raw {
            let cur = wrapper.edit_cursor.min(raw_len);
            match &key_input {
                KeyInput::Left => {
                    let target = cur.saturating_sub(1);
                    return move_cursor(
                        &mut wrapper.session,
                        &mut wrapper.edit_cursor,
                        target,
                        &raw_chars_vec,
                        now_ms,
                    );
                }
                KeyInput::Right => {
                    let target = (cur + 1).min(raw_len);
                    return move_cursor(
                        &mut wrapper.session,
                        &mut wrapper.edit_cursor,
                        target,
                        &raw_chars_vec,
                        now_ms,
                    );
                }
                KeyInput::Backspace => {
                    if cur < raw_len {
                        if cur > 0 {
                            let mut new_chars = raw_chars_vec.clone();
                            new_chars.remove(cur - 1);
                            let new_raw: String = new_chars.iter().collect();
                            if rebuild_raw(&mut wrapper.session, &new_raw, now_ms) {
                                wrapper.edit_cursor = cur - 1;
                            }
                        }
                        return GLINT_KEY_HANDLED;
                    }
                }
                KeyInput::Char(c) => {
                    if cur < raw_len {
                        if raw_chars_vec.len() < 256 && !c.is_control() {
                            let mut new_chars = raw_chars_vec.clone();
                            new_chars.insert(cur, *c);
                            let new_raw: String = new_chars.iter().collect();
                            if new_raw.len() <= 256
                                && rebuild_raw(&mut wrapper.session, &new_raw, now_ms)
                            {
                                wrapper.edit_cursor = cur + 1;
                            }
                        }
                        return GLINT_KEY_HANDLED;
                    }
                }
                _ => {}
            }
        }
        let handled = wrapper.session.key(sending_key.clone(), mapped_mods, now_ms);
        if let Some(commit) = wrapper.session.take_commit() {
            wrapper.pending_commit = Some(commit);
        }
        let new_len = wrapper.session.raw().chars().count();
        let cls_after = wrapper.session.classification();
        if matches!(sending_key, KeyInput::Char(_)) && handled {
            wrapper.edit_cursor = new_len;
        } else if matches!(sending_key, KeyInput::Backspace) && handled {
            wrapper.edit_cursor = new_len;
        } else if !matches!(
            cls_after,
            InputClass::Composing | InputClass::Converting
        ) || new_len == 0
        {
            wrapper.edit_cursor = new_len;
        } else {
            wrapper.edit_cursor = wrapper.edit_cursor.min(new_len);
        }
        if handled {
            GLINT_KEY_HANDLED
        } else {
            GLINT_KEY_PASSTHROUGH
        }
    })
}

#[no_mangle]
pub extern "C" fn glint_session_is_switch_key(
    session: *const GlintSession,
    key: *const c_char,
    modifiers: u32,
) -> i32 {
    catch_int(|| {
        if session.is_null() || key.is_null() {
            return 0;
        }
        let Some(name) = cstr_to_string(key) else {
            return 0;
        };
        let Some(key_input) = KeyInput::parse(&name) else {
            return 0;
        };
        let wrapper = unsafe { &*session };
        if exact_switch_key(&wrapper.session, &key_input, map_modifiers(modifiers)).is_some() {
            1
        } else {
            0
        }
    })
}

#[no_mangle]
pub extern "C" fn glint_session_cursor(session: *const GlintSession) -> usize {
    catch_unwind(AssertUnwindSafe(|| {
        if session.is_null() {
            return 0;
        }
        let wrapper = unsafe { &*session };
        let len = wrapper.session.raw().chars().count();
        wrapper.edit_cursor.min(len)
    }))
    .unwrap_or(0)
}

#[no_mangle]
pub extern "C" fn glint_session_preedit_cursor(session: *const GlintSession) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if session.is_null() {
            return -1;
        }
        let wrapper = unsafe { &*session };
        compute_preedit_cursor(&wrapper.session, wrapper.edit_cursor)
    }))
    .unwrap_or(-1)
}

#[no_mangle]
pub extern "C" fn glint_session_preview_count(session: *const GlintSession) -> i32 {
    catch_int(|| unsafe { session.as_ref() }.map_or(0, |s| s.session.config().preview_count as i32))
}

#[no_mangle]
pub extern "C" fn glint_session_preview_delay_ms(session: *const GlintSession) -> i32 {
    catch_int(|| unsafe { session.as_ref() }.map_or(50, |s| s.session.config().preview_delay_ms as i32))
}

#[no_mangle]
pub extern "C" fn glint_session_preview(session: *mut GlintSession, now_ms: u64) -> i32 {
    catch_int(|| {
        if session.is_null() {
            return GLINT_ERR_INVALID_ARGUMENT;
        }
        let wrapper = unsafe { &mut *session };
        if wrapper.edit_cursor == wrapper.session.raw().chars().count() {
            wrapper.session.preview(now_ms);
        }
        GLINT_OK
    })
}

#[no_mangle]
pub extern "C" fn glint_session_has_pending_work(session: *const GlintSession) -> i32 {
    catch_int(|| {
        if session.is_null() {
            return 0;
        }
        let wrapper = unsafe { &*session };
        let pending = wrapper.session.queue_len() > 0
            || (wrapper.session.is_converting()
                && wrapper.session.candidates().is_empty());
        if pending {
            1
        } else {
            0
        }
    })
}

#[no_mangle]
pub extern "C" fn glint_session_layout(session: *const GlintSession) -> *mut c_char {
    catch_ptr(|| {
        if session.is_null() {
            return std::ptr::null_mut();
        }
        let wrapper = unsafe { &*session };
        to_c_string(&wrapper.session.config().layout)
    })
}

#[no_mangle]
pub extern "C" fn glint_session_theme_id(session: *const GlintSession) -> *mut c_char {
    catch_ptr(|| {
        if session.is_null() {
            return std::ptr::null_mut();
        }
        let wrapper = unsafe { &*session };
        to_c_string(&wrapper.session.config().theme_id)
    })
}

#[no_mangle]
pub extern "C" fn glint_session_config_warning_count(session: *const GlintSession) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if session.is_null() {
            return 0;
        }
        let wrapper = unsafe { &*session };
        wrapper.config_warnings.len() as i32
    }))
    .unwrap_or(0)
}

#[no_mangle]
pub extern "C" fn glint_session_config_warning(
    session: *const GlintSession,
    index: usize,
) -> *mut c_char {
    catch_ptr(|| {
        if session.is_null() {
            return std::ptr::null_mut();
        }
        let wrapper = unsafe { &*session };
        match wrapper.config_warnings.get(index) {
            Some(w) => to_c_string(w),
            None => std::ptr::null_mut(),
        }
    })
}

#[no_mangle]
pub extern "C" fn glint_session_poll(session: *mut GlintSession, now_ms: u64) -> i32 {
    catch_int(|| {
        if session.is_null() {
            return -GLINT_ERR_INVALID_ARGUMENT;
        }
        let wrapper = unsafe { &mut *session };
        let events = wrapper.session.poll(now_ms);
        let mut out = 0i32;
        if events & EVENT_CANDIDATES != 0 {
            out |= 1;
        }
        if events & EVENT_FALLBACK != 0 {
            out |= 2;
        }
        if events & EVENT_STALE_DISCARDED != 0 {
            out |= 4;
        }
        if events & EVENT_COMMIT != 0 {
            out |= 8;
        }
        out
    })
}

#[no_mangle]
pub extern "C" fn glint_session_classify(session: *const GlintSession) -> u32 {
    catch_unwind(AssertUnwindSafe(|| {
        if session.is_null() {
            return GLINT_CLASS_OFF as u32;
        }
        let wrapper = unsafe { &*session };
        wrapper.session.classification().as_i32() as u32
    }))
    .unwrap_or(GLINT_CLASS_OFF as u32)
}

#[no_mangle]
pub extern "C" fn glint_session_classify_pointer(
    session: *const GlintSession,
    _context_ptr: *const c_void,
) -> u32 {
    glint_session_classify(session)
}

#[no_mangle]
pub extern "C" fn glint_session_set_protected(
    session: *mut GlintSession,
    protected_flag: i32,
) -> i32 {
    catch_int(|| {
        if session.is_null() {
            return GLINT_ERR_INVALID_ARGUMENT;
        }
        let wrapper = unsafe { &mut *session };
        wrapper.session.set_protected(protected_flag != 0);
        if protected_flag != 0 {
            wrapper.edit_cursor = 0;
        }
        GLINT_OK
    })
}

#[no_mangle]
pub extern "C" fn glint_session_set_mode(session: *mut GlintSession, mode: i32) -> i32 {
    catch_int(|| {
        if session.is_null() {
            return GLINT_ERR_INVALID_ARGUMENT;
        }
        let Some(mode) = Mode::from_i32(mode) else {
            return GLINT_ERR_INVALID_ARGUMENT;
        };
        let wrapper = unsafe { &mut *session };
        wrapper.session.set_mode(mode);
        GLINT_OK
    })
}

#[no_mangle]
pub extern "C" fn glint_session_get_mode(session: *const GlintSession) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if session.is_null() {
            return -GLINT_ERR_INVALID_ARGUMENT;
        }
        let wrapper = unsafe { &*session };
        wrapper.session.mode().as_i32()
    }))
    .unwrap_or(-GLINT_ERR_PANIC)
}

#[no_mangle]
pub extern "C" fn glint_session_set_context(
    session: *mut GlintSession,
    context: *const c_char,
) -> i32 {
    catch_int(|| {
        if session.is_null() {
            return GLINT_ERR_INVALID_ARGUMENT;
        }
        let Some(text) = cstr_to_string(context) else {
            return GLINT_ERR_INVALID_ARGUMENT;
        };
        let wrapper = unsafe { &mut *session };
        wrapper.session.set_context(&text);
        GLINT_OK
    })
}

// ---------------------------------------------------------------------------
// Selection / candidates / preedit / commit / cancel
// ---------------------------------------------------------------------------

#[no_mangle]
pub extern "C" fn glint_session_select(session: *mut GlintSession, index: usize) -> i32 {
    catch_int(|| {
        if session.is_null() {
            return GLINT_ERR_INVALID_ARGUMENT;
        }
        let wrapper = unsafe { &mut *session };
        if wrapper.session.select(index) {
            GLINT_OK
        } else {
            GLINT_ERR_NOT_FOUND
        }
    })
}

#[no_mangle]
pub extern "C" fn glint_session_selected_index(session: *const GlintSession) -> usize {
    catch_unwind(AssertUnwindSafe(|| {
        if session.is_null() {
            return 0;
        }
        let wrapper = unsafe { &*session };
        wrapper.session.selected_index()
    }))
    .unwrap_or(0)
}

#[no_mangle]
pub extern "C" fn glint_session_candidate_count(session: *const GlintSession) -> usize {
    catch_unwind(AssertUnwindSafe(|| {
        if session.is_null() {
            return 0;
        }
        let wrapper = unsafe { &*session };
        wrapper.session.candidates().len()
    }))
    .unwrap_or(0)
}

#[no_mangle]
pub extern "C" fn glint_session_candidate_surface(
    session: *const GlintSession,
    index: usize,
) -> *mut c_char {
    catch_ptr(|| {
        if session.is_null() {
            return std::ptr::null_mut();
        }
        let wrapper = unsafe { &*session };
        match wrapper.session.candidates().get(index) {
            Some(c) => to_c_string(&c.surface),
            None => std::ptr::null_mut(),
        }
    })
}

#[no_mangle]
pub extern "C" fn glint_session_candidate_reading(
    session: *const GlintSession,
    index: usize,
) -> *mut c_char {
    catch_ptr(|| {
        if session.is_null() {
            return std::ptr::null_mut();
        }
        let wrapper = unsafe { &*session };
        match wrapper.session.candidates().get(index) {
            Some(c) => to_c_string(&c.reading),
            None => std::ptr::null_mut(),
        }
    })
}

#[no_mangle]
pub extern "C" fn glint_session_candidate_source(
    session: *const GlintSession,
    index: usize,
) -> *mut c_char {
    catch_ptr(|| {
        if session.is_null() {
            return std::ptr::null_mut();
        }
        let wrapper = unsafe { &*session };
        match wrapper.session.candidates().get(index) {
            Some(c) => to_c_string(&c.source),
            None => std::ptr::null_mut(),
        }
    })
}

#[no_mangle]
pub extern "C" fn glint_session_candidate_score(
    session: *const GlintSession,
    index: usize,
) -> f64 {
    catch_unwind(AssertUnwindSafe(|| {
        if session.is_null() {
            return 0.0;
        }
        let wrapper = unsafe { &*session };
        wrapper
            .session
            .candidates()
            .get(index)
            .map(|c| c.score)
            .unwrap_or(0.0)
    }))
    .unwrap_or(0.0)
}

#[no_mangle]
pub extern "C" fn glint_session_preedit(session: *const GlintSession) -> *mut c_char {
    catch_ptr(|| {
        if session.is_null() {
            return std::ptr::null_mut();
        }
        let wrapper = unsafe { &*session };
        to_c_string(&wrapper.session.preedit())
    })
}

#[no_mangle]
pub extern "C" fn glint_session_commit_selected(session: *mut GlintSession) -> i32 {
    finish_composition(session, true)
}

#[no_mangle]
pub extern "C" fn glint_session_commit_implicit(session: *mut GlintSession) -> i32 {
    finish_composition(session, false)
}

fn finish_composition(session: *mut GlintSession, explicit: bool) -> i32 {
    catch_int(|| {
        let Some(wrapper) = (unsafe { session.as_mut() }) else {
            return GLINT_ERR_INVALID_ARGUMENT;
        };
        let text = if explicit {
            wrapper.session.commit_selected().or_else(|| wrapper.session.commit_current())
        } else {
            wrapper.session.commit_current()
        };
        let Some(text) = text else { return GLINT_ERR_NOT_FOUND };
        wrapper.pending_commit = Some(text);
        let _ = wrapper.session.take_commit();
        wrapper.edit_cursor = 0;
        GLINT_OK
    })
}

#[no_mangle]
pub extern "C" fn glint_session_take_commit(session: *mut GlintSession) -> *mut c_char {
    catch_ptr(|| {
        if session.is_null() {
            return std::ptr::null_mut();
        }
        let wrapper = unsafe { &mut *session };
        if wrapper.pending_commit.is_none() {
            if let Some(commit) = wrapper.session.take_commit() {
                wrapper.pending_commit = Some(commit);
            }
        }
        match wrapper.pending_commit.take() {
            Some(text) => to_c_string(&text),
            None => std::ptr::null_mut(),
        }
    })
}

#[no_mangle]
pub extern "C" fn glint_session_cancel(session: *mut GlintSession, now_ms: u64) -> i32 {
    catch_int(|| {
        if session.is_null() {
            return -GLINT_ERR_INVALID_ARGUMENT;
        }
        let wrapper = unsafe { &mut *session };
        if wrapper.session.cancel(now_ms) {
            if let Some(commit) = wrapper.session.take_commit() {
                wrapper.pending_commit = Some(commit);
            }
            let len = wrapper.session.raw().chars().count();
            wrapper.edit_cursor = if len == 0 {
                0
            } else {
                wrapper.edit_cursor.min(len)
            };
            1
        } else {
            0
        }
    })
}

#[no_mangle]
pub extern "C" fn glint_session_generation(session: *const GlintSession) -> u64 {
    catch_unwind(AssertUnwindSafe(|| {
        if session.is_null() {
            return 0;
        }
        let wrapper = unsafe { &*session };
        wrapper.session.generation()
    }))
    .unwrap_or(0)
}

#[no_mangle]
pub extern "C" fn glint_session_switch_key_count(session: *const GlintSession) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if session.is_null() {
            return 0;
        }
        let wrapper = unsafe { &*session };
        wrapper.session.config().switch_keys_raw.len() as i32
    }))
    .unwrap_or(0)
}

#[no_mangle]
pub extern "C" fn glint_session_switch_key(
    session: *const GlintSession,
    index: usize,
) -> *mut c_char {
    catch_ptr(|| {
        if session.is_null() {
            return std::ptr::null_mut();
        }
        let wrapper = unsafe { &*session };
        match wrapper.session.config().switch_keys_raw.get(index) {
            Some(s) => to_c_string(s),
            None => std::ptr::null_mut(),
        }
    })
}

// ---------------------------------------------------------------------------
// W1 theme resolve/export extended additively for the W6 addon: palette,
// accent detection and low-key glow parameters (full ThemeManager is W5).
// ---------------------------------------------------------------------------

fn read_glint_config_text() -> Option<String> {
    let path = std::env::var("GLINT_IME_CONFIG")
        .ok()
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(default_config_path);
    std::fs::read_to_string(path).ok()
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_quote = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' && in_quote {
            escaped = true;
            continue;
        }
        if ch == '"' {
            in_quote = !in_quote;
            continue;
        }
        if ch == '#' && !in_quote {
            return &line[..idx];
        }
    }
    line
}

fn unquote_value(value: &str) -> String {
    let v = value.trim();
    if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
        v[1..v.len() - 1].to_string()
    } else {
        v.to_string()
    }
}

fn parse_bool_text(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn theme_setting(key: &str) -> Option<String> {
    let text = read_glint_config_text()?;
    let mut section = String::new();
    for raw_line in text.lines() {
        let line = strip_toml_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_ascii_lowercase();
            continue;
        }
        let Some((lhs, rhs)) = line.split_once('=') else {
            continue;
        };
        let k = lhs.trim().to_ascii_lowercase();
        let full = if section.is_empty() {
            k.clone()
        } else {
            format!("{section}.{k}")
        };
        if full == format!("theme.{key}") || (section.is_empty() && k == key) {
            return Some(unquote_value(rhs.trim()));
        }
    }
    None
}

fn env_override_bool(name: &str) -> Option<bool> {
    std::env::var(name).ok().and_then(|v| parse_bool_text(&v))
}

fn env_override_u64(name: &str) -> Option<u64> {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<i64>().ok())
        .map(|v| v.max(0) as u64)
}

fn env_override_f64(name: &str) -> Option<f64> {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<f64>().ok())
}

fn ini_value(text: &str, section: &str, key: &str) -> Option<String> {
    let want_section = section.to_ascii_lowercase();
    let want_key = key.to_ascii_lowercase();
    let mut current = String::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            current = line[1..line.len() - 1].trim().to_ascii_lowercase();
            continue;
        }
        if current != want_section {
            continue;
        }
        if let Some((lhs, rhs)) = line.split_once('=') {
            if lhs.trim().to_ascii_lowercase() == want_key {
                return Some(rhs.trim().to_string());
            }
        }
    }
    None
}

fn xdg_config_file(relative: &str) -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("XDG_CONFIG_HOME") {
        if !dir.is_empty() {
            let p = PathBuf::from(dir).join(relative);
            if p.exists() {
                return Some(p);
            }
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() {
            let p = PathBuf::from(home).join(".config").join(relative);
            if p.exists() {
                return Some(p);
            }
        }
    }
    None
}

fn kdeglobals_value(section: &str, key: &str) -> Option<String> {
    let path = xdg_config_file("kdeglobals")?;
    let text = std::fs::read_to_string(path).ok()?;
    ini_value(&text, section, key)
}

fn validate_color(value: &str) -> Option<String> {
    let t = value.trim();
    if t.len() == 7 && t.starts_with('#') && t[1..].chars().all(|c| c.is_ascii_hexdigit()) {
        return Some(t.to_ascii_lowercase());
    }
    let parts: Vec<&str> = t.split(',').collect();
    if parts.len() == 3 {
        let mut out = Vec::with_capacity(3);
        for p in parts {
            let n = p.trim().parse::<u16>().ok()?;
            if n > 255 {
                return None;
            }
            out.push(format!("{n:02x}"));
        }
        return Some(format!("#{}{}{}", out[0], out[1], out[2]));
    }
    None
}

fn detect_accent_color() -> String {
    if let Ok(v) = std::env::var("GLINT_THEME_ACCENT") {
        if let Some(c) = validate_color(&v) {
            return c;
        }
    }
    if let Some(v) = kdeglobals_value("General", "AccentColor") {
        if let Some(c) = validate_color(&v) {
            return c;
        }
    }
    if let Some(v) = kdeglobals_value("Colors:Selection", "BackgroundNormal") {
        if let Some(c) = validate_color(&v) {
            return c;
        }
    }
    "#3daee9".to_string()
}

fn sanitize_theme_id(input: Option<&str>) -> String {
    let raw = input.unwrap_or("").trim();
    if raw.is_empty() || raw.eq_ignore_ascii_case("auto") {
        if let Ok(v) = std::env::var("GLINT_THEME_BASE") {
            if v.to_ascii_lowercase().contains("dark") {
                return "breeze-dark".to_string();
            }
            if v.to_ascii_lowercase().contains("light") {
                return "breeze-light".to_string();
            }
        }
        for key in ["KDE_COLOR_SCHEME", "COLORSCHEME", "GTK_THEME"] {
            if let Ok(v) = std::env::var(key) {
                if v.to_ascii_lowercase().contains("dark") {
                    return "breeze-dark".to_string();
                }
            }
        }
        if let Some(scheme) = kdeglobals_value("General", "ColorScheme") {
            if scheme.to_ascii_lowercase().contains("dark") {
                return "breeze-dark".to_string();
            }
            if scheme.to_ascii_lowercase().contains("light") || scheme.eq_ignore_ascii_case("breeze") {
                return "breeze-light".to_string();
            }
        }
        if let Some(bg) = kdeglobals_value("Colors:Window", "BackgroundNormal") {
            if let Some(hex) = validate_color(&bg) {
                let r = u8::from_str_radix(&hex[1..3], 16).unwrap_or(255);
                let g = u8::from_str_radix(&hex[3..5], 16).unwrap_or(255);
                let b = u8::from_str_radix(&hex[5..7], 16).unwrap_or(255);
                let lum = (r as u32 * 299 + g as u32 * 587 + b as u32 * 114) / 1000;
                if lum < 128 {
                    return "breeze-dark".to_string();
                }
            }
        }
        return "breeze-light".to_string();
    }
    let lower = raw.to_ascii_lowercase();
    if lower.contains("dark") {
        return "breeze-dark".to_string();
    }
    if lower.contains("light") || lower == "breeze" {
        return "breeze-light".to_string();
    }
    if raw
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        raw.to_string()
    } else {
        "breeze-light".to_string()
    }
}

fn palette_for(id: &str) -> glint_theme::ResolvedPalette {
    use glint_theme::{ThemeManager, ThemeProvider, ThemeSpec, SystemThemeSource};
    let provider = ThemeProvider::from_data_home(
        glint_core::config::default_data_dir().parent().unwrap_or(Path::new(".")));
    let mut manager = ThemeManager::new(provider, SystemThemeSource::from_env());
    let preset = match id {
        "glint-sakura" => Some(include_str!("../../../themes/glint-sakura.toml")),
        "glint-ember" => Some(include_str!("../../../themes/glint-ember.toml")),
        _ => None,
    };
    if let Some(spec) = preset.and_then(|s| ThemeSpec::parse_toml(s).ok()) {
        manager.select_spec(spec);
    } else {
        manager.select(match id {
            "breeze-dark" => "glint-breeze-dark",
            "breeze-light" => "glint-breeze-light",
            other => other,
        });
    }
    let mut palette = manager.resolve().palette;
    if id.starts_with("breeze-") {
        if let Ok(accent) = glint_theme::Color::parse_hex(&detect_accent_color()) {
            palette.accent = accent;
        }
    }
    palette
}

/// The renderer supplies cached settings, so animation frames do no disk I/O.
#[no_mangle]
pub extern "C" fn glint_glow_alpha(elapsed: u64, duration: u16, intensity: f64) -> f64 {
    catch_unwind(AssertUnwindSafe(|| {
        use glint_theme::{GlowParams, GlowSpec, Color};
        let spec = GlowSpec { duration_ms: duration, intensity: intensity as f32, enabled: true };
        let glow = GlowParams::new(&spec, false, Color::rgb(0,0,0));
        if glow.can_animate(false) { glow.alpha_at(elapsed) as f64 } else { 0.0 }
    }))
    .unwrap_or(0.0)
}

struct GlowSettings {
    enabled: bool,
    duration_ms: u64,
    intensity: f64,
    reduce_motion: bool,
}

fn glow_settings() -> GlowSettings {
    let mut s = GlowSettings {
        enabled: true,
        duration_ms: 150,
        intensity: 0.15,
        reduce_motion: false,
    };
    if let Some(v) = theme_setting("glow_enabled") {
        if let Some(b) = parse_bool_text(&v) {
            s.enabled = b;
        }
    }
    if let Some(v) = theme_setting("glow_duration_ms") {
        if let Ok(n) = v.parse::<i64>() {
            s.duration_ms = n.clamp(120, 180) as u64;
        }
    }
    if let Some(v) = theme_setting("glow_intensity") {
        if let Ok(n) = v.parse::<f64>() {
            s.intensity = n.clamp(0.0, 0.35);
        }
    }
    if let Some(v) = theme_setting("reduce_motion") {
        if let Some(b) = parse_bool_text(&v) {
            s.reduce_motion = b;
        }
    }
    if let Some(b) = env_override_bool("GLINT_GLOW_ENABLED") {
        s.enabled = b;
    }
    if let Some(n) = env_override_u64("GLINT_GLOW_DURATION_MS") {
        s.duration_ms = n.clamp(120, 180);
    }
    if let Some(n) = env_override_f64("GLINT_GLOW_INTENSITY") {
        s.intensity = n.clamp(0.0, 0.35);
    }
    if let Some(b) = env_override_bool("GLINT_REDUCE_MOTION") {
        s.reduce_motion = b;
    }
    if let Some(b) = env_override_bool("GLINT_MOTION_REDUCE") {
        s.reduce_motion = b;
    }
    s
}

fn system_motion_reduced() -> bool {
    if env_override_bool("GLINT_REDUCE_MOTION") == Some(true)
        || env_override_bool("GLINT_MOTION_REDUCE") == Some(true)
    {
        return true;
    }
    if let Ok(v) = std::env::var("GTK_ENABLE_ANIMATIONS") {
        if parse_bool_text(&v) == Some(false) || v.trim() == "0" {
            return true;
        }
    }
    if let Some(path) = xdg_config_file("gtk-3.0/settings.ini") {
        if let Ok(text) = std::fs::read_to_string(path) {
            if let Some(v) = ini_value(&text, "Settings", "gtk-enable-animations") {
                if parse_bool_text(&v) == Some(false) || v.trim() == "0" {
                    return true;
                }
            }
        }
    }
    if let Some(v) = kdeglobals_value("KDE", "AnimationDurationFactor") {
        if let Ok(n) = v.trim().parse::<f64>() {
            if n <= 0.0 {
                return true;
            }
        }
    }
    if let Some(v) = kdeglobals_value("General", "AnimationDurationFactor") {
        if let Ok(n) = v.trim().parse::<f64>() {
            if n <= 0.0 {
                return true;
            }
        }
    }
    false
}

#[no_mangle]
pub extern "C" fn glint_theme_resolve(theme_id: *const c_char) -> *mut c_char {
    catch_ptr(|| {
        let raw = cstr_to_string(theme_id);
        let resolved = sanitize_theme_id(raw.as_deref());
        to_c_string(&resolved)
    })
}

#[no_mangle]
pub extern "C" fn glint_theme_color(theme_id: *const c_char, role: *const c_char) -> *mut c_char {
    catch_ptr(|| {
        let raw = cstr_to_string(theme_id);
        let resolved = sanitize_theme_id(raw.as_deref());
        let Some(role_raw) = cstr_to_string(role) else {
            return std::ptr::null_mut();
        };
        let palette = palette_for(&resolved);
        let value = match role_raw.trim().to_ascii_lowercase().as_str() {
            "background" => Some(palette.background.to_rgb_hex()),
            "foreground" => Some(palette.foreground.to_rgb_hex()),
            "accent" => Some(palette.accent.to_rgb_hex()),
            "selection" => Some(palette.selection_background.to_rgb_hex()),
            "selection_text" => Some(palette.selection_foreground.to_rgb_hex()),
            "highlight" => Some(palette.highlight.to_rgb_hex()),
            "border" => Some(palette.border.to_rgb_hex()),
            _ => None,
        };
        match value {
            Some(v) => to_c_string(&v),
            None => std::ptr::null_mut(),
        }
    })
}

#[no_mangle]
pub extern "C" fn glint_theme_glow_enabled(_theme_id: *const c_char) -> i32 {
    catch_int(|| if glow_settings().enabled { 1 } else { 0 })
}

#[no_mangle]
pub extern "C" fn glint_theme_glow_duration_ms(_theme_id: *const c_char) -> i32 {
    catch_int(|| glow_settings().duration_ms as i32)
}

#[no_mangle]
pub extern "C" fn glint_theme_glow_intensity(_theme_id: *const c_char) -> f64 {
    catch_unwind(AssertUnwindSafe(|| glow_settings().intensity)).unwrap_or(0.0)
}

#[no_mangle]
pub extern "C" fn glint_theme_motion_reduced() -> i32 {
    catch_int(|| {
        if glow_settings().reduce_motion || system_motion_reduced() {
            1
        } else {
            0
        }
    })
}

#[no_mangle]
pub extern "C" fn glint_theme_can_animate(motion_reduced: i32, _theme_id: *const c_char) -> i32 {
    catch_int(|| {
        if motion_reduced != 0 || glow_settings().reduce_motion || system_motion_reduced() {
            return 0;
        }
        let s = glow_settings();
        if s.enabled && s.intensity > 0.0 && s.duration_ms >= 120 {
            1
        } else {
            0
        }
    })
}

#[no_mangle]
pub extern "C" fn glint_theme_export_fcitx5(
    theme_id: *const c_char,
    target_dir: *const c_char,
) -> *mut c_char {
    catch_ptr(|| {
        let raw = cstr_to_string(theme_id);
        let resolved = sanitize_theme_id(raw.as_deref());
        let Some(dir) = cstr_to_string(target_dir) else {
            return std::ptr::null_mut();
        };
        if dir.is_empty() {
            return std::ptr::null_mut();
        }
        let dir_path = PathBuf::from(dir);
        if std::fs::create_dir_all(&dir_path).is_err() {
            return std::ptr::null_mut();
        }
        let palette = palette_for(&resolved);
        let glow = glow_settings();
        let motion_reduced = glow.reduce_motion || system_motion_reduced();
        let content = format!(
            "# Generated deterministically by Glint IME v0.1 (theme: {resolved})\n\
             # Do not edit; regenerate from glint_theme_export_fcitx5.\n\
             [Metadata]\n\
             Name=Glint {resolved}\n\
             Version=0.1\n\
             Author=Glint IME\n\
             Description=Glint IME Breeze palette (accent-aware)\n\
             ScaleWithDPI=True\n\
             [InputPanel]\n\
             NormalColor={foreground}\n\
             HighlightColor=#ffffff\n\
             [InputPanel/Background]\n\
             Color={bg}\n\
             BorderColor={border}\n\
             BorderWidth=1\n\
             [InputPanel/Highlight]\n\
             Color={highlight}\n\
             [Menu/Background]\n\
             Color={bg}\n\
             BorderColor={border}\n\
             BorderWidth=1\n\
             [Menu/Highlight]\n\
             Color={highlight}\n\
             [Palette]\n\
             NormalBackground={bg}\n\
             NormalForeground={foreground}\n\
             HighlightBackground={highlight}\n\
             HighlightForeground={foreground}\n\
             Border={border}\n\
             Accent={accent}\n\
             [Glint]\n\
             Id={resolved}\n\
             Accent={accent}\n\
             GlowEnabled={glow_enabled}\n\
             GlowDurationMs={glow_duration}\n\
             GlowIntensity={glow_intensity:.2}\n\
             ReduceMotion={reduce_motion}\n",
            foreground = palette.foreground.to_rgb_hex(),
            bg = palette.background.to_rgb_hex(),
            border = palette.border.to_rgb_hex(),
            highlight = palette.highlight.to_rgb_hex(),
            accent = palette.accent.to_rgb_hex(),
            glow_enabled = if glow.enabled { 1 } else { 0 },
            glow_duration = glow.duration_ms,
            glow_intensity = glow.intensity,
            reduce_motion = if motion_reduced { 1 } else { 0 },
        );
        let path = dir_path.join("theme.conf");
        if std::fs::write(&path, content).is_err() {
            return std::ptr::null_mut();
        }
        to_c_string(&path.display().to_string())
    })
}

// ---------------------------------------------------------------------------
// Tests exercising the C ABI directly (no C compiler needed)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    // Serializes tests that mutate theme/glow process environment variables.
    static THEME_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "glint-ffi-test-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn as_c(s: &str) -> CString {
        CString::new(s).unwrap()
    }

    fn take_string(ptr: *mut c_char) -> Option<String> {
        if ptr.is_null() {
            return None;
        }
        let s = unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned();
        glint_string_free(ptr);
        Some(s)
    }

    #[test]
    fn version_and_error_strings() {
        assert_eq!(glint_abi_version(), 1);
        let v = unsafe { CStr::from_ptr(glint_version()) };
        assert_eq!(v.to_str().unwrap(), env!("CARGO_PKG_VERSION"));
        assert!(!unsafe { CStr::from_ptr(glint_error_string(GLINT_ERR_CONFIG)) }
            .to_str()
            .unwrap()
            .is_empty());
    }

    #[test]
    fn null_session_is_handled_without_panic() {
        assert_eq!(
            glint_session_key(std::ptr::null_mut(), std::ptr::null(), 0, 0),
            -GLINT_ERR_INVALID_ARGUMENT
        );
        assert_eq!(glint_session_poll(std::ptr::null_mut(), 0), -GLINT_ERR_INVALID_ARGUMENT);
        assert!(glint_session_preedit(std::ptr::null()).is_null());
        glint_session_free(std::ptr::null_mut());
    }

    #[test]
    fn c_abi_flow_falls_back_without_assets_and_cancel_restores_raw() {
        let dir = temp_dir("flow");
        let cfg_path = dir.join("config.toml");
        std::fs::write(
            &cfg_path,
            "[model]\nlib_path = \"/nonexistent/lib.so\"\nmodel_dir = \"/nonexistent/model\"\n[conversion]\ndeadline_ms = 2000\n[history]\nenabled = false\n",
        )
        .unwrap();
        let cfg_c = as_c(&cfg_path.display().to_string());
        let session = glint_session_new(cfg_c.as_ptr());
        assert!(!session.is_null());
        // Type "kyou" then space.
        for ch in "kyou".chars() {
            let key = as_c(&ch.to_string());
            assert_eq!(
                glint_session_key(session, key.as_ptr(), 0, 100),
                GLINT_KEY_HANDLED
            );
        }
        let preedit = take_string(glint_session_preedit(session)).unwrap();
        assert_eq!(preedit, "きょう");
        let space = as_c("space");
        assert_eq!(
            glint_session_key(session, space.as_ptr(), 0, 200),
            GLINT_KEY_HANDLED
        );
        // Poll non-blocking until candidates appear.
        let mut events = 0;
        for i in 0..200 {
            events |= glint_session_poll(session, 200 + i * 10);
            if glint_session_candidate_count(session) > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(events & 2 != 0, "fallback event expected, got {events}");
        assert!(glint_session_candidate_count(session) >= 2);
        let surface0 = take_string(glint_session_candidate_surface(session, 0)).unwrap();
        assert!(!surface0.is_empty());
        // Cancel restores original raw preedit.
        let esc = as_c("escape");
        assert_eq!(
            glint_session_key(session, esc.as_ptr(), 0, 2500),
            GLINT_KEY_HANDLED
        );
        assert_eq!(take_string(glint_session_preedit(session)).unwrap(), "kyou");
        assert_eq!(glint_session_candidate_count(session), 0);
        // Type again, convert, select and commit via explicit API.
        for ch in "kyou".chars() {
            let key = as_c(&ch.to_string());
            glint_session_key(session, key.as_ptr(), 0, 3000);
        }
        glint_session_key(session, space.as_ptr(), 0, 3100);
        for i in 0..200 {
            glint_session_poll(session, 3100 + i * 10);
            if glint_session_candidate_count(session) > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(glint_session_candidate_count(session) > 0);
        assert_eq!(glint_session_select(session, 0), GLINT_OK);
        assert_eq!(glint_session_commit_selected(session), GLINT_OK);
        let committed = take_string(glint_session_take_commit(session)).unwrap();
        assert!(!committed.is_empty());
        assert!(take_string(glint_session_take_commit(session)).is_none());
        glint_session_free(session);
    }

    #[test]
    fn protected_and_switch_key_abi() {
        let dir = temp_dir("protected");
        let cfg_path = dir.join("config.toml");
        std::fs::write(&cfg_path, "[keys]\nswitch_keys = [\"Shift+Space\"]\n[history]\nenabled = false\n").unwrap();
        let cfg_c = as_c(&cfg_path.display().to_string());
        let session = glint_session_new(cfg_c.as_ptr());
        assert_eq!(glint_session_switch_key_count(session), 1);
        let sw = take_string(glint_session_switch_key(session, 0)).unwrap();
        assert_eq!(sw, "Shift+Space");
        assert_eq!(glint_session_set_protected(session, 1), GLINT_OK);
        assert_eq!(glint_session_classify(session), 4);
        assert_eq!(glint_session_classify_pointer(session, std::ptr::null()), 4);
        let key = as_c("a");
        assert_eq!(glint_session_key(session, key.as_ptr(), 0, 0), 0);
        assert_eq!(take_string(glint_session_preedit(session)).unwrap(), "");
        glint_session_set_protected(session, 0);
        // Shift+Space switch from composing empty -> direct.
        let space = as_c("space");
        assert_eq!(glint_session_key(session, space.as_ptr(), 1, 10), 1);
        assert_eq!(glint_session_get_mode(session), GLINT_MODE_DIRECT);
        glint_session_free(session);
    }

    #[test]
    fn config_reload_abi_keeps_old_config_on_error() {
        let dir = temp_dir("reload");
        let cfg_path = dir.join("config.toml");
        std::fs::write(&cfg_path, "[keys]\nswitch_keys = [\"Shift+Space\"]\n[history]\nenabled = false\n").unwrap();
        let cfg_c = as_c(&cfg_path.display().to_string());
        let session = glint_session_new(cfg_c.as_ptr());
        assert!(!session.is_null());
        assert_eq!(glint_session_switch_key_count(session), 1);
        assert_eq!(
            take_string(glint_session_switch_key(session, 0)).unwrap(),
            "Shift+Space"
        );

        std::fs::write(
            &cfg_path,
            "[keys]\nswitch_keys = [\"Ctrl+Alt+Space\"]\n[conversion]\ndeadline_ms = 400\n[history]\nenabled = false\n",
        )
        .unwrap();
        assert_eq!(
            glint_session_reload_config(session, cfg_c.as_ptr()),
            GLINT_OK
        );
        assert_eq!(
            take_string(glint_session_switch_key(session, 0)).unwrap(),
            "Ctrl+Alt+Space"
        );

        // Invalid syntax must return GLINT_ERR_CONFIG and keep the old config.
        std::fs::write(&cfg_path, "[keys\nbroken").unwrap();
        assert_eq!(
            glint_session_reload_config(session, cfg_c.as_ptr()),
            GLINT_ERR_CONFIG
        );
        assert_eq!(
            take_string(glint_session_switch_key(session, 0)).unwrap(),
            "Ctrl+Alt+Space"
        );
        glint_session_free(session);
    }

    #[test]
    fn theme_resolve_and_export_deterministic() {
        let _guard = lock_unpoisoned(&THEME_ENV_LOCK);
        let resolved = take_string(glint_theme_resolve(CString::new("auto").unwrap().as_ptr())).unwrap();
        assert!(resolved == "breeze-light" || resolved == "breeze-dark");
        let dir = temp_dir("theme");
        let target = as_c(&dir.display().to_string());
        let id = as_c("breeze-dark");
        let p1 = take_string(glint_theme_export_fcitx5(id.as_ptr(), target.as_ptr())).unwrap();
        let content1 = std::fs::read_to_string(&p1).unwrap();
        let p2 = take_string(glint_theme_export_fcitx5(id.as_ptr(), target.as_ptr())).unwrap();
        let content2 = std::fs::read_to_string(&p2).unwrap();
        assert_eq!(p1, p2);
        assert_eq!(content1, content2);
        assert!(content1.contains("Id=breeze-dark"));
    }

    #[test]
    fn switch_key_sanitization_conflict_and_reload() {
        let dir = temp_dir("switch");
        let cfg_path = dir.join("config.toml");
        std::fs::write(
            &cfg_path,
            "[keys]\nswitch_keys = [\"Space\", \"Shift+Space\", \"Shift+Space\", \"Bogus+Key\", \"Ctrl+Space\"]\n[history]\nenabled = false\n[model]\nlib_path = \"/nonexistent/lib.so\"\nmodel_dir = \"/nonexistent/model\"\n",
        )
        .unwrap();
        let cfg_c = as_c(&cfg_path.display().to_string());
        let session = glint_session_new(cfg_c.as_ptr());
        assert!(!session.is_null());
        let warnings = glint_session_config_warning_count(session);
        assert!(warnings >= 3, "expected conflict/invalid warnings, got {warnings}");
        assert_eq!(glint_session_switch_key_count(session), 2);
        assert_eq!(
            take_string(glint_session_switch_key(session, 0)).unwrap(),
            "Shift+Space"
        );
        assert_eq!(
            take_string(glint_session_switch_key(session, 1)).unwrap(),
            "Ctrl+Space"
        );
        let space = as_c("space");
        let key_a = as_c("a");
        let esc = as_c("escape");
        assert_eq!(glint_session_get_mode(session), 2); // composing
        // Plain "Space" was rejected; Shift+Space toggles to Direct.
        assert_eq!(glint_session_key(session, space.as_ptr(), 1, 10), 1);
        assert_eq!(glint_session_get_mode(session), 1);
        // Ctrl+Space toggles back to Composing from Direct.
        assert_eq!(glint_session_key(session, space.as_ptr(), 2, 20), 1);
        assert_eq!(glint_session_get_mode(session), 2);
        // Modifier superset of configured switch key is never swallowed.
        assert_eq!(glint_session_key(session, space.as_ptr(), 3, 30), 0);
        assert_eq!(glint_session_get_mode(session), 2);
        // Plain space with no composition is application input.
        assert_eq!(glint_session_key(session, space.as_ptr(), 0, 40), 0);
        // Plain space after composing triggers conversion, not a switch.
        assert_eq!(glint_session_key(session, key_a.as_ptr(), 0, 50), 1);
        assert_eq!(glint_session_key(session, space.as_ptr(), 0, 60), 1);
        assert_eq!(glint_session_has_pending_work(session), 1);
        assert_eq!(glint_session_key(session, esc.as_ptr(), 0, 70), 1);
        assert_eq!(take_string(glint_session_preedit(session)).unwrap(), "a");
        assert_eq!(glint_session_key(session, esc.as_ptr(), 0, 80), 1);
        assert_eq!(take_string(glint_session_preedit(session)).unwrap(), "");
        // Idle Escape passes through.
        assert_eq!(glint_session_key(session, esc.as_ptr(), 0, 90), 0);

        // Live reload changes the configured switch key.
        std::fs::write(
            &cfg_path,
            "[keys]\nswitch_keys = [\"Ctrl+Alt+Space\"]\n[history]\nenabled = false\n[model]\nlib_path = \"/nonexistent/lib.so\"\nmodel_dir = \"/nonexistent/model\"\n",
        )
        .unwrap();
        assert_eq!(glint_session_reload_config(session, cfg_c.as_ptr()), GLINT_OK);
        assert_eq!(glint_session_switch_key_count(session), 1);
        // Old Shift+Space no longer switches and is passed through.
        assert_eq!(glint_session_key(session, space.as_ptr(), 1, 100), 0);
        assert_eq!(glint_session_get_mode(session), 2);
        // New Ctrl+Alt+Space toggles.
        assert_eq!(glint_session_key(session, space.as_ptr(), 6, 110), 1);
        assert_eq!(glint_session_get_mode(session), 1);
        glint_session_free(session);

        // Unmodified-only switch config is rejected so text input is never lost.
        let cfg2 = dir.join("unmodified.toml");
        std::fs::write(
            &cfg2,
            "[keys]\nswitch_keys = [\"Space\"]\n[history]\nenabled = false\n[model]\nlib_path = \"/nonexistent/lib.so\"\nmodel_dir = \"/nonexistent/model\"\n",
        )
        .unwrap();
        let cfg2_c = as_c(&cfg2.display().to_string());
        let session2 = glint_session_new(cfg2_c.as_ptr());
        assert_eq!(glint_session_switch_key_count(session2), 0);
        assert_eq!(glint_session_key(session2, key_a.as_ptr(), 0, 10), 1);
        assert_eq!(glint_session_key(session2, space.as_ptr(), 0, 20), 1);
        glint_session_free(session2);
    }

    #[test]
    fn mid_input_editing_cursor_and_delete() {
        let dir = temp_dir("edit");
        let cfg_path = dir.join("config.toml");
        std::fs::write(
            &cfg_path,
            "[history]\nenabled = false\n[model]\nlib_path = \"/nonexistent/lib.so\"\nmodel_dir = \"/nonexistent/model\"\n",
        )
        .unwrap();
        let cfg_c = as_c(&cfg_path.display().to_string());
        let session = glint_session_new(cfg_c.as_ptr());
        assert!(!session.is_null());
        let send = |name: &str, mods: u32, t: u64| -> i32 {
            let c = as_c(name);
            glint_session_key(session, c.as_ptr(), mods, t)
        };
        for ch in "kyou".chars() {
            assert_eq!(send(&ch.to_string(), 0, 10), 1);
        }
        assert_eq!(take_string(glint_session_preedit(session)).unwrap(), "きょう");
        assert_eq!(glint_session_cursor(session), 4);
        assert_eq!(glint_session_preedit_cursor(session), 9);
        assert_eq!(send("left", 0, 20), 1);
        assert_eq!(glint_session_cursor(session), 3);
        assert_eq!(glint_session_preedit_cursor(session), 6);
        assert_eq!(send("right", 0, 30), 1);
        assert_eq!(glint_session_cursor(session), 4);
        assert_eq!(send("home", 0, 40), 1);
        assert_eq!(glint_session_cursor(session), 0);
        assert_eq!(glint_session_preedit_cursor(session), 0);
        assert_eq!(send("right", 0, 50), 1);
        assert_eq!(send("right", 0, 60), 1);
        assert_eq!(glint_session_cursor(session), 2);
        // Insert mid-string: "kyou" with 'a' at raw index 2 -> "kyaou".
        assert_eq!(send("a", 0, 70), 1);
        assert_eq!(glint_session_cursor(session), 3);
        assert_eq!(take_string(glint_session_preedit(session)).unwrap(), "きゃおう");
        // Backspace mid-string removes the inserted char.
        assert_eq!(send("backspace", 0, 80), 1);
        assert_eq!(glint_session_cursor(session), 2);
        assert_eq!(take_string(glint_session_preedit(session)).unwrap(), "きょう");
        // Delete removes the char at the cursor ("o").
        assert_eq!(send("delete", 0, 90), 1);
        assert_eq!(glint_session_cursor(session), 2);
        assert_eq!(take_string(glint_session_preedit(session)).unwrap(), "きゅ");
        assert_eq!(send("end", 0, 100), 1);
        assert_eq!(glint_session_cursor(session), 3);
        assert_eq!(glint_session_preedit_cursor(session), 6);
        assert_eq!(send("home", 0, 110), 1);
        assert_eq!(glint_session_preedit_cursor(session), 0);
        // Modifier+edit key passes through instead of editing.
        assert_eq!(send("delete", 2, 115), 0);
        // Clear composition with Escape twice.
        assert_eq!(send("escape", 0, 120), 1);
        assert_eq!(send("escape", 0, 130), 1);
        assert_eq!(take_string(glint_session_preedit(session)).unwrap(), "");

        // Literal URL/code editing mirrors raw characters.
        for ch in "https://example.invalid/abc".chars() {
            assert_eq!(send(&ch.to_string(), 0, 200), 1);
        }
        let raw = "https://example.invalid/abc";
        assert_eq!(take_string(glint_session_preedit(session)).unwrap(), raw);
        assert_eq!(glint_session_cursor(session), raw.chars().count());
        for _ in 0..raw.chars().count() - 4 {
            assert_eq!(send("left", 0, 210), 1);
        }
        assert_eq!(glint_session_cursor(session), 4);
        assert_eq!(glint_session_preedit_cursor(session), 4);
        assert_eq!(send("x", 0, 220), 1);
        assert_eq!(
            take_string(glint_session_preedit(session)).unwrap(),
            "httpxs://example.invalid/abc"
        );
        assert_eq!(send("backspace", 0, 230), 1);
        assert_eq!(take_string(glint_session_preedit(session)).unwrap(), raw);
        assert_eq!(send("delete", 0, 240), 1);
        assert_eq!(
            take_string(glint_session_preedit(session)).unwrap(),
            "http://example.invalid/abc"
        );
        assert_eq!(send("home", 0, 250), 1);
        assert_eq!(glint_session_preedit_cursor(session), 0);
        assert_eq!(send("end", 0, 260), 1);
        assert_eq!(
            glint_session_preedit_cursor(session),
            take_string(glint_session_preedit(session)).unwrap().len() as i32
        );
        glint_session_free(session);
    }

    #[test]
    fn stale_result_discarded_after_typing_continues_ffi() {
        let dir = temp_dir("stale");
        let cfg_path = dir.join("config.toml");
        std::fs::write(
            &cfg_path,
            "[conversion]\ndeadline_ms = 800\n[history]\nenabled = false\n[model]\nlib_path = \"/nonexistent/lib.so\"\nmodel_dir = \"/nonexistent/model\"\n",
        )
        .unwrap();
        let cfg_c = as_c(&cfg_path.display().to_string());
        let session = glint_session_new(cfg_c.as_ptr());
        for ch in "kyo".chars() {
            let c = as_c(&ch.to_string());
            assert_eq!(glint_session_key(session, c.as_ptr(), 0, 10), 1);
        }
        let space = as_c("space");
        assert_eq!(glint_session_key(session, space.as_ptr(), 0, 20), 1);
        let gen_after_trigger = glint_session_generation(session);
        let u = as_c("u");
        assert_eq!(glint_session_key(session, u.as_ptr(), 0, 30), 1);
        assert_eq!(take_string(glint_session_preedit(session)).unwrap(), "きょう");
        let mut events = 0;
        for i in 0..200 {
            events |= glint_session_poll(session, 40 + i * 5);
            if events & 4 != 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(events & 4, 4, "stale generation result should be discarded");
        assert_eq!(glint_session_candidate_count(session), 0);
        assert_eq!(take_string(glint_session_preedit(session)).unwrap(), "きょう");
        assert!(glint_session_generation(session) >= gen_after_trigger);
        glint_session_free(session);
    }

    #[test]
    fn protected_blocks_composition_and_history_ffi() {
        use glint_core::conversion::UnavailableAdapter;
        use glint_core::dictionary::MiniDictionary;
        use glint_core::history::History;
        use glint_core::typo::HeuristicTypo;

        let mut config = Config::default();
        config.history_enabled = true;
        config.history_max_entries = 100;
        config.deadline_ms = 500;
        let session = Session::new(
            config,
            Box::new(UnavailableAdapter::new("missing test lib")),
            Box::new(HeuristicTypo::default()),
            Box::new(MiniDictionary::new()),
            History::in_memory(true, 100),
        );
        let raw = Box::into_raw(Box::new(GlintSession {
            session,
            pending_commit: None,
            config_path: None,
            edit_cursor: 0,
            config_warnings: Vec::new(),
        }));
        let key_a = as_c("a");
        assert_eq!(glint_session_set_protected(raw, 1), GLINT_OK);
        assert_eq!(glint_session_classify(raw), 4);
        assert_eq!(glint_session_key(raw, key_a.as_ptr(), 0, 10), 0);
        assert_eq!(take_string(glint_session_preedit(raw)).unwrap(), "");
        assert_eq!(glint_session_candidate_count(raw), 0);
        assert_eq!(glint_session_commit_selected(raw), GLINT_ERR_NOT_FOUND);
        assert!(glint_session_take_commit(raw).is_null());
        assert_eq!(glint_session_set_protected(raw, 0), GLINT_OK);
        assert_eq!(glint_session_classify(raw), 2);

        // Normal explicit commit records one history entry; protected never does.
        for ch in "kyou".chars() {
            let c = as_c(&ch.to_string());
            assert_eq!(glint_session_key(raw, c.as_ptr(), 0, 20), 1);
        }
        let space = as_c("space");
        assert_eq!(glint_session_key(raw, space.as_ptr(), 0, 30), 1);
        assert_eq!(glint_session_has_pending_work(raw), 1);
        for i in 0..200 {
            glint_session_poll(raw, 40 + i * 5);
            if glint_session_candidate_count(raw) > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(3));
        }
        assert!(glint_session_candidate_count(raw) > 0);
        let entries_before = unsafe { (&*raw).session.history().entries().len() };
        assert_eq!(entries_before, 0);
        assert_eq!(glint_session_select(raw, 0), GLINT_OK);
        assert_eq!(glint_session_commit_selected(raw), GLINT_OK);
        let committed = take_string(glint_session_take_commit(raw)).unwrap();
        assert!(!committed.is_empty());
        let entries_after = unsafe { (&*raw).session.history().entries().len() };
        assert_eq!(entries_after, 1);

        // While protected, keys pass through, composition stays empty and
        // history is untouched.
        assert_eq!(glint_session_set_protected(raw, 1), GLINT_OK);
        assert_eq!(glint_session_key(raw, key_a.as_ptr(), 0, 500), 0);
        assert_eq!(glint_session_key(raw, space.as_ptr(), 0, 510), 0);
        assert_eq!(take_string(glint_session_preedit(raw)).unwrap(), "");
        assert_eq!(glint_session_candidate_count(raw), 0);
        assert_eq!(glint_session_commit_selected(raw), GLINT_ERR_NOT_FOUND);
        let entries_protected = unsafe { (&*raw).session.history().entries().len() };
        assert_eq!(entries_protected, 1);
        glint_session_free(raw);
    }

    #[test]
    fn long_literal_input_and_idle_escape_passthrough() {
        let dir = temp_dir("long");
        let cfg_path = dir.join("config.toml");
        std::fs::write(
            &cfg_path,
            "[conversion]\ndeadline_ms = 800\n[history]\nenabled = false\n[model]\nlib_path = \"/nonexistent/lib.so\"\nmodel_dir = \"/nonexistent/model\"\n",
        )
        .unwrap();
        let cfg_c = as_c(&cfg_path.display().to_string());
        let session = glint_session_new(cfg_c.as_ptr());
        let esc = as_c("escape");
        assert_eq!(glint_session_key(session, esc.as_ptr(), 0, 0), 0);
        let url = "https://example.invalid/very/long/path?alpha=1&beta=2#frag";
        for ch in url.chars() {
            let c = as_c(&ch.to_string());
            let t = std::time::Instant::now();
            assert_eq!(glint_session_key(session, c.as_ptr(), 0, 10), 1);
            assert!(t.elapsed().as_millis() < 100, "key event blocked");
        }
        assert_eq!(take_string(glint_session_preedit(session)).unwrap(), url);
        let space = as_c("space");
        assert_eq!(glint_session_key(session, space.as_ptr(), 0, 20), 1);
        assert!(glint_session_candidate_count(session) > 0);
        let mut found = false;
        for i in 0..glint_session_candidate_count(session) {
            let s = take_string(glint_session_candidate_surface(session, i)).unwrap();
            if s == url {
                found = true;
            }
        }
        assert!(found, "literal URL preserved as fallback candidate");
        assert_eq!(glint_session_key(session, esc.as_ptr(), 0, 30), 1);
        assert_eq!(take_string(glint_session_preedit(session)).unwrap(), url);
        assert_eq!(glint_session_key(session, esc.as_ptr(), 0, 40), 1);
        assert_eq!(take_string(glint_session_preedit(session)).unwrap(), "");

        // Long romaji input (~220 chars) stays bounded and preserved.
        let long: String = "a".repeat(220);
        for ch in long.chars() {
            let c = as_c(&ch.to_string());
            assert_eq!(glint_session_key(session, c.as_ptr(), 0, 100), 1);
        }
        assert_eq!(glint_session_cursor(session), 220);
        let preedit = take_string(glint_session_preedit(session)).unwrap();
        assert_eq!(preedit.chars().count(), 220);
        assert_eq!(glint_session_key(session, space.as_ptr(), 0, 200), 1);
        assert_eq!(glint_session_has_pending_work(session), 1);
        for i in 0..200 {
            glint_session_poll(session, 200 + i * 10);
            if glint_session_candidate_count(session) > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(glint_session_candidate_count(session) > 0);
        glint_session_free(session);
    }

    #[test]
    fn theme_glow_and_theme_switch_does_not_change_input() {
        let _guard = lock_unpoisoned(&THEME_ENV_LOCK);
        let light = as_c("breeze-light");
        let dark = as_c("breeze-dark");
        for role in ["background", "foreground", "accent", "highlight", "border"] {
            let r = as_c(role);
            let c = take_string(glint_theme_color(light.as_ptr(), r.as_ptr())).unwrap();
            assert!(c.starts_with('#') && c.len() == 7, "bad color {role}={c}");
        }
        let unknown = as_c("unknown-role");
        assert!(glint_theme_color(light.as_ptr(), unknown.as_ptr()).is_null());
        let lbg = take_string(glint_theme_color(light.as_ptr(), as_c("background").as_ptr())).unwrap();
        let dbg = take_string(glint_theme_color(dark.as_ptr(), as_c("background").as_ptr())).unwrap();
        assert_ne!(lbg, dbg);

        // Env overrides drive glow parameters and motion reduction.
        std::env::set_var("GLINT_THEME_ACCENT", "#ff0000");
        let accent = take_string(glint_theme_color(dark.as_ptr(), as_c("accent").as_ptr())).unwrap();
        assert_eq!(accent, "#ff0000");
        std::env::remove_var("GLINT_THEME_ACCENT");
        std::env::set_var("GLINT_GLOW_ENABLED", "1");
        std::env::set_var("GLINT_GLOW_DURATION_MS", "999");
        std::env::set_var("GLINT_GLOW_INTENSITY", "9");
        std::env::set_var("GLINT_REDUCE_MOTION", "0");
        let d = dark.as_ptr();
        assert_eq!(glint_theme_glow_enabled(d), 1);
        assert_eq!(glint_theme_glow_duration_ms(d), 180);
        assert!(glint_theme_glow_intensity(d) <= 0.35 && glint_theme_glow_intensity(d) > 0.0);
        assert_eq!(glint_theme_motion_reduced(), 0);
        assert_eq!(glint_theme_can_animate(0, d), 1);
        assert_eq!(glint_theme_can_animate(1, d), 0);
        std::env::set_var("GLINT_GLOW_ENABLED", "0");
        assert_eq!(glint_theme_glow_enabled(d), 0);
        assert_eq!(glint_theme_can_animate(0, d), 0);
        std::env::set_var("GLINT_GLOW_DURATION_MS", "50");
        assert_eq!(glint_theme_glow_duration_ms(d), 120);
        std::env::set_var("GLINT_GLOW_ENABLED", "1");
        std::env::set_var("GLINT_REDUCE_MOTION", "1");
        assert_eq!(glint_theme_motion_reduced(), 1);
        assert_eq!(glint_theme_can_animate(0, d), 0);
        for var in [
            "GLINT_GLOW_ENABLED",
            "GLINT_GLOW_DURATION_MS",
            "GLINT_GLOW_INTENSITY",
            "GLINT_REDUCE_MOTION",
        ] {
            std::env::remove_var(var);
        }

        // Theme changes do not alter input state, candidate order, or keys.
        let dir = temp_dir("theme-session");
        let cfg_path = dir.join("config.toml");
        let cfg_text = |theme_id: &str| {
            format!(
                "[keys]\nswitch_keys = [\"Shift+Space\"]\n[conversion]\ndeadline_ms = 800\n[history]\nenabled = false\n[theme]\nid = \"{theme_id}\"\n[model]\nlib_path = \"/nonexistent/lib.so\"\nmodel_dir = \"/nonexistent/model\"\n"
            )
        };
        std::fs::write(&cfg_path, cfg_text("breeze-light")).unwrap();
        let cfg_c = as_c(&cfg_path.display().to_string());
        let session = glint_session_new(cfg_c.as_ptr());
        for ch in "kyou".chars() {
            let c = as_c(&ch.to_string());
            assert_eq!(glint_session_key(session, c.as_ptr(), 0, 10), 1);
        }
        let space = as_c("space");
        assert_eq!(glint_session_key(session, space.as_ptr(), 0, 20), 1);
        for i in 0..200 {
            glint_session_poll(session, 20 + i * 10);
            if glint_session_candidate_count(session) > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let count = glint_session_candidate_count(session);
        assert!(count >= 2);
        let surfaces_before: Vec<String> = (0..count)
            .map(|i| take_string(glint_session_candidate_surface(session, i)).unwrap())
            .collect();
        let preedit_before = take_string(glint_session_preedit(session)).unwrap();
        let gen_before = glint_session_generation(session);
        let tdir = as_c(&dir.join("export").display().to_string());
        let _ = take_string(glint_theme_export_fcitx5(dark.as_ptr(), tdir.as_ptr()));
        let _ = take_string(glint_theme_export_fcitx5(light.as_ptr(), tdir.as_ptr()));
        assert_eq!(take_string(glint_session_preedit(session)).unwrap(), preedit_before);
        assert_eq!(glint_session_candidate_count(session), count);
        assert_eq!(glint_session_generation(session), gen_before);
        let down = as_c("down");
        assert_eq!(glint_session_key(session, down.as_ptr(), 0, 50), 1);
        assert_eq!(glint_session_selected_index(session), 1);
        // Reload with a different theme id preserves composition/candidates.
        std::fs::write(&cfg_path, cfg_text("breeze-dark")).unwrap();
        assert_eq!(glint_session_reload_config(session, cfg_c.as_ptr()), GLINT_OK);
        assert_eq!(
            take_string(glint_session_theme_id(session)).unwrap(),
            "breeze-dark"
        );
        assert_eq!(take_string(glint_session_preedit(session)).unwrap(), preedit_before);
        assert_eq!(glint_session_candidate_count(session), count);
        assert_eq!(glint_session_selected_index(session), 1);
        let surfaces_after: Vec<String> = (0..count)
            .map(|i| take_string(glint_session_candidate_surface(session, i)).unwrap())
            .collect();
        assert_eq!(surfaces_after, surfaces_before);
        // Switch key behavior is unchanged after theme change.
        assert_eq!(glint_session_key(session, space.as_ptr(), 1, 60), 1);
        assert_eq!(take_string(glint_session_preedit(session)).unwrap(), preedit_before);
        glint_session_free(session);
    }

    #[test]
    fn mode_off_and_direct_pass_through_ffi() {
        let dir = temp_dir("modes");
        let cfg_path = dir.join("config.toml");
        std::fs::write(
            &cfg_path,
            "[keys]\nswitch_keys = [\"Shift+Space\"]\n[history]\nenabled = false\n[model]\nlib_path = \"/nonexistent/lib.so\"\nmodel_dir = \"/nonexistent/model\"\n",
        )
        .unwrap();
        let cfg_c = as_c(&cfg_path.display().to_string());
        let session = glint_session_new(cfg_c.as_ptr());
        assert!(!session.is_null());
        let key_a = as_c("a");
        let key_b = as_c("b");
        let space = as_c("space");
        // Direct mode passes normal keys through untouched.
        assert_eq!(glint_session_set_mode(session, 1), GLINT_OK);
        assert_eq!(glint_session_get_mode(session), 1);
        assert_eq!(glint_session_classify(session), 1);
        assert_eq!(glint_session_key(session, key_a.as_ptr(), 0, 10), 0);
        assert_eq!(take_string(glint_session_preedit(session)).unwrap(), "");
        // Off mode passes through, and the switch key turns composing back on.
        assert_eq!(glint_session_set_mode(session, 0), GLINT_OK);
        assert_eq!(glint_session_get_mode(session), 0);
        assert_eq!(glint_session_classify(session), 0);
        assert_eq!(glint_session_key(session, key_b.as_ptr(), 0, 20), 0);
        assert_eq!(take_string(glint_session_preedit(session)).unwrap(), "");
        assert_eq!(glint_session_key(session, space.as_ptr(), 1, 30), 1);
        assert_eq!(glint_session_get_mode(session), 2);
        assert_eq!(glint_session_key(session, key_a.as_ptr(), 0, 40), 1);
        assert_eq!(take_string(glint_session_preedit(session)).unwrap(), "あ");
        glint_session_free(session);
    }
}
