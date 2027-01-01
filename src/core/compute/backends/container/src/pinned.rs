//! The container runtime this release was tested with. It is downloaded once,
//! checked against the pins in this binary, and kept apart from any runtime
//! that the machine already has.

use crate::registry::system_roots;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

const PINS: &str = include_str!("../runtime-pins.json");
const ENGINE: [&str; 3] = ["containerd", "ctr", "containerd-shim-runc-v2"];
const RUNC: &str = "runc";
const RECEIPT: &str = "receipt.json";
/// Its time says when the set was last run. A set without it never was.
const USED: &str = "used";
/// The largest unpacked program. The pinned ones stay below 60 MB.
const PROGRAM_LIMIT: u64 = 256 << 20;

#[derive(Clone, Debug, Deserialize)]
struct Pin {
    version: String,
    url: String,
    bytes: u64,
    sha256: String,
}

/// A verified set of runtime programs.
#[derive(Clone, Debug)]
pub struct PinnedRuntime {
    pub directory: PathBuf,
    receipt: Receipt,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    version: String,
    /// The SHA-256 of each program, by name.
    programs: BTreeMap<String, String>,
}

impl PinnedRuntime {
    /// Open a set from the node's trusted runtime provider without using the
    /// network or writing a usage marker into its directory.
    pub fn provided(directory: &Path) -> io::Result<Self> {
        let runtime = Self::verified(directory.to_owned()).ok_or_else(|| {
            io::Error::other("provided container runtime has invalid programs or receipt")
        })?;
        // Say it before containerd starts, and not at the first container.
        for name in runtime.receipt.programs.keys() {
            can_run(&directory.join("bin").join(name))?;
        }
        Ok(runtime)
    }

    /// The version `containerd` reports.
    pub fn version(&self) -> &str {
        &self.receipt.version
    }

    /// The path and SHA-256 of a program in this set.
    pub fn program(&self, name: &str) -> Option<(PathBuf, &str)> {
        let digest = self.receipt.programs.get(name)?;
        Some((self.directory.join("bin").join(name), digest))
    }

    /// Call this just before the set runs.
    pub fn use_now(&self) -> io::Result<()> {
        use_set(&self.directory)
    }

    /// The set in `directory`, if every program is as it was installed.
    fn verified(directory: PathBuf) -> Option<Self> {
        let receipt = fs::read(directory.join(RECEIPT)).ok()?;
        let runtime = Self {
            receipt: serde_json::from_slice(&receipt).ok()?,
            directory,
        };
        ENGINE
            .into_iter()
            .chain([RUNC])
            .all(|name| {
                runtime.program(name).is_some_and(|(path, expected)| {
                    File::open(path)
                        .and_then(digest)
                        .is_ok_and(|actual| actual == expected)
                })
            })
            .then_some(runtime)
    }
}

/// Whether this program can run: its mode says so, its file system does not
/// forbid it, and it is not for another kind of processor.
pub fn can_run(program: &Path) -> io::Result<()> {
    let runs = fs::metadata(program)?.mode() & 0o100 != 0 && fits_processor(program)?;
    if runs && rustix::fs::access(program, rustix::fs::Access::EXEC_OK).is_ok() {
        return Ok(());
    }
    Err(io::Error::other(format!(
        "{} cannot run here",
        program.display()
    )))
}

/// The length of the header of a 64-bit ELF program.
const ELF_HEADER: u64 = 64;

fn header(program: &Path) -> io::Result<Vec<u8>> {
    let mut header = Vec::new();
    File::open(program)?
        .take(ELF_HEADER)
        .read_to_end(&mut header)?;
    Ok(header)
}

/// The kind of processor in the header of an ELF program.
fn processor(header: &[u8]) -> Option<&[u8]> {
    let whole = header.len() as u64 == ELF_HEADER && header.starts_with(b"\x7fELF");
    header.get(18..20).filter(|_| whole)
}

/// Whether this is a script, or a program for the processor of this one.
fn fits_processor(program: &Path) -> io::Result<bool> {
    let (program, own) = (header(program)?, header(&std::env::current_exe()?)?);
    Ok(program.starts_with(b"#!")
        || processor(&own).is_none_or(|own| processor(&program) == Some(own)))
}

/// The pinned runtime under `root`, a directory only root can change. It is
/// downloaded when it is not there yet. Every other set stays: one of them can
/// be running.
pub fn install_pinned_runtime(root: &Path) -> io::Result<PinnedRuntime> {
    let [engine, runc] = pins()?;
    install(root, &engine, &runc, download)
}

/// Read the installed set for this release without fetching it.
pub fn installed_pinned_runtime(root: &Path) -> io::Result<PinnedRuntime> {
    let [engine, runc] = pins()?;
    PinnedRuntime::provided(&root.join(set_name(&engine, &runc)))
}

fn pins() -> io::Result<[Pin; 2]> {
    let mut catalog: BTreeMap<String, serde_json::Value> = serde_json::from_str(PINS)?;
    let pins = catalog.remove(std::env::consts::ARCH).ok_or_else(|| {
        io::Error::other("this release has no container runtime for this processor")
    })?;
    Ok(serde_json::from_value(pins)?)
}

fn set_name(engine: &Pin, runc: &Pin) -> String {
    format!(
        "{}-{}",
        engine.version,
        &hex(Sha256::digest(format!("{} {}", engine.sha256, runc.sha256)))[..16]
    )
}

fn install(
    root: &Path,
    engine: &Pin,
    runc: &Pin,
    fetch: impl Fn(&Pin) -> io::Result<Vec<u8>>,
) -> io::Result<PinnedRuntime> {
    let target = root.join(set_name(engine, runc));
    if let Some(runtime) = PinnedRuntime::verified(target.clone()) {
        return Ok(runtime);
    }
    let archive = checked(engine, fetch(engine)?)?;
    let program = checked(runc, fetch(runc)?)?;
    // A crash leaves only this directory, which the next run removes.
    let stage = root.join(".new");
    remove(&stage)?;
    fs::DirBuilder::new().mode(0o755).create(&stage)?;
    fs::DirBuilder::new()
        .mode(0o755)
        .create(stage.join("bin"))?;
    let mut programs = unpack(&archive, &stage.join("bin"))?;
    programs.insert(
        RUNC.to_owned(),
        store(&stage.join("bin").join(RUNC), &*program)?,
    );
    let receipt = Receipt {
        version: engine.version.clone(),
        programs,
    };
    let mut file = File::create_new(stage.join(RECEIPT))?;
    file.write_all(&serde_json::to_vec(&receipt)?)?;
    file.sync_all()?;
    for directory in [&stage.join("bin"), &stage] {
        File::open(directory)?.sync_all()?;
    }
    remove(&target)?;
    fs::rename(&stage, &target)?;
    File::open(root)?.sync_all()?;
    PinnedRuntime::verified(target)
        .ok_or_else(|| io::Error::other("the container runtime changed while it was installed"))
}

/// Call this just before the programs in `directory` run. Of the other sets
/// beside it only the one that ran before it stays, so that going back needs
/// no download.
pub fn use_set(directory: &Path) -> io::Result<()> {
    let used = File::create(directory.join(USED))?;
    used.set_modified(std::time::SystemTime::now())?;
    used.sync_all()?;
    prune(
        directory.parent().ok_or(io::ErrorKind::NotFound)?,
        directory,
    )
}

/// The file with this length and SHA-256, from the first address that has it.
pub fn fetch_pinned(urls: &[String], bytes: u64, sha256: &str) -> io::Result<Vec<u8>> {
    let mut failed = io::Error::from(io::ErrorKind::InvalidInput);
    for url in urls {
        let pin = Pin {
            version: String::new(),
            url: url.clone(),
            bytes,
            sha256: sha256.to_owned(),
        };
        match download(&pin).and_then(|file| checked(&pin, file)) {
            Ok(file) => return Ok(file),
            Err(error) => failed = error,
        }
    }
    Err(failed)
}

/// Keep `current` and the other set that ran last.
fn prune(root: &Path, current: &Path) -> io::Result<()> {
    let mut others = Vec::new();
    for entry in fs::read_dir(root)? {
        let path = entry?.path();
        if path != current {
            let used = fs::metadata(path.join(USED)).ok();
            others.push((used.and_then(|file| file.modified().ok()), path));
        }
    }
    others.sort();
    others.pop();
    others.iter().try_for_each(|(_, path)| remove(path))
}

fn remove(directory: &Path) -> io::Result<()> {
    match fs::remove_dir_all(directory) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn checked(pin: &Pin, bytes: Vec<u8>) -> io::Result<Vec<u8>> {
    if bytes.len() as u64 == pin.bytes && hex(Sha256::digest(&bytes)) == pin.sha256 {
        Ok(bytes)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} is not the file this release was tested with", pin.url),
        ))
    }
}

/// Unpack the engine's programs from its verified archive.
fn unpack(archive: &[u8], target: &Path) -> io::Result<BTreeMap<String, String>> {
    let mut programs = BTreeMap::new();
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(archive));
    for entry in archive.entries()? {
        let entry = entry?;
        let name = ENGINE
            .into_iter()
            .find(|name| *entry.path_bytes() == *format!("bin/{name}").as_bytes());
        if let Some(name) = name.filter(|_| entry.header().entry_type().is_file()) {
            programs.insert(name.to_owned(), store(&target.join(name), entry)?);
        }
    }
    match ENGINE
        .into_iter()
        .find(|name| !programs.contains_key(*name))
    {
        Some(name) => Err(io::Error::other(format!(
            "the containerd archive lacks {name}"
        ))),
        None => Ok(programs),
    }
}

/// Write one program and return its SHA-256.
fn store(path: &Path, source: impl Read) -> io::Result<String> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o755)
        .open(path)?;
    if io::copy(&mut source.take(PROGRAM_LIMIT), &mut file)? == PROGRAM_LIMIT {
        return Err(io::Error::other("a container runtime program is too large"));
    }
    file.sync_all()?;
    digest(File::open(path)?)
}

fn digest(mut file: File) -> io::Result<String> {
    let mut hash = Sha256::new();
    io::copy(&mut file, &mut hash)?;
    Ok(hex(hash.finalize()))
}

fn hex(bytes: impl AsRef<[u8]>) -> String {
    bytes
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Fetch a pinned file. The caller checks what arrives, so a mirror or proxy
/// in between can only make this fail.
fn download(pin: &Pin) -> io::Result<Vec<u8>> {
    let failed =
        |error: reqwest::Error| io::Error::other(format!("cannot download {}: {error}", pin.url));
    let mut client = reqwest::Client::builder()
        .use_rustls_tls()
        .tls_built_in_root_certs(false)
        .https_only(true)
        .redirect(reqwest::redirect::Policy::limited(5))
        .connect_timeout(Duration::from_secs(20))
        .read_timeout(Duration::from_secs(30));
    for root in system_roots()
        .map_err(|_| io::Error::other("this machine has no list of trusted certificates"))?
    {
        client = client.add_root_certificate(root);
    }
    let client = client.build().map_err(failed)?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let mut response = client
                .get(&pin.url)
                .send()
                .await
                .and_then(reqwest::Response::error_for_status)
                .map_err(failed)?;
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(failed)? {
                bytes.extend_from_slice(&chunk);
                if bytes.len() as u64 > pin.bytes {
                    break;
                }
            }
            Ok(bytes)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::os::unix::fs::PermissionsExt;

    fn archive(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::fast(),
        ));
        for (name, data) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_mode(0o755);
            header.set_size(data.len() as u64);
            header.set_cksum();
            tar.append_data(&mut header, name, *data).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap()
    }

    fn pin(version: &str, bytes: &[u8]) -> Pin {
        Pin {
            version: version.to_owned(),
            url: format!("https://example.invalid/{version}"),
            bytes: bytes.len() as u64,
            sha256: hex(Sha256::digest(bytes)),
        }
    }

    fn sets(root: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_runtime_is_downloaded_once_and_repaired_when_it_changed() {
        let root = tempfile::tempdir().unwrap();
        let engine = archive(&[
            ("bin/containerd-stress", b"unused"),
            ("bin/containerd", b"#!engine"),
            ("bin/ctr", b"#!client"),
            ("bin/containerd-shim-runc-v2", b"#!shim"),
        ]);
        let (engine_pin, runc_pin) = (pin("2.0.0", &engine), pin("1.0.0", b"#!runc"));
        let fetches = Cell::new(0);
        let fetch = |pin: &Pin| {
            fetches.set(fetches.get() + 1);
            Ok(if pin.version == "2.0.0" {
                engine.clone()
            } else {
                b"#!runc".to_vec()
            })
        };
        // What an interrupted run left.
        fs::create_dir_all(root.path().join(".new/bin")).unwrap();
        let runtime = install(root.path(), &engine_pin, &runc_pin, fetch).unwrap();
        assert_eq!(runtime.version(), "2.0.0");
        for (name, content) in [
            ("containerd", &b"#!engine"[..]),
            ("ctr", b"#!client"),
            ("containerd-shim-runc-v2", b"#!shim"),
            ("runc", b"#!runc"),
        ] {
            let (path, digest) = runtime.program(name).unwrap();
            assert_eq!(fs::read(&path).unwrap(), content);
            assert_eq!(digest, hex(Sha256::digest(content)));
            assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o755);
        }
        assert!(runtime.program("containerd-stress").is_none());
        assert_eq!(sets(root.path()).len(), 1);

        install(root.path(), &engine_pin, &runc_pin, fetch).unwrap();
        assert_eq!(fetches.get(), 2, "a complete set needs no network");
        PinnedRuntime::provided(&runtime.directory).unwrap();
        // A program for a processor that this test does not run on.
        let own = std::env::current_exe().unwrap();
        can_run(&own).unwrap();
        let mut foreign = fs::read(&own).unwrap();
        if foreign.starts_with(b"\x7fELF") {
            let cut = foreign[..63].to_vec();
            foreign[18] ^= 1;
            let path = root.path().join("foreign");
            // One that is cut off, and something else, cannot run either.
            for program in [&foreign[..64], &cut, b"PK archive", b""] {
                fs::write(&path, program).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
                assert!(can_run(&path).is_err());
            }
            fs::write(&path, "#!/bin/sh\n").unwrap();
            can_run(&path).unwrap();
            fs::remove_file(path).unwrap();
        }
        for name in ["ctr", "containerd-shim-runc-v2"] {
            let path = runtime.program(name).unwrap().0;
            let mode = |mode| fs::Permissions::from_mode(mode);
            fs::set_permissions(&path, mode(0o644)).unwrap();
            let error = PinnedRuntime::provided(&runtime.directory).unwrap_err();
            assert!(error.to_string().contains("cannot run here"), "{error}");
            fs::set_permissions(&path, mode(0o755)).unwrap();
        }
        fs::write(runtime.program("runc").unwrap().0, "changed").unwrap();
        let repaired = install(root.path(), &engine_pin, &runc_pin, fetch).unwrap();
        assert_eq!(fetches.get(), 4);
        assert_eq!(
            fs::read(repaired.program("runc").unwrap().0).unwrap(),
            b"#!runc"
        );
    }

    #[test]
    fn only_the_pinned_files_are_installed() {
        let root = tempfile::tempdir().unwrap();
        let engine = archive(&[("bin/containerd", b"#!engine"), ("bin/ctr", b"#!client")]);
        let (engine_pin, runc_pin) = (pin("2.0.0", &engine), pin("1.0.0", b"#!runc"));
        for (served, reason) in [
            (&b"#!runc"[..], "lacks containerd-shim-runc-v2"),
            (b"evil", "is not the file this release was tested with"),
            (
                b"runc and more",
                "is not the file this release was tested with",
            ),
        ] {
            let error = install(root.path(), &engine_pin, &runc_pin, |pin| {
                Ok(if pin.version == "2.0.0" {
                    engine.clone()
                } else {
                    served.to_vec()
                })
            })
            .unwrap_err();
            assert!(error.to_string().contains(reason), "{error}");
            assert!(sets(root.path()).iter().all(|name| name == ".new"));
        }
    }

    #[test]
    fn the_set_that_ran_before_stays() {
        let root = tempfile::tempdir().unwrap();
        let engine = archive(
            &ENGINE
                .map(|name| (format!("bin/{name}"), b"program"))
                .each_ref()
                .map(|(name, data)| (name.as_str(), &data[..])),
        );
        let fetch = |version| {
            let fetched = |pin: &Pin| {
                Ok(if pin.version == "runc" {
                    b"#!runc".to_vec()
                } else {
                    engine.clone()
                })
            };
            let (engine, runc) = (pin(version, &engine), pin("runc", b"#!runc"));
            install(root.path(), &engine, &runc, fetched).unwrap()
        };
        let run = |version, age| {
            let runtime = fetch(version);
            runtime.use_now().unwrap();
            let then = std::time::SystemTime::now() - Duration::from_secs(age);
            let used = File::options()
                .write(true)
                .open(runtime.directory.join(USED));
            used.unwrap().set_modified(then).unwrap();
        };
        let left = |versions: &[&str]| {
            let names = sets(root.path());
            assert_eq!(names.len(), versions.len(), "{names:?}");
            for (name, version) in names.iter().zip(versions) {
                assert!(name.starts_with(&format!("{version}-")), "{names:?}");
            }
        };
        run("1.0.0", 50);
        run("2.0.0", 40);
        // Back to the first one, whose set is the oldest on disk.
        run("1.0.0", 30);
        // An upgrade that is refused, or not started yet, takes nothing away.
        fetch("3.0.0");
        left(&["1.0.0", "2.0.0", "3.0.0"]);
        // The next one runs. The way back is the set that ran last.
        run("4.0.0", 20);
        left(&["1.0.0", "4.0.0"]);
        run("1.0.0", 10);
        left(&["1.0.0", "4.0.0"]);
    }
}
