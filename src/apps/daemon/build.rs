//! Compiles the Console for a browser into the daemon, when there is one.
//!
//! `CANAVERAL_CONSOLE_WEB` names the folder that `console-web.mjs` made. Every
//! release sets it. Without it the daemon serves only its API.

use std::{
    env, fs,
    path::{Path, PathBuf},
};

const FOLDER: &str = "CANAVERAL_CONSOLE_WEB";
/// The whole page beside `index.html`, in one folder named after what is in it.
/// `console-page.mjs` has the same list. The daemon serves nothing else.
const ASSETS: [&str; 14] = [
    "IBMPlexMono-Regular.ttf",
    "IBMPlexSans-Medium.ttf",
    "IBMPlexSans-Regular.ttf",
    "IBMPlexSans-SemiBold.ttf",
    "LICENSE.txt",
    "PLEX_LICENSE.txt",
    "RUST_STD_NOTICES.html",
    "THIRD_PARTY_LICENSES.txt",
    "THIRD_PARTY_NOTICES.md",
    "console.js",
    "console_bg.wasm",
    "icon.svg",
    "start.js",
    "style.css",
];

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

/// The name of a file of the page after its folder, if that is where it is.
fn asset(name: &str) -> Option<(&str, &str)> {
    let (folder, file) = name.strip_prefix("assets/")?.split_once('/')?;
    let hash = folder.len() == 16 && folder.bytes().all(|byte| byte.is_ascii_hexdigit());
    hash.then_some((folder, file))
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
        let mut names = Vec::new();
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
            names.push(name.to_owned());
        }
        let index = names.pop();
        let parts: Vec<_> = names.iter().map(|name| asset(name)).collect();
        let hash = parts.first().copied().flatten().map(|(hash, _)| hash);
        let whole = ASSETS.map(|file| hash.map(|hash| (hash, file)));
        assert!(
            index.as_deref() == Some("index.html") && hash.is_some() && parts == whole,
            "{FOLDER}: the folder is not a whole page of the Console"
        );
    }
    list.push(']');
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    fs::write(out.join("console_files.rs"), list).expect("write the list of files");
}
