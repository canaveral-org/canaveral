//! Puts a verified build in the place of the running one, and puts the running
//! one back when the new one does not start.
//!
//! The app is replaced as a whole by one exchange of two folders, so there is
//! never half an app. Sign-ins and settings are elsewhere and stay as they are.

use std::{
    fs,
    io::Read as _,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, MutexGuard, PoisonError,
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

use rustix::{
    buffer::spare_capacity,
    fs::{getxattr, renameat_with, setxattr, RenameFlags, XattrFlags, CWD},
};
use serde_json::Value;
use tempfile::TempDir;

use super::{source, Offer, Problem, Refusal, Source, Track};

const IDENTIFIER: &str = "com.canaveral.console";
const EXECUTABLE: &str = "Contents/MacOS/canaveral-console";
/// The name of the folder beside the app that an update is prepared in.
const WORK: &str = ".canaveral-console-update-";
const STARTED: &str = "started";
/// The first argument of a build that an update started, before the folder in
/// which it says that its window is open.
pub const UPDATED: &str = "--updated";
/// The person's track, kept on the app itself so that it goes with the app.
const TRACK: &str = "com.canaveral.console.track";

/// The app that is running, in a place where it can be replaced.
#[derive(Clone, Debug)]
pub struct Installed {
    pub app: PathBuf,
}

impl Installed {
    /// The app that `executable` belongs to.
    pub fn of(executable: &Path) -> Result<Self, Problem> {
        let app = executable
            .ends_with(EXECUTABLE)
            .then(|| executable.ancestors().nth(3))
            .flatten()
            .filter(|app| app.extension().is_some_and(|extension| extension == "app"))
            .ok_or(Problem::NotAnApp)?;
        // macOS runs an app that nobody moved from a read-only copy.
        if app
            .components()
            .any(|part| part.as_os_str() == "AppTranslocation")
        {
            return Err(Problem::NotMoved);
        }
        Ok(Self {
            app: app.to_owned(),
        })
    }

    /// The track that the person chose, stable when none was.
    pub fn track(&self) -> Track {
        let mut name = Vec::with_capacity(16);
        getxattr(&self.app, TRACK, spare_capacity(&mut name))
            .ok()
            .and_then(|_| Track::named(std::str::from_utf8(&name).ok()?))
            .unwrap_or_default()
    }

    pub fn set_track(&self, track: Track) -> Result<(), Problem> {
        setxattr(
            &self.app,
            TRACK,
            track.name().as_bytes(),
            XattrFlags::empty(),
        )
        .map_err(|_| Problem::NotWritable)
    }

    fn work(&self) -> Result<TempDir, Problem> {
        let beside = self.app.parent().ok_or(Problem::NotAnApp)?;
        remove_abandoned(beside);
        // Only this person can enter it, so nobody swaps what is checked.
        tempfile::Builder::new()
            .prefix(WORK)
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(beside)
            .map_err(|_| Problem::NotWritable)
    }

    /// Downloads the build and checks everything about it. The running app is
    /// not touched.
    pub fn prepare(
        &self,
        offer: &Offer,
        source: &dyn Source,
        quitting: &Quitting,
    ) -> Result<Prepared, Problem> {
        if !system_version().is_some_and(|system| offer.runs_on(&system)) {
            return Err(Problem::NeedsSystem(offer.minimum_system.clone()));
        }
        // Until the download is there, quitting waits for its folder to go.
        let downloading = quitting.hold();
        let work = self.work()?;
        let archive = work.path().join("download.zip");
        source.fetch(&source::tag(offer), &offer.archive, offer.size, &archive)?;
        drop(downloading);
        let bytes = fs::read(&archive).map_err(|_| Problem::Unreachable)?;
        if !offer.matches(&bytes) {
            return Err(Refusal::Changed.into());
        }
        drop(bytes);
        let unpacked = work.path().join("new");
        let changed = || Problem::from(Refusal::Changed);
        output("/usr/bin/ditto", |ditto| {
            ditto.args(["-x", "-k"]).arg(&archive).arg(&unpacked)
        })
        .ok_or_else(changed)?;
        let _ = fs::remove_file(&archive);
        // The archive holds the app and nothing else, under any name.
        let entries: Vec<_> = fs::read_dir(&unpacked)
            .map_err(|_| changed())?
            .filter_map(|entry| Some(entry.ok()?.path()))
            .collect();
        let [app] = &entries[..] else {
            return Err(changed());
        };
        let staged = self.staged(work.path());
        fs::rename(app, &staged).map_err(|_| changed())?;
        self.check(&staged, offer)?;
        // On the disk before it takes the place of the app that works, so a
        // power cut cannot leave half of it there.
        flush(&staged).map_err(|_| Problem::NotWritable)?;
        let staged = Self { app: staged };
        staged.set_track(self.track())?;
        Ok(Prepared {
            installed: self.clone(),
            number: offer.number,
            work,
        })
    }

    /// Where an update keeps the app that is not in use. It has the name of
    /// the app, so that a person can open it from there.
    fn staged(&self, work: &Path) -> PathBuf {
        work.join(self.app.file_name().unwrap_or_default())
    }

    /// Whether `staged` is the app that the offer describes, signed by whoever
    /// signed the running one, and whether it runs on this Mac.
    fn check(&self, staged: &Path, offer: &Offer) -> Result<(), Problem> {
        let information = information(staged).ok_or(Refusal::Changed)?;
        if !fs::symlink_metadata(staged).is_ok_and(|metadata| metadata.is_dir())
            || information["CFBundleIdentifier"] != IDENTIFIER
            || information["CFBundleShortVersionString"] != offer.version.as_str()
            || information["CFBundleVersion"] != offer.number.to_string().as_str()
        {
            return Err(Refusal::Changed.into());
        }
        let mut requirement = format!("identifier \"{IDENTIFIER}\"");
        if let Some(team) = team(&self.app).ok_or(Refusal::OtherSigner)? {
            requirement +=
                &format!(" and anchor apple generic and certificate leaf[subject.OU] = \"{team}\"");
        }
        output("/usr/bin/codesign", |codesign| {
            codesign
                .args(["--verify", "--deep", "--strict"])
                .arg(format!("-R={requirement}"))
                .arg(staged)
        })
        .ok_or(Refusal::OtherSigner)?;
        let says = output(staged.join(EXECUTABLE), |app| app.arg("--version"))
            .ok_or(Problem::DoesNotStart)?;
        if says.trim() != format!("canaveral-console {}", offer.build()) {
            return Err(Refusal::Changed.into());
        }
        Ok(())
    }
}

/// A checked build beside the running one, on the same disk. Dropping it
/// removes it.
pub struct Prepared {
    installed: Installed,
    number: u64,
    work: TempDir,
}

/// Lets the Console quit while it downloads a build or is being replaced. Only
/// this process can put the older app back, so quitting does that first.
#[derive(Clone, Default)]
pub struct Quitting(Arc<(AtomicBool, Mutex<()>)>);

impl Quitting {
    /// Stops a download or an installation. When this returns, the new app has
    /// started or the older one is in its place, and no exchange follows.
    pub fn stop(&self) {
        self.0 .0.store(true, Ordering::SeqCst);
        drop(self.hold());
    }

    pub(super) fn asked(&self) -> bool {
        self.0 .0.load(Ordering::SeqCst)
    }

    /// Held during what quitting has to wait for: a download, which it stops,
    /// and an exchange of the apps until that is final.
    pub(super) fn hold(&self) -> MutexGuard<'_, ()> {
        self.0 .1.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Prepared {
    /// Exchanges the two apps, starts the new one and waits until its window
    /// is open. If that does not happen within `patience`, they are exchanged
    /// again, and at once when the person quits. `current` is the running build.
    pub fn install(
        self,
        current: u64,
        patience: Duration,
        quitting: &Quitting,
    ) -> Result<(), Problem> {
        let _held = quitting.hold();
        // Dropped before the lock is, so that quitting leaves no folder behind.
        let this = self;
        let app = &this.installed.app;
        let number = |app: &Path| -> Option<u64> {
            information(app)?["CFBundleVersion"].as_str()?.parse().ok()
        };
        // Another Console may have updated the app since this one started.
        if number(app) != Some(current) {
            return Err(Problem::Replaced);
        }
        if quitting.asked() {
            return Err(Problem::DoesNotStart);
        }
        let staged = this.installed.staged(this.work.path());
        let exchange = || renameat_with(CWD, &staged, CWD, app, RenameFlags::EXCHANGE);
        exchange().map_err(|_| Problem::NotWritable)?;
        // Started directly and not by macOS, so that it gets the same settings
        // from its environment.
        let started = Command::new(app.join(EXECUTABLE))
            .arg(UPDATED)
            .arg(this.work.path())
            .stdin(Stdio::null())
            .spawn()
            .is_ok_and(|child| wait(child, &this.work.path().join(STARTED), patience, quitting));
        if started {
            // The older app goes only once the exchange itself is on the disk.
            let _ = app.parent().map(sync);
            return Ok(());
        }
        if exchange().is_err() || number(app) != Some(current) {
            // Keep both apps: one of them is the version that worked.
            let kept = this.installed.staged(&this.work.keep());
            return Err(Problem::NotRestored(kept));
        }
        debug_assert!(this.number > current);
        Err(Problem::DoesNotStart)
    }
}

/// Writes a folder and everything in it to the disk.
fn flush(path: &Path) -> std::io::Result<()> {
    let kind = fs::symlink_metadata(path)?.file_type();
    if kind.is_dir() {
        for entry in fs::read_dir(path)? {
            flush(&entry?.path())?;
        }
    }
    if kind.is_dir() || kind.is_file() {
        sync(path)?;
    }
    Ok(())
}

fn sync(path: &Path) -> std::io::Result<()> {
    fs::File::open(path)?.sync_all()
}

/// Waits for a new build to say that it started, and stops one that does not,
/// or that has not yet when the person quits.
fn wait(mut child: Child, started: &Path, patience: Duration, quitting: &Quitting) -> bool {
    let end = Instant::now() + patience;
    while Instant::now() < end {
        if started.exists() {
            return true;
        }
        if !matches!(child.try_wait(), Ok(None)) {
            return false;
        }
        if quitting.asked() {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
    false
}

/// Tells the build that started this one that the window is open. Does
/// nothing when no update started it.
pub fn confirm(mut arguments: impl Iterator<Item = std::ffi::OsString>) {
    if arguments.next().is_none_or(|argument| argument != UPDATED) {
        return;
    }
    let Some(work) = arguments.next().map(PathBuf::from) else {
        return;
    };
    if is_work(&work) {
        let _ = fs::File::create_new(work.join(STARTED));
    }
}

fn is_work(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.to_string_lossy().starts_with(WORK))
}

/// Removes what an update left behind when the Mac stopped in the middle of it.
/// A day is longer than any update takes.
fn remove_abandoned(directory: &Path) {
    let day = Duration::from_secs(24 * 60 * 60);
    let old = |path: &Path| {
        let metadata = fs::symlink_metadata(path).ok()?;
        let age = SystemTime::now().duration_since(metadata.modified().ok()?);
        Some(metadata.is_dir() && age.ok()? > day)
    };
    for entry in fs::read_dir(directory).into_iter().flatten().flatten() {
        let path = entry.path();
        if is_work(&path) && old(&path) == Some(true) {
            let _ = fs::remove_dir_all(path);
        }
    }
}

/// The app's Info.plist.
fn information(app: &Path) -> Option<Value> {
    let text = output("/usr/bin/plutil", |plutil| {
        plutil
            .args(["-convert", "json", "-o", "-"])
            .arg(app.join("Contents/Info.plist"))
    })?;
    serde_json::from_str(&text).ok()
}

/// The Apple developer team that signed the app, `Some(None)` for a build that
/// no team signed, or `None` when that cannot be read.
fn team(app: &Path) -> Option<Option<String>> {
    let result = Command::new("/usr/bin/codesign")
        .args(["--display", "--verbose=2"])
        .arg(app)
        .output()
        .ok()?;
    // It describes the signature on its error output.
    let team = String::from_utf8(result.stderr).ok()?;
    let team = team
        .lines()
        .find_map(|line| line.strip_prefix("TeamIdentifier="))?;
    let plain = team.bytes().all(|byte| byte.is_ascii_alphanumeric());
    match team {
        "not set" => Some(None),
        team => plain.then(|| Some(team.to_owned())),
    }
}

fn system_version() -> Option<String> {
    output("/usr/bin/sw_vers", |command| command.arg("-productVersion"))
        .map(|text| text.trim().to_owned())
}

/// What a program prints, or `None` when it fails or takes a minute.
fn output(
    program: impl AsRef<std::ffi::OsStr>,
    arguments: impl FnOnce(&mut Command) -> &mut Command,
) -> Option<String> {
    let mut command = Command::new(program);
    arguments(&mut command)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = command.spawn().ok()?;
    // What these print fits in the pipe, so it can be read at the end.
    let end = Instant::now() + Duration::from_secs(60);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < end => thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let mut text = String::new();
    child.stdout?.read_to_string(&mut text).ok()?;
    status.success().then_some(text)
}
