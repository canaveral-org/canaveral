use std::{
    fs,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::Command,
    sync::Mutex,
    time::Instant,
};

use ring::{
    digest,
    signature::{Ed25519KeyPair, KeyPair as _},
};
use serde_json::json;

use super::*;

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const ANSWERS: &str = "Contents/MacOS/canaveral-console";

fn pair(seed: u8) -> Ed25519KeyPair {
    Ed25519KeyPair::from_seed_unchecked(&[seed; 32]).unwrap()
}

/// Seed 1 signs dev and nightly, seed 2 stable.
fn keys() -> Keys {
    let public = |seed| vec![pair(seed).public_key().as_ref().to_vec()];
    Keys {
        preview: public(1),
        stable: public(2),
    }
}

fn encode(bytes: &[u8]) -> String {
    const DIGITS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::new();
    for chunk in bytes.chunks(3) {
        let mut group = [0; 3];
        group[..chunk.len()].copy_from_slice(chunk);
        let bits = u32::from_be_bytes([0, group[0], group[1], group[2]]);
        for place in 0..4 {
            text.push(if place <= chunk.len() {
                char::from(DIGITS[(bits >> (18 - 6 * place) & 63) as usize])
            } else {
                '='
            });
        }
    }
    text
}

fn sign(seed: u8, manifest: &[u8]) -> Vec<u8> {
    let signed = [b"canaveral-console-update-v1\n", manifest].concat();
    encode(pair(seed).sign(&signed).as_ref()).into_bytes()
}

fn manifest(track: Track, number: u64, archive: &[u8]) -> serde_json::Value {
    let sha256 = digest::digest(&digest::SHA256, archive);
    let sha256: String = sha256.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    json!({
        "format": 1, "product": "canaveral-console", "target": "macos-arm64",
        "track": track.name(), "version": "1.2.3", "build": number, "commit": COMMIT,
        "minimum_system": "15.0",
        "archive": {
            "name": format!("canaveral-console-1.2.3-{number}-macos-arm64.zip"),
            "sha256": sha256, "size": archive.len(),
        },
    })
}

fn verify(seed: u8, manifest: &serde_json::Value, track: Track) -> Result<Offer, Refusal> {
    let bytes = manifest.to_string().into_bytes();
    Offer::verify(&bytes, &sign(seed, &bytes), &keys(), track, 10)
}

#[test]
fn a_build_says_its_version_number_and_commit() {
    let packaged = Build {
        version: "1.2.3",
        number: Some(45),
        commit: Some("abc"),
    };
    assert_eq!(packaged.to_string(), "1.2.3 (build 45, commit abc)");
    let shown = crate::model::text::update::version(packaged);
    assert_eq!(shown, "Canaveral Console 1.2.3 (build 45)");
    let source = Build {
        number: None,
        ..packaged
    };
    assert_eq!(source.to_string(), "1.2.3 (built from source)");
}

#[test]
fn only_the_key_of_the_track_makes_an_update() {
    for (track, own, other) in [
        (Track::Dev, 1, 2),
        (Track::Nightly, 1, 2),
        (Track::Stable, 2, 1),
    ] {
        let good = manifest(track, 11, b"app");
        assert_eq!(verify(own, &good, track).unwrap().number, 11);
        assert_eq!(verify(other, &good, track), Err(Refusal::NotSigned));
        assert_eq!(verify(3, &good, track), Err(Refusal::NotSigned));
    }
    // A build for nightly is not one for dev, though one key signs both.
    let nightly = manifest(Track::Nightly, 11, b"app");
    assert_eq!(verify(1, &nightly, Track::Dev), Err(Refusal::NotForThisApp));
}

#[test]
fn a_changed_or_unsigned_description_is_refused() {
    let bytes = manifest(Track::Stable, 11, b"app").to_string().into_bytes();
    let signature = sign(2, &bytes);
    let check = |bytes: &[u8], signature: &[u8]| {
        Offer::verify(bytes, signature, &keys(), Track::Stable, 10).map(|offer| offer.number)
    };
    assert_eq!(check(&bytes, &signature), Ok(11));
    let changed = String::from_utf8(bytes.clone())
        .unwrap()
        .replace("1.2.3", "1.2.4");
    assert_eq!(
        check(changed.as_bytes(), &signature),
        Err(Refusal::NotSigned)
    );
    // The key's signature over the bare description counts for nothing.
    let bare = encode(pair(2).sign(&bytes).as_ref());
    for wrong in [bare.as_bytes(), b"", b"not base64", &signature[4..]] {
        assert_eq!(check(&bytes, wrong), Err(Refusal::NotSigned));
    }
}

#[test]
fn an_older_build_or_one_for_something_else_is_refused() {
    for number in [1, 9, 10] {
        let old = manifest(Track::Stable, number, b"app");
        assert_eq!(verify(2, &old, Track::Stable), Err(Refusal::NotNewer));
    }
    let wrong = [
        ("format", json!(2)),
        ("product", json!("canaverald")),
        ("target", json!("macos-x64")),
        ("version", json!("../1.2.3")),
        ("build", json!("11")),
    ];
    for (field, value) in wrong {
        let mut other = manifest(Track::Stable, 11, b"app");
        other[field] = value;
        let refused = verify(2, &other, Track::Stable);
        assert_eq!(refused, Err(Refusal::NotForThisApp), "{field}");
    }
}

#[test]
fn a_build_for_a_later_macos_is_not_for_this_one() {
    let offer = verify(2, &manifest(Track::Stable, 11, b"app"), Track::Stable).unwrap();
    for (system, runs) in [
        ("14.7.1", false),
        ("15.0", true),
        ("15", true),
        ("27.2", true),
    ] {
        assert_eq!(offer.runs_on(system), runs, "{system}");
    }
}

/// The release tooling signed this one, so both read the same format.
#[test]
fn a_build_that_the_release_tooling_signed_is_accepted() {
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../tools/release/fixtures/console-update.json"
    ))
    .unwrap();
    let text = |name: &str| fixture[name].as_str().unwrap().to_owned();
    let keys = Keys {
        preview: manifest::parse(&text("public_key")).unwrap(),
        stable: Vec::new(),
    };
    let offer = Offer::verify(
        text("manifest").as_bytes(),
        text("signature").as_bytes(),
        &keys,
        Track::Dev,
        1,
    );
    assert_eq!(offer.unwrap().version, "1.2.3");
}

/// Releases in a folder: `<tag>/<file>`.
struct Folder {
    root: PathBuf,
    asked: Mutex<Vec<String>>,
}

impl Source for Folder {
    fn list(&self) -> Result<Vec<u8>, Problem> {
        let mut releases = vec![json!({ "tag_name": "v9.9.9" }), json!({ "tag_name": null })];
        for entry in fs::read_dir(&self.root).unwrap() {
            let tag = entry.unwrap().file_name().into_string().unwrap();
            releases.push(json!({ "tag_name": tag, "draft": false }));
        }
        releases.push(json!({ "tag_name": "console-stable-999", "draft": true }));
        Ok(json!(releases).to_string().into_bytes())
    }

    fn fetch(&self, tag: &str, name: &str, _: u64, path: &Path) -> Result<(), Problem> {
        self.asked.lock().unwrap().push(format!("{tag}/{name}"));
        fs::copy(self.root.join(tag).join(name), path).map_err(|_| Problem::Unreachable)?;
        Ok(())
    }
}

/// An app that build 10 runs from, and releases to update it from.
struct Mac {
    directory: tempfile::TempDir,
    source: Arc<Folder>,
}

/// A new build that starts, as the Console does.
const STARTS: &str = "[ \"$1\" = --updated ] && : > \"$2/started\"; exec sleep 5";

impl Mac {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("releases");
        fs::create_dir(&root).unwrap();
        let mac = Self {
            source: Arc::new(Folder {
                root,
                asked: Mutex::default(),
            }),
            directory,
        };
        make_app(&mac.app(), 10, STARTS);
        mac
    }

    fn app(&self) -> PathBuf {
        self.directory
            .path()
            .join("Applications/Canaveral Console.app")
    }

    fn setup(&self) -> Setup {
        Setup {
            installed: Installed::of(&self.app().join(ANSWERS)).unwrap(),
            number: 10,
            keys: keys(),
            source: self.source.clone(),
            quitting: Quitting::default(),
        }
    }

    /// Releases `number` on stable with an app that says it is `says`.
    fn release(&self, number: u64, says: u64, starts: &str) -> PathBuf {
        self.release_after(number, says, starts, |_| ())
    }

    /// The same, with something done to the app after it was signed.
    fn release_after(
        &self,
        number: u64,
        says: u64,
        starts: &str,
        change: impl FnOnce(&Path),
    ) -> PathBuf {
        let made = self.directory.path().join("made/Canaveral Console.app");
        make_app(&made, says, starts);
        change(&made);
        let release = self.source.root.join(format!("console-stable-{number}"));
        fs::create_dir(&release).unwrap();
        let archive = self.directory.path().join("made.zip");
        run("/usr/bin/ditto", |ditto| {
            ditto
                .args(["-c", "-k", "--sequesterRsrc", "--keepParent"])
                .args([&made, &archive])
        });
        let bytes = fs::read(&archive).unwrap();
        let manifest = manifest(Track::Stable, number, &bytes);
        let name = manifest["archive"]["name"].as_str().unwrap().to_owned();
        let text = manifest.to_string().into_bytes();
        fs::write(release.join(source::SIGNATURE), sign(2, &text)).unwrap();
        fs::write(release.join(source::MANIFEST), text).unwrap();
        fs::write(release.join(&name), bytes).unwrap();
        fs::remove_dir_all(made).unwrap();
        release.join(name)
    }

    fn update(&self) -> Result<(), Problem> {
        let setup = self.setup();
        let offer = setup.check(Track::Stable)?.expect("a newer build");
        setup
            .installed
            .prepare(&offer, &*setup.source, &setup.quitting)?
            .install(10, Duration::from_secs(2), &setup.quitting)
    }

    fn installed_number(&self) -> String {
        let says = Command::new(self.app().join(ANSWERS))
            .arg("--version")
            .output()
            .unwrap();
        String::from_utf8(says.stdout).unwrap().trim().to_owned()
    }

    /// What is beside the app. An update leaves nothing.
    fn beside(&self) -> usize {
        fs::read_dir(self.app().parent().unwrap()).unwrap().count()
    }
}

fn run(program: &str, arguments: impl FnOnce(&mut Command) -> &mut Command) {
    let mut command = Command::new(program);
    assert!(arguments(&mut command).output().unwrap().status.success());
}

/// A small signed app whose program is a script.
fn make_app(app: &Path, number: u64, starts: &str) {
    let program = app.join(ANSWERS);
    fs::create_dir_all(program.parent().unwrap()).unwrap();
    let information = json!({
        "CFBundleIdentifier": "com.canaveral.console",
        "CFBundleExecutable": "canaveral-console",
        "CFBundlePackageType": "APPL",
        "CFBundleShortVersionString": "1.2.3",
        "CFBundleVersion": number.to_string(),
    });
    let plist = app.join("Contents/Info.plist");
    fs::write(&plist, information.to_string()).unwrap();
    run("/usr/bin/plutil", |plutil| {
        plutil.args(["-convert", "xml1"]).arg(&plist)
    });
    let says = format!("canaveral-console 1.2.3 (build {number}, commit {COMMIT})");
    let script =
        format!("#!/bin/sh\nif [ \"$1\" = --version ]; then echo '{says}'; exit; fi\n{starts}\n");
    fs::write(&program, script).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    run("/usr/bin/codesign", |codesign| {
        codesign.args(["--force", "--sign", "-"]).arg(app)
    });
}

#[test]
#[cfg_attr(not(target_os = "macos"), ignore = "needs the tools of macOS")]
fn the_newest_build_of_the_track_replaces_the_app() {
    let mac = Mac::new();
    mac.release(11, 11, STARTS);
    mac.release(12, 12, STARTS);
    fs::create_dir(mac.source.root.join("console-dev-13")).unwrap();
    mac.setup().installed.set_track(Track::Stable).unwrap();
    assert_eq!(mac.update(), Ok(()));
    assert!(mac.installed_number().contains("build 12"));
    // The person's choice went along, and the older app is gone.
    assert_eq!(mac.setup().installed.track(), Track::Stable);
    assert_eq!(mac.beside(), 1);
}

#[test]
#[cfg_attr(not(target_os = "macos"), ignore = "needs the tools of macOS")]
fn the_track_is_kept_on_the_app() {
    let mac = Mac::new();
    assert_eq!(mac.setup().installed.track(), Track::Stable);
    mac.setup().installed.set_track(Track::Nightly).unwrap();
    assert_eq!(mac.setup().installed.track(), Track::Nightly);
}

#[test]
#[cfg_attr(not(target_os = "macos"), ignore = "needs the tools of macOS")]
fn a_changed_archive_or_another_app_is_refused_and_the_app_stays() {
    let refused = |mac: &Mac, why: Problem| {
        assert_eq!(mac.update(), Err(why));
        assert!(mac.installed_number().contains("build 10"));
        assert_eq!(mac.beside(), 1);
    };
    let mac = Mac::new();
    let archive = mac.release(11, 11, STARTS);
    let mut bytes = fs::read(&archive).unwrap();
    bytes[20] ^= 1;
    fs::write(&archive, bytes).unwrap();
    refused(&mac, Refusal::Changed.into());
    // The archive is the signed one, but it holds an older app.
    let mac = Mac::new();
    mac.release(11, 9, STARTS);
    refused(&mac, Refusal::Changed.into());
    // The app was changed after it was signed, and says what it should.
    let mac = Mac::new();
    mac.release_after(11, 11, STARTS, |app| {
        let program = app.join(ANSWERS);
        let script = fs::read_to_string(&program).unwrap() + "# changed\n";
        fs::write(program, script).unwrap();
    });
    refused(&mac, Refusal::OtherSigner.into());
    // The download broke off.
    let mac = Mac::new();
    fs::remove_file(mac.release(11, 11, STARTS)).unwrap();
    refused(&mac, Problem::Unreachable);
}

#[test]
#[cfg_attr(not(target_os = "macos"), ignore = "needs the tools of macOS")]
fn a_build_that_does_not_start_is_taken_back() {
    // One quits at once and one never opens its window.
    for starts in ["exit 1", "exec sleep 60"] {
        let mac = Mac::new();
        mac.release(11, 11, starts);
        assert_eq!(mac.update(), Err(Problem::DoesNotStart));
        assert!(mac.installed_number().contains("build 10"));
        assert_eq!(mac.beside(), 1);
    }
}

/// A download that takes a minute.
struct Slow(Quitting);

impl Source for Slow {
    fn list(&self) -> Result<Vec<u8>, Problem> {
        Err(Problem::Unreachable)
    }

    fn fetch(&self, _: &str, _: &str, _: u64, _: &Path) -> Result<(), Problem> {
        let download = Command::new("/bin/sleep").arg("60").spawn().unwrap();
        source::finish(download, &self.0)
            .then_some(())
            .ok_or(Problem::Unreachable)
    }
}

#[test]
#[cfg_attr(not(target_os = "macos"), ignore = "needs the tools of macOS")]
fn quitting_stops_a_download_and_leaves_nothing_of_it() {
    let mac = Mac::new();
    mac.release(11, 11, STARTS);
    let setup = mac.setup();
    let offer = setup.check(Track::Stable).unwrap().expect("a newer build");
    let begun = Instant::now();
    std::thread::scope(|scope| {
        let prepared = scope.spawn(|| {
            let slow = Slow(setup.quitting.clone());
            setup
                .installed
                .prepare(&offer, &slow, &setup.quitting)
                .err()
        });
        while mac.beside() == 1 {
            assert!(!prepared.is_finished(), "it did not download");
            std::thread::sleep(Duration::from_millis(5));
        }
        setup.quitting.stop();
        assert_eq!(mac.beside(), 1);
        assert_eq!(prepared.join().unwrap(), Some(Problem::Unreachable));
    });
    assert!(begun.elapsed() < Duration::from_secs(30));
}

#[test]
#[cfg_attr(not(target_os = "macos"), ignore = "needs the tools of macOS")]
fn an_older_release_is_not_even_fetched() {
    let mac = Mac::new();
    mac.release(9, 9, STARTS);
    mac.release(10, 10, STARTS);
    assert_eq!(mac.setup().check(Track::Stable), Ok(None));
    assert_eq!(*mac.source.asked.lock().unwrap(), Vec::<String>::new());
}

#[test]
#[cfg_attr(not(target_os = "macos"), ignore = "needs the tools of macOS")]
fn an_app_where_it_cannot_be_replaced_says_so() {
    let of = |path: &str| Installed::of(Path::new(path)).map(|installed| installed.app);
    assert_eq!(
        of("/Applications/Console.app/Contents/MacOS/canaveral-console"),
        Ok("/Applications/Console.app".into())
    );
    assert_eq!(
        of(
            "/private/var/folders/x/AppTranslocation/1/d/Console.app/Contents/MacOS/canaveral-console"
        ),
        Err(Problem::NotMoved)
    );
    assert_eq!(
        of("/work/target/debug/canaveral-console"),
        Err(Problem::NotAnApp)
    );
    let mac = Mac::new();
    mac.release(11, 11, STARTS);
    let folder = mac.app().parent().unwrap().to_owned();
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o555)).unwrap();
    let refused = mac.update();
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(refused, Err(Problem::NotWritable));
}

#[test]
fn a_started_build_says_so_only_in_an_update_folder() {
    let directory = tempfile::tempdir().unwrap();
    let work = directory.path().join(".canaveral-console-update-x");
    fs::create_dir(&work).unwrap();
    let confirm = |first: &str, folder: &Path| {
        install::confirm([first.into(), folder.as_os_str().to_owned()].into_iter());
        folder.join("started").exists()
    };
    assert!(!confirm("--other", &work));
    assert!(!confirm("--updated", directory.path()));
    assert!(confirm("--updated", &work));
}

mod panel {
    use std::{thread, time::Instant};

    use gpui_kit::{AnyWindowHandle, TestAppContext, test::TestWindowExt as _};

    use super::*;
    use crate::{kit, model::text::update as text, update::panel::UpdatePanel};

    async fn open(cx: &mut TestAppContext, setup: Result<Setup, Problem>) -> AnyWindowHandle {
        cx.executor().allow_parking();
        cx.update(|cx| {
            kit::init(cx);
            bridge::init(cx);
            start(setup, cx);
            gpui_kit::open_window(crate::window_options(), cx, |_, cx| {
                cx.new(UpdatePanel::new)
            })
        })
        .await
        .unwrap()
        .0
    }

    fn settle(cx: &mut TestAppContext) {
        let end = Instant::now() + Duration::from_secs(60);
        loop {
            cx.run_until_parked();
            if cx.update(|cx| bridge::pending(cx)) == 0 {
                break cx.run_until_parked();
            }
            assert!(Instant::now() < end, "the updater did not finish");
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn spoken(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
        gpui_kit::VisualTestContext::from_window(window, cx).simulate_accessibility_activation();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.debug_a11y_tree_json().unwrap()
        })
        .unwrap()
    }

    fn click(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click(id, cx);
        })
        .unwrap();
        settle(cx);
    }

    #[gpui_kit::test]
    #[cfg_attr(not(target_os = "macos"), ignore = "needs the tools of macOS")]
    async fn nothing_is_installed_until_the_person_agrees(cx: &mut TestAppContext) {
        let mac = Mac::new();
        mac.release(11, 11, STARTS);
        let window = open(cx, Ok(mac.setup())).await;
        settle(cx);
        let said = spoken(cx, window);
        assert!(
            said.contains("Version 1.2.3 (build 11) is available."),
            "{said}"
        );
        assert!(mac.installed_number().contains("build 10"));
        // Only the description and its signature were fetched.
        assert_eq!(mac.source.asked.lock().unwrap().len(), 2);
        click(cx, window, "install-update");
        assert!(mac.installed_number().contains("build 11"));
    }

    #[gpui_kit::test]
    #[cfg_attr(not(target_os = "macos"), ignore = "needs the tools of macOS")]
    async fn quitting_before_the_new_build_has_started_puts_this_one_back(cx: &mut TestAppContext) {
        let mac = Mac::new();
        mac.release(11, 11, "exec sleep 60");
        let window = open(cx, Ok(mac.setup())).await;
        settle(cx);
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("install-update", cx);
        })
        .unwrap();
        let end = Instant::now() + Duration::from_secs(60);
        while !mac.installed_number().contains("build 11") {
            assert!(Instant::now() < end, "the apps were not exchanged");
            cx.run_until_parked();
            thread::sleep(Duration::from_millis(5));
        }
        // The new build has a minute to start. Quitting does not wait for it.
        let quit = Instant::now();
        cx.quit();
        assert!(mac.installed_number().contains("build 10"));
        assert_eq!(mac.beside(), 1);
        assert!(quit.elapsed() < Duration::from_secs(20));
    }

    #[gpui_kit::test]
    #[cfg_attr(not(target_os = "macos"), ignore = "needs the tools of macOS")]
    async fn a_refused_build_says_why_and_can_be_asked_for_again(cx: &mut TestAppContext) {
        let mac = Mac::new();
        let archive = mac.release(11, 11, STARTS);
        fs::write(
            archive.with_file_name(source::SIGNATURE),
            "bm90IHNpZ25lZA==",
        )
        .unwrap();
        let window = open(cx, Ok(mac.setup())).await;
        settle(cx);
        let said = spoken(cx, window);
        assert!(said.contains("is not signed by Canaveral"), "{said}");
        assert!(!said.contains(text::INSTALL), "{said}");
        fs::remove_dir_all(archive.parent().unwrap()).unwrap();
        click(cx, window, "check-update");
        assert!(spoken(cx, window).contains("There is no newer build."));
    }

    #[gpui_kit::test]
    async fn an_app_without_update_keys_looks_for_nothing_and_shows_no_error(
        cx: &mut TestAppContext,
    ) {
        let app = Path::new("/Applications/Console.app/Contents/MacOS/canaveral-console");
        // Only the keys make the difference.
        assert!(Setup::of(Some(keys()), Some(10), app).is_ok());
        let window = open(cx, Setup::of(None, Some(10), app)).await;
        for _ in 0..3 {
            // Nothing was started, now or on a later day.
            assert_eq!(cx.update(|cx| bridge::pending(cx)), 0);
            cx.update(|cx| {
                let updater = Updater::global(cx);
                updater.update(cx, |updater, cx| updater.check(cx));
                assert_eq!(updater.read(cx).state(), &State::Off(Problem::NotAnApp));
            });
            cx.executor().advance_clock(DAY);
            cx.run_until_parked();
        }
        let said = spoken(cx, window);
        assert!(
            said.contains("This build does not update itself."),
            "{said}"
        );
        for text in [text::CHECK, text::TRACK, text::INSTALL, "GitHub", "Problem"] {
            assert!(!said.contains(text), "{text}: {said}");
        }
        assert!(!said.contains("update-said"), "{said}");
    }

    #[gpui_kit::test]
    async fn a_build_from_source_offers_no_updates(cx: &mut TestAppContext) {
        let window = open(cx, Err(Problem::NotAnApp)).await;
        settle(cx);
        let said = spoken(cx, window);
        assert!(said.contains("does not update itself"), "{said}");
        assert!(!said.contains(text::CHECK), "{said}");
    }
}
