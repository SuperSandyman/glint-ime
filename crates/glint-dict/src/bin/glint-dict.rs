//! Command-line tool for managing dictionary packs.
//! It always operates on an explicit or $XDG_DATA_HOME isolated dictionary root.

use std::path::PathBuf;
use std::process::ExitCode;

use glint_dict::{
    convert_mozc_files, default_dict_root, DictManager, ImportOptions, Limits,
    MozcImportOptions,
};

fn usage() -> &'static str {
    "glint-dict <command> [args]\n\
     Commands:\n\
       import-tsv <root> <input.tsv> <pack_id> <version> <license> <source>\n\
       import-mozc <root> <input.tsv> <pack_id> <version> <license> <source>\n\
       import-pack-dir <root> <pack_dir>\n\
       import-user <root> <user.tsv>\n\
       enable <root> <pack_id> <version>\n\
       disable <root> <pack_id>\n\
       rollback <root>\n\
       state <root>\n\
       lookup <root> <reading>\n\
       verify-pack <pack_dir>\n\
     Root may be '-' to use $XDG_DATA_HOME/glint-ime/dict.\n"
}

fn resolve_root(arg: &str) -> Result<PathBuf, String> {
    if arg == "-" {
        default_dict_root().map_err(|e| e.to_string())
    } else {
        Ok(PathBuf::from(arg))
    }
}

fn run(args: &[String]) -> Result<String, String> {
    if args.is_empty() {
        return Err(usage().to_string());
    }
    match args[0].as_str() {
        "import-tsv" => {
            if args.len() != 7 {
                return Err(usage().to_string());
            }
            let mgr = DictManager::open(resolve_root(&args[1])?);
            let opts = ImportOptions::new(&args[3], &args[4], &args[5], &args[6]);
            let installed = mgr
                .import_tsv(&PathBuf::from(&args[2]), &opts)
                .map_err(|e| e.to_string())?;
            Ok(serde_json::json!({
                "pack_id": installed.pack_id,
                "version": installed.version,
                "path": installed.path.display().to_string(),
                "entries": installed.manifest.entries,
                "raw_rows": installed.raw_rows,
                "duplicates": installed.duplicates,
            })
            .to_string())
        }
        "import-mozc" => {
            if args.len() != 7 {
                return Err(usage().to_string());
            }
            let mgr = DictManager::open(resolve_root(&args[1])?);
            let mozc_opts = MozcImportOptions::new(&args[3], &args[4], &args[5], &args[6]);
            let conversion =
                convert_mozc_files(&[PathBuf::from(&args[2])], &mozc_opts).map_err(|e| e.to_string())?;
            let import_opts = mozc_opts.to_import_options();
            let installed = mgr
                .import_entries(
                    conversion.entries,
                    &import_opts,
                    conversion.raw_rows,
                    conversion.duplicates,
                )
                .map_err(|e| e.to_string())?;
            Ok(serde_json::json!({
                "pack_id": installed.pack_id,
                "version": installed.version,
                "path": installed.path.display().to_string(),
                "entries": installed.manifest.entries,
                "raw_rows": installed.raw_rows,
                "duplicates": installed.duplicates,
            })
            .to_string())
        }
        "import-pack-dir" => {
            if args.len() != 3 {
                return Err(usage().to_string());
            }
            let mgr = DictManager::open(resolve_root(&args[1])?);
            let installed = mgr
                .import_pack_dir(&PathBuf::from(&args[2]), Limits::default())
                .map_err(|e| e.to_string())?;
            Ok(serde_json::json!({
                "pack_id": installed.pack_id,
                "version": installed.version,
                "path": installed.path.display().to_string(),
                "entries": installed.manifest.entries,
            })
            .to_string())
        }
        "import-user" => {
            if args.len() != 3 {
                return Err(usage().to_string());
            }
            let mgr = DictManager::open(resolve_root(&args[1])?);
            let count = mgr
                .import_user_tsv(&PathBuf::from(&args[2]))
                .map_err(|e| e.to_string())?;
            Ok(serde_json::json!({"user_entries": count}).to_string())
        }
        "enable" => {
            if args.len() != 4 {
                return Err(usage().to_string());
            }
            let mut mgr = DictManager::open(resolve_root(&args[1])?);
            let state = mgr.enable(&args[2], &args[3]).map_err(|e| e.to_string())?;
            serde_json::to_string(&state).map_err(|e| e.to_string())
        }
        "disable" => {
            if args.len() != 3 {
                return Err(usage().to_string());
            }
            let mut mgr = DictManager::open(resolve_root(&args[1])?);
            let state = mgr.disable(&args[2]).map_err(|e| e.to_string())?;
            serde_json::to_string(&state).map_err(|e| e.to_string())
        }
        "rollback" => {
            if args.len() != 2 {
                return Err(usage().to_string());
            }
            let mut mgr = DictManager::open(resolve_root(&args[1])?);
            let state = mgr.rollback().map_err(|e| e.to_string())?;
            serde_json::to_string(&state).map_err(|e| e.to_string())
        }
        "state" => {
            if args.len() != 2 {
                return Err(usage().to_string());
            }
            let mgr = DictManager::open(resolve_root(&args[1])?);
            let state = mgr.state().map_err(|e| e.to_string())?;
            serde_json::to_string(&state).map_err(|e| e.to_string())
        }
        "lookup" => {
            if args.len() != 3 {
                return Err(usage().to_string());
            }
            let mgr = DictManager::open(resolve_root(&args[1])?);
            let entries = mgr.lookup(&args[2]).map_err(|e| e.to_string())?;
            serde_json::to_string(&entries).map_err(|e| e.to_string())
        }
        "verify-pack" => {
            if args.len() != 2 {
                return Err(usage().to_string());
            }
            let verified = glint_dict::verify_pack_dir(&PathBuf::from(&args[1]), Limits::default())
                .map_err(|e| e.to_string())?;
            serde_json::to_string(&verified.manifest).map_err(|e| e.to_string())
        }
        other => Err(format!("unknown command {other}\n{}", usage())),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(out) => {
            println!("{out}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("{err}");
            ExitCode::from(2)
        }
    }
}
