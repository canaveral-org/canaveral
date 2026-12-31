//! The native store for the text of the person's appearance choices.

use std::{
    fs::{self, File, Metadata},
    io::{self, Read as _, Write as _},
    os::unix::fs::{DirBuilderExt as _, MetadataExt as _},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use rustix::{
    fs::{CWD, FlockOperation, Mode, OFlags, RenameFlags, flock, open, renameat_with},
    process::getuid,
};

use super::theme::{Edit, Said};
use crate::model::themes::{Recovery, Themes};

#[derive(Clone)]
pub(super) struct Store(pub PathBuf);

pub(super) struct Changed {
    pub themes: Themes,
    pub recovery: Option<(Recovery, PathBuf)>,
    pub kept: bool,
    pub said: Said,
}

const MAX_BYTES: usize = 1024 * 1024;
const LAST_BACKUP: usize = 9;

impl Store {
    pub(super) fn load(&self) -> (Themes, Option<Recovery>) {
        self.read_choices()
            .unwrap_or_else(|_| (Themes::default(), Some(Recovery::Damaged)))
    }

    fn read_choices(&self) -> io::Result<(Themes, Option<Recovery>)> {
        Ok(self
            .read()?
            .map_or_else(Default::default, |text| Themes::recovering(&text)))
    }

    fn read(&self) -> io::Result<Option<String>> {
        match self.open() {
            Ok(file) => {
                let mut text = String::new();
                file.take((MAX_BYTES + 1) as u64)
                    .read_to_string(&mut text)?;
                if text.len() > MAX_BYTES {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                Ok(Some(text))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn open(&self) -> io::Result<File> {
        self.check_folder()?;
        let file = File::from(open(
            &self.0,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )?);
        let info = file.metadata()?;
        if !owned_file(&info) || info.mode() & 0o022 != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(file)
    }

    fn check_folder(&self) -> io::Result<()> {
        let folder = fs::symlink_metadata(self.folder())?;
        if !folder.is_dir() || folder.uid() != getuid().as_raw() || folder.mode() & 0o077 != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }

    fn lock(&self) -> io::Result<File> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(self.folder())?;
        self.check_folder()?;
        let lock = File::from(open(
            self.0.with_extension("lock"),
            // A program that starts meanwhile must not keep the lock.
            OFlags::CREATE | OFlags::RDWR | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?);
        let info = lock.metadata()?;
        if !owned_file(&info) || info.mode() & 0o077 != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            match flock(&lock, FlockOperation::NonBlockingLockExclusive) {
                Ok(()) => return Ok(lock),
                Err(error)
                    if error == rustix::io::Errno::WOULDBLOCK && Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(20));
                }
                Err(error) => return Err(error.into()),
            }
        }
    }

    /// Makes a change to what is in the file, after the ones that could not be
    /// saved before. `shown` already has those, and is used when the file can't
    /// be read.
    pub(super) fn change(
        &self,
        shown: Themes,
        unsaved: &[Edit],
        edit: &dyn Fn(&mut Themes) -> Said,
    ) -> Changed {
        let lock = self.lock();
        let read = lock.as_ref().ok().map(|_| self.read_choices());
        let from_file = matches!(read, Some(Ok(_)));
        let (mut themes, recovery) = match read {
            Some(Ok(read)) => read,
            Some(Err(_)) => (shown, Some(Recovery::Damaged)),
            None => (shown, None),
        };
        let before = themes.clone();
        let mut found = None;
        if from_file {
            for earlier in unsaved {
                if let Said::Shown(text) = earlier(&mut themes) {
                    found = Some(text);
                }
            }
        }
        let said = match (edit(&mut themes), found) {
            // An earlier change met something that nobody would see otherwise.
            (Said::Heard(_), Some(text)) => Said::Shown(text),
            (said, _) => said,
        };
        let nothing_new = themes == before && (from_file || unsaved.is_empty());
        let mut kept = false;
        let mut old = recovery.map(|reason| (reason, self.0.clone()));
        if let Ok(_lock) = lock {
            kept = nothing_new || self.write(&themes.to_text(), &mut old).is_ok();
        }
        Changed {
            themes,
            recovery: old,
            kept,
            said,
        }
    }

    fn write(&self, text: &str, old: &mut Option<(Recovery, PathBuf)>) -> io::Result<()> {
        if text.len() > MAX_BYTES {
            return Err(io::ErrorKind::InvalidData.into());
        }
        // Prepare the full replacement before moving the original out of the way.
        let mut file = tempfile::NamedTempFile::new_in(self.folder())?;
        file.write_all(text.as_bytes())?;
        file.as_file().sync_all()?;
        if let Some((_, path)) = old {
            *path = self.backup()?;
        }
        file.persist(&self.0)?;
        Ok(())
    }

    fn backup(&self) -> io::Result<PathBuf> {
        // Leave refused links, other owners' files and special files in place.
        if !owned_file(&fs::symlink_metadata(&self.0)?) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        for number in 1..=LAST_BACKUP {
            let name = if number == 1 {
                "themes.damaged.json".into()
            } else {
                format!("themes.damaged-{number}.json")
            };
            let to = self.0.with_file_name(name);
            match renameat_with(CWD, &self.0, CWD, &to, RenameFlags::NOREPLACE) {
                Ok(()) => return Ok(to),
                Err(error) if error == rustix::io::Errno::EXIST => {}
                Err(error) => return Err(error.into()),
            }
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }

    fn folder(&self) -> &Path {
        self.0.parent().expect("the store is in its own folder")
    }
}

fn owned_file(info: &Metadata) -> bool {
    info.is_file() && info.uid() == getuid().as_raw() && info.nlink() == 1
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        palette::Appearance,
        themes::{BuiltIn, Choice, Mode},
    };

    fn mode(store: &Store, mode: Mode) -> Changed {
        store.change(Themes::default(), &[], &|themes| {
            themes.mode = mode;
            Said::Heard(String::new())
        })
    }

    #[test]
    fn only_owned_regular_files_that_others_cannot_write_are_read() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};
        let folder = tempfile::tempdir().unwrap();
        fs::set_permissions(folder.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let store = Store(folder.path().join("themes.json"));
        fs::write(&store.0, Themes::default().to_text()).unwrap();
        fs::set_permissions(&store.0, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(store.load().1, None);
        assert!(mode(&store, Mode::Dark).kept);
        assert_eq!(fs::metadata(&store.0).unwrap().mode() & 0o777, 0o600);
        fs::set_permissions(&store.0, fs::Permissions::from_mode(0o666)).unwrap();
        assert_eq!(store.load().1, Some(Recovery::Damaged));
        let target = folder.path().join("original");
        fs::rename(&store.0, &target).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
        symlink(&target, &store.0).unwrap();
        assert_eq!(store.load().1, Some(Recovery::Damaged));
        assert!(!mode(&store, Mode::Light).kept);
        assert!(fs::symlink_metadata(&store.0).unwrap().is_symlink());
        fs::remove_file(&store.0).unwrap();
        fs::hard_link(&target, &store.0).unwrap();
        assert_eq!(store.load().1, Some(Recovery::Damaged));
        fs::remove_file(&store.0).unwrap();
        fs::create_dir(&store.0).unwrap();
        assert_eq!(store.load().1, Some(Recovery::Damaged));
    }

    #[test]
    fn recovery_never_replaces_an_old_backup_or_the_only_original() {
        let folder = tempfile::tempdir().unwrap();
        let store = Store(folder.path().join("appearance/themes.json"));
        assert!(mode(&store, Mode::Light).kept);
        fs::write(&store.0, "{").unwrap();
        let saved = mode(&store, Mode::Dark);
        assert_eq!(
            saved.recovery.as_ref().map(|(reason, _)| *reason),
            Some(Recovery::Damaged)
        );
        assert_eq!(fs::read_to_string(saved.recovery.unwrap().1).unwrap(), "{");
        let newer = r#"{"version":22,"new-feature":true}"#;
        fs::write(&store.0, newer).unwrap();
        let saved = mode(&store, Mode::Light);
        let (reason, backup) = saved.recovery.unwrap();
        assert_eq!(reason, Recovery::Newer);
        assert!(backup.ends_with("themes.damaged-2.json"));
        assert_eq!(fs::read_to_string(backup).unwrap(), newer);
        assert_eq!(
            fs::read_to_string(store.0.with_file_name("themes.damaged.json")).unwrap(),
            "{"
        );

        for i in 3..=LAST_BACKUP {
            fs::write(
                store.0.with_file_name(format!("themes.damaged-{i}.json")),
                "old",
            )
            .unwrap();
        }
        fs::write(&store.0, newer).unwrap();
        let refused = mode(&store, Mode::Dark);
        assert!(!refused.kept);
        assert_eq!(refused.themes.mode, Mode::Dark);
        assert_eq!(fs::read_to_string(&store.0).unwrap(), newer);
    }

    #[test]
    fn competing_writes_merge_and_wait_at_most_about_a_second() {
        let folder = tempfile::tempdir().unwrap();
        let store = Store(folder.path().join("appearance/themes.json"));
        let one = store.clone();
        let other = store.clone();
        thread::scope(|scope| {
            let one = scope.spawn(|| mode(&one, Mode::Dark));
            let other = scope.spawn(|| {
                other.change(Themes::default(), &[], &|themes| {
                    themes.select(Choice::BuiltIn(BuiltIn::Harbour));
                    Said::Heard(String::new())
                })
            });
            assert!(one.join().unwrap().kept);
            assert!(other.join().unwrap().kept);
        });
        let (themes, _) = store.load();
        assert_eq!(themes.mode, Mode::Dark);
        assert_eq!(
            themes.choice(Appearance::Dark),
            Choice::BuiltIn(BuiltIn::Harbour)
        );
        let held = store.lock().unwrap();
        let flags = rustix::io::fcntl_getfd(&held).unwrap();
        assert!(flags.contains(rustix::io::FdFlags::CLOEXEC));
        let started = Instant::now();
        let change = store.change(themes, &[], &|themes| {
            themes.mode = Mode::Light;
            Said::Heard(String::new())
        });
        assert!(!change.kept);
        assert_eq!(change.themes.mode, Mode::Light);
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(store.load().0.mode, Mode::Dark);
        drop(held);
    }

    #[test]
    fn a_change_that_is_only_shown_is_never_called_saved() {
        let folder = tempfile::tempdir().unwrap();
        let store = Store(folder.path().join("appearance/themes.json"));
        assert!(mode(&store, Mode::Light).kept);
        let dark: Edit = std::sync::Arc::new(|themes: &mut Themes| {
            themes.mode = Mode::Dark;
            Said::Heard(String::new())
        });
        let nothing = |_: &mut Themes| Said::Heard(String::new());
        let held = store.lock().unwrap();
        let shown = store.change(store.load().0, &[], &*dark);
        assert!(!shown.kept);
        drop(held);

        // A folder in place of the file can't be read, and has no room for a copy.
        fs::remove_file(&store.0).unwrap();
        fs::create_dir(&store.0).unwrap();
        let again = store.change(shown.themes, std::slice::from_ref(&dark), &nothing);
        assert!(!again.kept);
        assert_eq!(again.themes.mode, Mode::Dark);

        fs::remove_dir(&store.0).unwrap();
        let saved = store.change(again.themes, &[dark], &nothing);
        assert!(saved.kept);
        assert_eq!(store.load().0.mode, Mode::Dark);
    }
}
