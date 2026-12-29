//! `canaveral-sdk-codegen` rewrites the SDK's generated code from
//! `src/core/api/openapi.yaml`; `canaveral-sdk-codegen --check` fails when it is stale.

use std::env;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use canaveral_sdk_codegen::{check, mobile_bindings, write, CONTRACT, WRITE};

const USAGE: &str = "\
usage: canaveral-sdk-codegen [--check | --mobile DIR] [--repo DIR]

  without --check  write the SDK's generated files from src/core/api/openapi.yaml
  --check          write nothing; fail if a generated file is stale
  --mobile DIR     write the mobile bindings into DIR
  --repo DIR       repository root (default: the nearest directory above the
                   working directory that holds src/core/api/openapi.yaml)";

fn find_repo(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|dir| dir.join(CONTRACT).is_file())
        .map(Path::to_path_buf)
}

fn main() -> ExitCode {
    let mut args = env::args().skip(1);
    let mut checking = false;
    let mut mobile = None;
    let mut repo = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            "--check" => checking = true,
            "--mobile" => match args.next() {
                Some(dir) => mobile = Some(PathBuf::from(dir)),
                None => {
                    eprintln!("canaveral-sdk-codegen: --mobile needs a value\n{USAGE}");
                    return ExitCode::from(2);
                }
            },
            "--repo" => match args.next() {
                Some(dir) => repo = Some(PathBuf::from(dir)),
                None => {
                    eprintln!("canaveral-sdk-codegen: --repo needs a value\n{USAGE}");
                    return ExitCode::from(2);
                }
            },
            other => {
                eprintln!("canaveral-sdk-codegen: unexpected argument {other}\n{USAGE}");
                return ExitCode::from(2);
            }
        }
    }
    let repo = match repo.or_else(|| env::current_dir().ok().as_deref().and_then(find_repo)) {
        Some(repo) => repo,
        None => {
            eprintln!("canaveral-sdk-codegen: no directory above this one holds {CONTRACT}");
            return ExitCode::from(2);
        }
    };
    if let Some(dir) = mobile {
        let generate = || -> Result<(), Box<dyn std::error::Error>> {
            std::fs::create_dir_all(&dir)?;
            let bindings = mobile_bindings(&std::fs::read_to_string(repo.join(CONTRACT))?)?;
            for (file, content) in [
                ("dispatch.rs", bindings.dispatch),
                ("Models.swift", bindings.swift_models),
                ("Operations.swift", bindings.swift_methods),
                ("Models.kt", bindings.kotlin_models),
                ("Operations.kt", bindings.kotlin_methods),
            ] {
                let path = dir.join(file);
                if std::fs::read_to_string(&path).ok().as_ref() != Some(&content) {
                    std::fs::write(path, content)?;
                }
            }
            Ok(())
        };
        if let Err(error) = generate() {
            eprintln!("canaveral-sdk-codegen: {error}");
            return ExitCode::FAILURE;
        }
        ExitCode::SUCCESS
    } else if checking {
        match check(&repo) {
            Ok(stale) if stale.is_empty() => ExitCode::SUCCESS,
            Ok(stale) => {
                for file in stale {
                    let state = if file.missing { "missing" } else { "stale" };
                    eprintln!("{}: {state}", file.path.display());
                }
                eprintln!("The SDK's generated code is out of date: run {WRITE}");
                ExitCode::FAILURE
            }
            Err(error) => {
                eprintln!("canaveral-sdk-codegen: {error}");
                ExitCode::FAILURE
            }
        }
    } else {
        match write(&repo) {
            Ok(changed) => {
                for path in changed {
                    println!("wrote {}", path.display());
                }
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("canaveral-sdk-codegen: {error}");
                ExitCode::FAILURE
            }
        }
    }
}
