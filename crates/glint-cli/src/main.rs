//! glint — lightweight headless validation CLI for the W1 vertical slice.
//!
//! Uses the same Core Session, Mitsume adapter and C ABI surface as the
//! Fcitx5 addon and the settings editor.

mod settings;

use std::ffi::{CStr, CString};
use std::time::{Duration, Instant};

use glint_core::config::Config;
use glint_core::dictionary::MiniDictionary;
use glint_core::history::History;
use glint_core::romaji::Composer;
use glint_core::session::Session;
use glint_core::types::KeyInput;
use glint_core::typo::HeuristicTypo;
use glint_mitsume::{GlintMitsume, ModelSpec};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = run(&args);
    std::process::exit(code);
}

fn usage() -> ! {
    eprintln!(
        "usage:\n  glint version\n  glint romaji <raw>\n  glint convert [--raw TEXT] [--context TEXT] [--lib PATH] [--model DIR] [--deadline-ms N] [--limit N] [--select N] [--commit]\n  glint ffi-selftest [--raw TEXT] [--config PATH] [--deadline-ms N]\n  glint theme resolve <id>\n  glint theme export <id> <dir>\n"
    );
    std::process::exit(2);
}

fn run(args: &[String]) -> i32 {
    match args.first().map(String::as_str) {
        Some("settings-data") => match settings::run(args.get(1).map(String::as_str)) {
            Ok(()) => 0,
            Err(error) => {
                eprintln!("{error}");
                1
            }
        },
        Some("version") => {
            println!("glint {}", env!("CARGO_PKG_VERSION"));
            0
        }
        Some("romaji") => {
            let raw = args.get(1).map(String::as_str).unwrap_or("");
            let mut c = Composer::new();
            c.push_str(raw);
            println!(
                "raw={} reading={} preedit={} pending_suffix={} valid={} pending={} literal={}",
                c.raw(),
                c.reading(),
                c.preedit(),
                c.pending_suffix(),
                c.is_valid(),
                c.is_pending(),
                c.is_literal()
            );
            0
        }
        Some("convert") => cmd_convert(&args[1..]),
        Some("ffi-selftest") => cmd_ffi_selftest(&args[1..]),
        Some("theme") => cmd_theme(&args[1..]),
        _ => usage(),
    }
}

fn arg_value(args: &[String], name: &str) -> Option<String> {
    let mut i = 0;
    while i < args.len() {
        if args[i] == name {
            return args.get(i + 1).cloned();
        }
        i += 1;
    }
    None
}

fn has_flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

fn cmd_convert(args: &[String]) -> i32 {
    let raw = arg_value(args, "--raw").unwrap_or_else(|| "kyou".to_string());
    let context = arg_value(args, "--context").unwrap_or_default();
    let lib = arg_value(args, "--lib").unwrap_or_default();
    let model = arg_value(args, "--model").unwrap_or_default();
    let deadline_ms: u64 = arg_value(args, "--deadline-ms")
        .and_then(|v| v.parse().ok())
        .unwrap_or(3000);
    let limit: usize = arg_value(args, "--limit")
        .and_then(|v| v.parse().ok())
        .unwrap_or(8);
    let select: Option<usize> = arg_value(args, "--select").and_then(|v| v.parse().ok());
    let commit = has_flag(args, "--commit");

    let mut config = Config::default();
    config.deadline_ms = deadline_ms;
    config.max_candidates = limit.clamp(1, 16);
    let spec = ModelSpec::resolve(&lib, &model, config.model_threads, config.model_lm_quant);
    let adapter = Box::new(GlintMitsume::new(spec));
    let mut session = Session::new(
        config,
        adapter,
        Box::new(HeuristicTypo::default()),
        Box::new(MiniDictionary::new()),
        History::in_memory(true, 100),
    );
    session.set_context(&context);

    let started = Instant::now();
    let now = || started.elapsed().as_millis() as u64;
    for ch in raw.chars() {
        let key = KeyInput::Char(ch);
        if !session.key(key, 0, now()) {
            eprintln!("key {ch:?} was not handled");
            return 1;
        }
    }
    let preedit_before = session.preedit();
    println!("raw={raw} preedit_before={preedit_before}");
    if !session.key(KeyInput::Space, 0, now()) {
        eprintln!("space was not handled");
        return 1;
    }
    let key_return_ms = now();
    println!("key_return_ms={key_return_ms}");
    let conversion_started = Instant::now();
    let mut events = 0u32;
    for _ in 0..1000 {
        events |= session.poll(now());
        if !session.is_converting() || !session.candidates().is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let elapsed_ms = conversion_started.elapsed().as_secs_f64() * 1000.0;
    let preedit_after = session.preedit();
    println!(
        "preedit_after={preedit_after} generation={} events={} conversion_wait_ms={elapsed_ms:.1} fallback_reason={}",
        session.generation(),
        events,
        session.last_fallback_reason().unwrap_or("")
    );
    let candidates = session.candidates().to_vec();
    println!("candidate_count={}", candidates.len());
    for (idx, candidate) in candidates.iter().enumerate() {
        println!(
            "candidate[{idx}] surface={} reading={} source={} score={:.4}",
            candidate.surface, candidate.reading, candidate.source, candidate.score
        );
    }
    if let Some(index) = select {
        if !session.select(index) {
            eprintln!("cannot select candidate index {index}");
            return 1;
        }
        println!("selected={index} surface={}", session.candidates()[index].surface);
    }
    if commit {
        match session.commit_selected() {
            Some(text) => println!("committed={text}"),
            None => {
                eprintln!("nothing committed");
                return 1;
            }
        }
    }
    if candidates.is_empty() {
        eprintln!("no candidates produced");
        return 1;
    }
    0
}

fn take_c_string(ptr: *mut std::os::raw::c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    let text = unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned();
    glint_ffi::glint_string_free(ptr);
    Some(text)
}

fn cmd_ffi_selftest(args: &[String]) -> i32 {
    let raw = arg_value(args, "--raw").unwrap_or_else(|| "kyou".to_string());
    let deadline_ms: u64 = arg_value(args, "--deadline-ms")
        .and_then(|v| v.parse().ok())
        .unwrap_or(3000);
    let config_path = arg_value(args, "--config");

    // Build an isolated config when none is provided so the C ABI session
    // does not read a real user's config file.
    let temp_config;
    let config_ptr = if let Some(path) = config_path {
        let c = CString::new(path).unwrap();
        temp_config = Some(c);
        temp_config.as_ref().unwrap().as_ptr()
    } else {
        let dir = std::env::temp_dir().join(format!(
            "glint-cli-ffi-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("config.toml");
        let config_text = format!(
            "[conversion]\ndeadline_ms = {deadline_ms}\nmax_candidates = 8\n[history]\nenabled = false\n"
        );
        if std::fs::write(&path, config_text).is_err() {
            eprintln!("cannot write temporary config");
            return 1;
        }
        temp_config = Some(CString::new(path.display().to_string()).unwrap());
        temp_config.as_ref().unwrap().as_ptr()
    };

    let session = glint_ffi::glint_session_new(config_ptr);
    if session.is_null() {
        eprintln!("glint_session_new failed");
        return 1;
    }
    let started = Instant::now();
    let now = || started.elapsed().as_millis() as u64;
    for ch in raw.chars() {
        let key = CString::new(ch.to_string()).unwrap();
        let rc = glint_ffi::glint_session_key(session, key.as_ptr(), 0, now());
        if rc != 1 {
            eprintln!("glint_session_key({ch:?}) returned {rc}");
            glint_ffi::glint_session_free(session);
            return 1;
        }
    }
    let preedit_before = take_c_string(glint_ffi::glint_session_preedit(session)).unwrap_or_default();
    let space = CString::new("space").unwrap();
    let key_rc = glint_ffi::glint_session_key(session, space.as_ptr(), 0, now());
    let key_return_ms = now();
    let mut events = 0i32;
    for _ in 0..2000 {
        events |= glint_ffi::glint_session_poll(session, now());
        if glint_ffi::glint_session_candidate_count(session) > 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let count = glint_ffi::glint_session_candidate_count(session);
    let preedit_after = take_c_string(glint_ffi::glint_session_preedit(session)).unwrap_or_default();
    println!(
        "FFI_SELFTEST raw={raw} preedit_before={preedit_before} preedit_after={preedit_after} key_rc={key_rc} key_return_ms={key_return_ms} events={events} candidate_count={count}"
    );
    for idx in 0..count.min(8) {
        let surface = take_c_string(glint_ffi::glint_session_candidate_surface(session, idx))
            .unwrap_or_default();
        let source = take_c_string(glint_ffi::glint_session_candidate_source(session, idx))
            .unwrap_or_default();
        let score = glint_ffi::glint_session_candidate_score(session, idx);
        println!("FFI_CANDIDATE[{idx}] surface={surface} source={source} score={score:.4}");
    }
    if count == 0 {
        eprintln!("FFI_SELFTEST=FAIL no candidates");
        glint_ffi::glint_session_free(session);
        return 1;
    }
    let select_rc = glint_ffi::glint_session_select(session, 0);
    let commit_rc = glint_ffi::glint_session_commit_selected(session);
    let committed = take_c_string(glint_ffi::glint_session_take_commit(session)).unwrap_or_default();
    println!("FFI_SELFTEST_RESULT select_rc={select_rc} commit_rc={commit_rc} committed={committed}");
    glint_ffi::glint_session_free(session);
    if select_rc == 0 && commit_rc == 0 && !committed.is_empty() {
        println!("FFI_SELFTEST=PASS");
        0
    } else {
        println!("FFI_SELFTEST=FAIL");
        1
    }
}

fn cmd_theme(args: &[String]) -> i32 {
    match args.first().map(String::as_str) {
        Some("resolve") => {
            let id = args.get(1).map(String::as_str).unwrap_or("auto");
            let c = CString::new(id).unwrap();
            let resolved = take_c_string(glint_ffi::glint_theme_resolve(c.as_ptr())).unwrap_or_default();
            println!("theme={resolved}");
            0
        }
        Some("export") => {
            let id = args.get(1).map(String::as_str).unwrap_or("breeze-light");
            let dir = args.get(2).map(String::as_str).unwrap_or(".");
            let id_c = CString::new(id).unwrap();
            let dir_c = CString::new(dir).unwrap();
            let path = take_c_string(glint_ffi::glint_theme_export_fcitx5(id_c.as_ptr(), dir_c.as_ptr()));
            match path {
                Some(p) => {
                    println!("exported={p}");
                    0
                }
                None => {
                    eprintln!("theme export failed");
                    1
                }
            }
        }
        _ => usage(),
    }
}
