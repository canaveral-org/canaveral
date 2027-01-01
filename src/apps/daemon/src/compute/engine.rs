//! The QEMU this release was tested with, for the virtual machines of a Linux
//! host. It comes with the libraries it loads and with its firmware, so it is
//! the same on every distribution, and the host's own QEMU stays alone.
//! `tools/build/update-vm-engine.mjs` writes the pins.

use canaveral_container::{can_run, fetch_pinned, use_set};
use lzma_rust2::XzReader;
use ring::digest::{Context, SHA256};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Mutex,
};

const PINS: &str = include_str!("engine-pins.json");
const PROGRAM: &str = "qemu-system";
/// The largest file in the set. The pinned ones stay below 40 MB.
const FILE_LIMIT: u64 = 128 << 20;
const DOWNLOADS: usize = 6;

#[derive(Deserialize)]
struct Pins {
    /// Keeps every version for good.
    archive: String,
    /// Is faster, and has only the newest version.
    mirror: String,
    #[serde(flatten)]
    processors: BTreeMap<String, Set>,
}

#[derive(Deserialize)]
struct Set {
    version: String,
    /// The modules of QEMU that the set leaves out. QEMU looks for those on
    /// the host, and stops when it finds another version's. An empty file in
    /// their place ends the search.
    absent: Vec<String>,
    packages: Vec<Package>,
}

#[derive(Deserialize)]
struct Package {
    path: String,
    bytes: u64,
    sha256: String,
    files: Vec<PinnedFile>,
}

#[derive(Deserialize)]
struct PinnedFile {
    /// Where it is in the package.
    from: String,
    /// Where it is in the set.
    to: String,
    sha256: String,
    #[serde(default)]
    program: bool,
}

/// Device, inode, length and time of the last change.
pub type FileStamp = (u64, u64, u64, i64, i64);

/// A verified set, ready to run.
#[derive(Debug)]
pub struct Engine {
    pub directory: PathBuf,
    program_sha256: String,
}

impl Engine {
    /// QEMU and its SHA-256.
    pub fn program(&self) -> (PathBuf, &str) {
        (self.directory.join(PROGRAM), &self.program_sha256)
    }

    pub fn firmware_code(&self) -> PathBuf {
        self.directory.join("firmware/code.fd")
    }

    pub fn firmware_variables(&self) -> PathBuf {
        self.directory.join("firmware/variables.fd")
    }

    /// Whether its programs can run. A provided set can be on a file system
    /// that forbids it.
    pub fn runs(&self) -> io::Result<()> {
        let set = serde_json::from_str::<Pins>(PINS)?.set()?;
        set.runs(&self.directory)
    }

    /// Whether every file is still as it was tested. Reading them whole takes
    /// long, so that is only for a set in which one changed since `verified`.
    pub fn check(&self, verified: &mut Option<Vec<FileStamp>>) -> io::Result<()> {
        let set = serde_json::from_str::<Pins>(PINS)?.set()?;
        set.runs(&self.directory)?;
        set.check(&self.directory, verified)
    }

    /// Call this once this set is the one that runs. A machine that still
    /// runs on an older set has its files open.
    pub fn use_now(&self) -> io::Result<()> {
        use_set(&self.directory)
    }
}

/// Without KVM a host runs no virtual machines. It can also come later, with
/// its module or a setting of the firmware.
pub fn has_kvm() -> bool {
    Path::new("/dev/kvm").exists()
}

/// The pinned set under `root`, a directory only root can change. It is
/// downloaded when it is not there yet. Every other set stays: one of them
/// can be running.
pub fn install(root: &Path) -> io::Result<Engine> {
    let mut pins: Pins = serde_json::from_str(PINS)?;
    let set = pins.set()?;
    install_set(root, &set, |package| {
        let urls = [&pins.mirror, &pins.archive].map(|base| format!("{base}{}", package.path));
        fetch_pinned(&urls, package.bytes, &package.sha256)
    })
}

/// The pinned set under `root`, if it is there. This uses no network.
pub fn installed(root: &Path) -> io::Result<Engine> {
    let set = serde_json::from_str::<Pins>(PINS)?.set()?;
    installed_set(root, &set)
}

/// Open the exact, read-only set supplied by the node's runtime provider.
pub fn provided(directory: &Path) -> io::Result<Engine> {
    let set = serde_json::from_str::<Pins>(PINS)?.set()?;
    set.verified(directory.to_owned())
        .ok_or_else(|| io::Error::other("provided QEMU files do not match this release"))
}

fn installed_set(root: &Path, set: &Set) -> io::Result<Engine> {
    set.verified(root.join(set.name()))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "QEMU is not downloaded yet"))
}

impl Pins {
    /// The set for this processor.
    fn set(&mut self) -> io::Result<Set> {
        self.processors
            .remove(std::env::consts::ARCH)
            .ok_or_else(|| io::Error::other("this release has no QEMU for this processor"))
    }
}

impl Set {
    fn files(&self) -> impl Iterator<Item = &PinnedFile> {
        self.packages.iter().flat_map(|package| &package.files)
    }

    /// The version of QEMU, without Debian's parts of it.
    fn name(&self) -> String {
        let version = self.version.rsplit(':').next().unwrap_or_default();
        let version = version.split('+').next().unwrap_or_default();
        let mut all = Context::new(&SHA256);
        for file in self.files() {
            all.update(format!("{} {}\n", file.sha256, file.to).as_bytes());
        }
        for name in &self.absent {
            all.update(format!("{name}\n").as_bytes());
        }
        format!("{version}-{}", &hex(all.finish())[..16])
    }

    fn runs(&self, directory: &Path) -> io::Result<()> {
        self.files()
            .filter(|file| file.program)
            .try_for_each(|file| can_run(&directory.join(&file.to)))
    }

    fn check(&self, directory: &Path, verified: &mut Option<Vec<FileStamp>>) -> io::Result<()> {
        let absent = self.absent.iter().map(|name| absent(directory, name));
        let found = self
            .files()
            .map(|file| directory.join(&file.to))
            .chain(absent)
            .map(|path| {
                let file = fs::metadata(path)?;
                Ok((
                    file.dev(),
                    file.ino(),
                    file.len(),
                    file.ctime(),
                    file.ctime_nsec(),
                ))
            })
            .collect::<io::Result<Vec<_>>>()?;
        if verified.as_ref() != Some(&found) {
            self.verified(directory.to_owned())
                .ok_or_else(|| io::Error::other("a file of QEMU changed"))?;
            *verified = Some(found);
        }
        Ok(())
    }

    /// The set in `directory`, if every file is as it was tested.
    fn verified(&self, directory: PathBuf) -> Option<Engine> {
        let mut program_sha256 = None;
        for file in self.files() {
            let found = File::open(directory.join(&file.to)).and_then(digest).ok()?;
            if found != file.sha256 {
                return None;
            }
            if file.to == PROGRAM {
                program_sha256 = Some(found);
            }
        }
        self.absent
            .iter()
            .all(|name| fs::metadata(absent(&directory, name)).is_ok_and(|file| file.len() == 0))
            .then_some(())?;
        Some(Engine {
            directory,
            program_sha256: program_sha256?,
        })
    }
}

fn absent(directory: &Path, module: &str) -> PathBuf {
    directory.join("modules").join(format!("{module}.so"))
}

fn install_set(
    root: &Path,
    set: &Set,
    fetch: impl Fn(&Package) -> io::Result<Vec<u8>> + Sync,
) -> io::Result<Engine> {
    // The installer and a running executor can both be at it.
    let alone = File::open(root)?;
    alone.lock()?;
    if let Ok(engine) = installed_set(root, set) {
        return Ok(engine);
    }
    let target = root.join(set.name());
    // A crash leaves only this directory, which the next run removes.
    let stage = root.join(".new");
    remove(&stage)?;
    let mut directories = vec![stage.clone(), stage.join("modules")];
    for file in set.files() {
        let parent = stage.join(&file.to);
        directories.extend(parent.parent().map(Path::to_owned));
    }
    directories.sort();
    directories.dedup();
    for directory in &directories {
        DirBuilder::new()
            .recursive(true)
            .mode(0o755)
            .create(directory)?;
    }
    let waiting = Mutex::new(set.packages.iter());
    std::thread::scope(|scope| {
        let work = || -> io::Result<()> {
            loop {
                let Some(package) = waiting.lock().unwrap().next() else {
                    return Ok(());
                };
                fetch(package)
                    .and_then(|bytes| unpack(&bytes, package, &stage))
                    .map_err(|error| io::Error::other(format!("{}: {error}", package.path)))?;
            }
        };
        let workers: Vec<_> = (0..DOWNLOADS).map(|_| scope.spawn(work)).collect();
        workers.into_iter().try_for_each(|worker| {
            worker
                .join()
                .map_err(|_| io::Error::other("the download stopped"))?
        })
    })?;
    for name in &set.absent {
        File::create_new(absent(&stage, name))?.sync_all()?;
    }
    for directory in directories.iter().rev() {
        File::open(directory)?.sync_all()?;
    }
    remove(&target)?;
    fs::rename(&stage, &target)?;
    File::open(root)?.sync_all()?;
    set.verified(target)
        .ok_or_else(|| io::Error::other("QEMU changed while it was installed"))
}

fn remove(directory: &Path) -> io::Result<()> {
    match fs::remove_dir_all(directory) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// The compressed files in a Debian package.
fn data(package: &[u8]) -> io::Result<&[u8]> {
    let broken = || io::Error::other("this is not a package with xz data");
    let mut rest = package.strip_prefix(b"!<arch>\n").ok_or_else(broken)?;
    while let Some((header, after)) = rest.split_at_checked(60) {
        let size = std::str::from_utf8(&header[48..58])
            .ok()
            .and_then(|size| size.trim_end().parse::<usize>().ok())
            .ok_or_else(broken)?;
        let content = after.get(..size).ok_or_else(broken)?;
        if matches!(
            header[..16].trim_ascii_end(),
            b"data.tar.xz" | b"data.tar.xz/"
        ) {
            return Ok(content);
        }
        rest = after.get(size + size % 2..).ok_or_else(broken)?;
    }
    Err(broken())
}

/// Takes the pinned files out of a verified package.
fn unpack(bytes: &[u8], package: &Package, stage: &Path) -> io::Result<()> {
    let mut missing: Vec<_> = package.files.iter().collect();
    let mut archive = tar::Archive::new(XzReader::new(data(bytes)?, true));
    for entry in archive.entries()? {
        let entry = entry?;
        let path = entry.path_bytes().into_owned();
        let path = path.strip_prefix(b"./").unwrap_or(&path);
        let wanted: Vec<_> = missing
            .extract_if(.., |file| file.from.as_bytes() == path)
            .collect();
        let Some((first, others)) = wanted.split_first() else {
            continue;
        };
        if !entry.header().entry_type().is_file() {
            return Err(io::Error::other(format!("{} is not a file", first.from)));
        }
        let mut content = Vec::new();
        entry.take(FILE_LIMIT).read_to_end(&mut content)?;
        for file in others.iter().chain([first]) {
            store(&stage.join(&file.to), &content, file)?;
        }
    }
    match missing.first() {
        Some(file) => Err(io::Error::other(format!("it lacks {}", file.from))),
        None => Ok(()),
    }
}

fn store(path: &Path, content: &[u8], pinned: &PinnedFile) -> io::Result<()> {
    if digest(content)? != pinned.sha256 {
        return Err(io::Error::other(format!("{} is another one", pinned.from)));
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(if pinned.program { 0o755 } else { 0o644 })
        .open(path)?;
    io::Write::write_all(&mut file, content)?;
    file.sync_all()
}

fn digest(mut content: impl Read) -> io::Result<String> {
    let mut hash = Context::new(&SHA256);
    let mut buffer = vec![0; 1 << 16];
    loop {
        match content.read(&mut buffer)? {
            0 => return Ok(hex(hash.finish())),
            count => hash.update(&buffer[..count]),
        }
    }
}

fn hex(digest: ring::digest::Digest) -> String {
    digest
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lzma_rust2::{XzOptions, XzWriter};
    use std::{
        io::Write,
        os::unix::fs::PermissionsExt,
        sync::atomic::{AtomicUsize, Ordering::Relaxed},
    };

    /// A Debian package with these files.
    fn debian(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut tar = tar::Builder::new(Vec::new());
        for (path, content) in files {
            let mut header = tar::Header::new_gnu();
            header.set_mode(0o644);
            header.set_size(content.len() as u64);
            tar.append_data(&mut header, format!("./{path}"), *content)
                .unwrap();
        }
        let mut xz = XzWriter::new(Vec::new(), XzOptions::with_preset(0)).unwrap();
        xz.write_all(&tar.into_inner().unwrap()).unwrap();
        let data = xz.finish().unwrap();
        let mut package = b"!<arch>\n".to_vec();
        for (name, content) in [("debian-binary", &b"2.0"[..]), ("data.tar.xz", &data)] {
            let header = format!(
                "{name:<16}{:<12}{:<12}{:<8}{:<10}`\n",
                0,
                0,
                100_644,
                content.len()
            );
            assert_eq!(header.len(), 60);
            package.extend(header.as_bytes());
            package.extend(content);
            package.resize(package.len().next_multiple_of(2), b'\n');
        }
        package
    }

    fn pinned(from: &str, to: &str, content: &[u8]) -> PinnedFile {
        PinnedFile {
            from: from.to_owned(),
            to: to.to_owned(),
            sha256: digest(content).unwrap(),
            program: to == PROGRAM || to == "loader",
        }
    }

    fn set() -> Set {
        let package = |path: &str, files| Package {
            path: path.to_owned(),
            bytes: 0,
            sha256: String::new(),
            files,
        };
        Set {
            version: "1:10.0.13+ds-0+deb13u1".to_owned(),
            absent: vec!["ui-gtk".to_owned()],
            packages: vec![
                package("qemu", vec![pinned("usr/bin/qemu", PROGRAM, b"#!qemu")]),
                package(
                    "libc",
                    vec![
                        pinned("lib/ld.so", "lib/ld.so.1", b"#!ld"),
                        pinned("lib/ld.so", "loader", b"#!ld"),
                    ],
                ),
            ],
        }
    }

    fn served(package: &Package) -> io::Result<Vec<u8>> {
        Ok(match package.path.as_str() {
            "qemu" => debian(&[("usr/share/doc", b"text"), ("usr/bin/qemu", b"#!qemu")]),
            _ => debian(&[("lib/ld.so", b"#!ld")]),
        })
    }

    #[test]
    fn a_set_is_downloaded_once_and_repaired_when_it_changed() {
        let root = tempfile::tempdir().unwrap();
        let fetches = AtomicUsize::new(0);
        let fetch = |package: &Package| {
            fetches.fetch_add(1, Relaxed);
            served(package)
        };
        // What an interrupted run left.
        fs::create_dir_all(root.path().join(".new/lib")).unwrap();
        let engine = install_set(root.path(), &set(), fetch).unwrap();
        let name = engine.directory.file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with("10.0.13-"), "{name}");
        let (program, sha256) = engine.program();
        assert_eq!(sha256, digest(&b"#!qemu"[..]).unwrap());
        for (path, content, mode) in [
            (program.clone(), &b"#!qemu"[..], 0o755),
            (engine.directory.join("loader"), b"#!ld", 0o755),
            (engine.directory.join("lib/ld.so.1"), b"#!ld", 0o644),
            (engine.directory.join("modules/ui-gtk.so"), b"", 0o644),
        ] {
            assert_eq!(fs::read(&path).unwrap(), content);
            assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, mode);
        }
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);

        install_set(root.path(), &set(), fetch).unwrap();
        assert_eq!(fetches.load(Relaxed), 2, "a complete set needs no network");
        for program in [&program, &engine.directory.join("loader")] {
            set().runs(&engine.directory).unwrap();
            fs::set_permissions(program, fs::Permissions::from_mode(0o644)).unwrap();
            assert!(set().runs(&engine.directory).is_err());
            fs::set_permissions(program, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut verified = None;
        for damaged in [program, engine.directory.join("modules/ui-gtk.so")] {
            set().check(&engine.directory, &mut verified).unwrap();
            // A look that finds nothing new does not read the files.
            assert!(verified.is_some());
            fs::write(&damaged, "changed").unwrap();
            assert!(set().check(&engine.directory, &mut verified).is_err());
            install_set(root.path(), &set(), fetch).unwrap();
            assert_ne!(fs::read(&damaged).unwrap(), b"changed");
        }
        assert_eq!(fetches.load(Relaxed), 6);
    }

    #[test]
    fn a_failed_download_is_made_good_by_the_next_one() {
        let root = tempfile::tempdir().unwrap();
        let old = root.path().join("9.0.0-old");
        fs::create_dir(&old).unwrap();
        let unreachable = |package: &Package| match package.path.as_str() {
            "libc" => Err(io::Error::other("no route")),
            _ => served(package),
        };
        let error = install_set(root.path(), &set(), unreachable).unwrap_err();
        assert_eq!(error.to_string(), "libc: no route");
        let error = installed_set(root.path(), &set()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(old.exists());

        let engine = install_set(root.path(), &set(), served).unwrap();
        let kept = installed_set(root.path(), &set()).unwrap();
        assert_eq!(kept.directory, engine.directory);
    }

    #[test]
    fn two_that_install_at_once_wait_for_each_other() {
        let root = tempfile::tempdir().unwrap();
        let fetches = AtomicUsize::new(0);
        let fetch = |package: &Package| {
            fetches.fetch_add(1, Relaxed);
            std::thread::sleep(std::time::Duration::from_millis(50));
            served(package)
        };
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| install_set(root.path(), &set(), fetch).unwrap());
            }
        });
        assert_eq!(fetches.load(Relaxed), 2);
    }

    #[test]
    fn only_the_pinned_files_are_installed() {
        for (package, reason) in [
            (debian(&[("usr/bin/qemu", b"evil")]), "is another one"),
            (
                debian(&[("usr/bin/other", b"#!qemu")]),
                "lacks usr/bin/qemu",
            ),
            (b"!<arch>\nqemu".to_vec(), "not a package"),
        ] {
            let root = tempfile::tempdir().unwrap();
            let error = install_set(root.path(), &set(), |wanted| match wanted.path.as_str() {
                "qemu" => Ok(package.clone()),
                _ => served(wanted),
            })
            .unwrap_err();
            assert!(error.to_string().contains(reason), "{error}");
            let left = fs::read_dir(root.path()).unwrap();
            assert!(left.map(|entry| entry.unwrap().file_name()).eq([".new"]));
        }
    }

    #[test]
    fn the_pins_describe_a_whole_set_for_every_processor() {
        let pins: Pins = serde_json::from_str(PINS).unwrap();
        assert!(pins.processors.keys().eq(["aarch64", "x86_64"]));
        for base in [&pins.archive, &pins.mirror] {
            assert!(base.starts_with("https://") && base.ends_with('/'));
        }
        for set in pins.processors.values() {
            let mut places: Vec<_> = set.files().map(|file| file.to.as_str()).collect();
            for file in &places {
                let path = Path::new(file);
                assert!(
                    path.components()
                        .all(|part| matches!(part, std::path::Component::Normal(_)))
                );
            }
            for needed in [
                PROGRAM,
                "loader",
                "firmware/code.fd",
                "firmware/variables.fd",
            ] {
                assert!(places.contains(&needed), "{needed}");
            }
            for package in &set.packages {
                assert!(package.path.starts_with("pool/main/") && package.path.ends_with(".deb"));
                assert!(package.sha256.len() == 64 && package.bytes > 0);
            }
            let count = places.len();
            places.sort_unstable();
            places.dedup();
            assert_eq!(places.len(), count);
            assert!(set.files().all(|file| {
                file.program == (file.to == PROGRAM || file.to == "loader")
                    && file.sha256.len() == 64
            }));
        }
    }
}
