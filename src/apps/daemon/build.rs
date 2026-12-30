//! Compiles the Console for a browser into the daemon, when there is one.
//!
//! `CANAVERAL_CONSOLE_WEB` names the folder that `console-web.mjs` made. Every
//! release sets it. Without it the daemon serves only its API.

use std::{
    env, fs,
    path::{Path, PathBuf},
};

const FOLDER: &str = "CANAVERAL_CONSOLE_WEB";

fn files(folder: &Path, found: &mut Vec<PathBuf>) {
    let entries = fs::read_dir(folder)
        .unwrap_or_else(|error| panic!("{FOLDER}: read {}: {error}", folder.display()));
    for entry in entries {
        let path = entry.expect("a folder entry").path();
        if path.is_dir() {
            files(&path, found);
        } else {
            found.push(path);
        }
    }
}

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-env-changed={FOLDER}");
    let mut list = String::from("&[\n");
    if let Some(folder) = env::var_os(FOLDER).filter(|folder| !folder.is_empty()) {
        let folder = fs::canonicalize(&folder).unwrap_or_else(|error| panic!("{FOLDER}: {error}"));
        println!("cargo::rerun-if-changed={}", folder.display());
        let mut found = Vec::new();
        files(&folder, &mut found);
        found.sort();
        for path in found {
            let name = path.strip_prefix(&folder).expect("a file of the folder");
            let name = name.to_str().expect("a UTF-8 name");
            let name = name
                .strip_suffix(".gz")
                .unwrap_or_else(|| panic!("{FOLDER}: {name} is not packed"));
            list.push_str(&format!(
                "    File {{ path: {:?}, gzip: include_bytes!({:?}) }},\n",
                format!("/{name}"),
                path.to_str().expect("a UTF-8 path"),
            ));
        }
        assert!(
            list.contains("\"/index.html\""),
            "{FOLDER}: the folder has no page"
        );
    }
    list.push(']');
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    fs::write(out.join("console_files.rs"), list).expect("write the list of files");
}
