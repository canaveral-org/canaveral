//! The Console's own version, and how it updates itself.
//!
//! The Console asks GitHub once a day whether its track has a newer build. It
//! believes the answer only when [`manifest`] finds it signed with a key that
//! this build was made with, and [`install`] replaces the app only after the
//! person agreed. Nothing outside can start any of this.

pub mod install;
pub mod manifest;
#[path = "screens/panel.rs"]
pub mod panel;
pub mod source;

use std::{
    fmt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use gpui_kit::{App, AppContext as _, Context, Entity, Global, Subscription, Task};

use crate::bridge;
use install::{Installed, Quitting};
use manifest::{Keys, Offer};
use source::Source;

const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// How long a new build may take to open its window.
const PATIENCE: Duration = Duration::from_secs(60);

/// Which build of the Console this is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Build<'a> {
    pub version: &'a str,
    /// Counts up with every commit of `main`. `None` in a build that
    /// `tools/release/console-app.mjs` did not make.
    pub number: Option<u64>,
    pub commit: Option<&'a str>,
}

impl Build<'static> {
    /// The build that is running.
    pub fn current() -> Self {
        Self {
            version: env!("CARGO_PKG_VERSION"),
            number: option_env!("CANAVERAL_CONSOLE_BUILD").and_then(|number| number.parse().ok()),
            commit: option_env!("CANAVERAL_CONSOLE_COMMIT"),
        }
    }
}

/// `0.1.0 (build 1234, commit …)`, which `tools/release/console-app.mjs` reads.
impl fmt::Display for Build<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(self.version)?;
        match (self.number, self.commit) {
            (Some(number), Some(commit)) => write!(out, " (build {number}, commit {commit})"),
            _ => out.write_str(" (built from source)"),
        }
    }
}

/// Which builds a person gets. A build moves from dev to nightly to stable
/// without being made again, so the track is the person's and not the build's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Track {
    Dev,
    Nightly,
    #[default]
    Stable,
}

impl Track {
    pub const ALL: [Self; 3] = [Self::Stable, Self::Nightly, Self::Dev];

    pub fn name(self) -> &'static str {
        match self {
            Self::Dev => "dev",
            Self::Nightly => "nightly",
            Self::Stable => "stable",
        }
    }

    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|track| track.name() == name)
    }
}

/// Why a build that was found is not installed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Not signed with a key of the person's track.
    NotSigned,
    /// For another program, track or kind of Mac.
    NotForThisApp,
    NotNewer,
    /// Not the build that was signed.
    Changed,
    /// Signed for macOS by someone else than the running app.
    OtherSigner,
}

/// Why there is no update. The version that runs stays in every case.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// This is not an app bundle, or it was built without update keys.
    NotAnApp,
    /// macOS runs a copy, because the app was not moved out of its download.
    NotMoved,
    /// This person may not change the app or its folder.
    NotWritable,
    Unreachable,
    NeedsSystem(String),
    Refused(Refusal),
    DoesNotStart,
    /// The app on disk is no longer the one that runs.
    Replaced,
    /// The version that worked could not be put back. It is at this path.
    NotRestored(PathBuf),
}

impl From<Refusal> for Problem {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(refusal)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// This build does not update itself.
    Off(Problem),
    Idle,
    Checking,
    UpToDate,
    /// Waits for the person to agree.
    Offered(Offer),
    Installing(Offer),
    Failed(Problem),
}

/// What an updater works with.
#[derive(Clone)]
pub struct Setup {
    pub installed: Installed,
    pub number: u64,
    pub keys: Keys,
    pub source: Arc<dyn Source>,
    pub quitting: Quitting,
}

impl Setup {
    /// The running app, its keys and GitHub.
    fn built_in() -> Result<Self, Problem> {
        let executable = std::env::current_exe().map_err(|_| Problem::NotAnApp)?;
        Self::of(Keys::built_in(), Build::current().number, &executable)
    }

    /// Without keys no update could be believed, so none is looked for.
    fn of(keys: Option<Keys>, number: Option<u64>, executable: &Path) -> Result<Self, Problem> {
        let keys = keys.ok_or(Problem::NotAnApp)?;
        let number = number.ok_or(Problem::NotAnApp)?;
        let quitting = Quitting::default();
        Ok(Self {
            installed: Installed::of(executable)?,
            number,
            keys,
            source: Arc::new(source::GitHub(quitting.clone())),
            quitting,
        })
    }

    fn check(&self, track: Track) -> Result<Option<Offer>, Problem> {
        let _downloading = self.quitting.hold();
        let Some(found) = source::look(&*self.source, track, self.number)? else {
            return Ok(None);
        };
        let offer = Offer::verify(
            &found.manifest,
            &found.signature,
            &self.keys,
            track,
            self.number,
        )?;
        Ok(Some(offer))
    }
}

/// Looks for updates and installs the one that the person agrees to.
pub struct Updater {
    setup: Option<Setup>,
    track: Track,
    state: State,
    /// The check or the installation that is under way.
    working: Option<Task<()>>,
    _daily: Option<Task<()>>,
    _quit: Subscription,
}

struct Shared(Entity<Updater>);

impl Global for Shared {}

/// Starts the updater of this app. A build from source has none that works.
pub(crate) fn init(cx: &mut App) {
    start(Setup::built_in(), cx);
}

/// Starts an updater with this setup, which looks for an update at once.
pub fn start(setup: Result<Setup, Problem>, cx: &mut App) {
    let updater = cx.new(|cx| Updater::new(setup, cx));
    cx.set_global(Shared(updater));
}

impl Updater {
    pub fn global(cx: &App) -> Entity<Self> {
        cx.global::<Shared>().0.clone()
    }

    fn new(setup: Result<Setup, Problem>, cx: &mut Context<Self>) -> Self {
        let (setup, state) = match setup {
            Ok(setup) => (Some(setup), State::Idle),
            Err(problem) => (None, State::Off(problem)),
        };
        let track = setup.as_ref().map(|setup| setup.installed.track());
        let daily = setup.is_some().then(|| {
            cx.spawn(async move |this, cx| {
                loop {
                    if this.update(cx, |this, cx| this.check(cx)).is_err() {
                        return;
                    }
                    cx.background_executor().timer(DAY).await;
                }
            })
        });
        Self {
            setup,
            track: track.unwrap_or_default(),
            state,
            working: None,
            _daily: daily,
            // However the Console is quit, this runs before the process ends.
            _quit: cx.on_app_quit(|this, _| {
                if let Some(setup) = &this.setup {
                    setup.quitting.stop();
                }
                std::future::ready(())
            }),
        }
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    pub fn track(&self) -> Track {
        self.track
    }

    /// Keeps the person's choice and looks for a build of that track.
    pub fn choose_track(&mut self, track: Track, cx: &mut Context<Self>) {
        let Some(setup) = &self.setup else { return };
        if track == self.track || matches!(self.state, State::Installing(_)) {
            return;
        }
        match setup.installed.set_track(track) {
            Ok(()) => {
                self.track = track;
                self.state = State::Idle;
                self.check(cx);
            }
            Err(problem) => self.state = State::Failed(problem),
        }
        cx.notify();
    }

    /// Asks whether there is a newer build. Changes nothing on this Mac.
    pub fn check(&mut self, cx: &mut Context<Self>) {
        let Some(setup) = self.setup.clone() else {
            return;
        };
        if matches!(self.state, State::Checking | State::Installing(_)) {
            return;
        }
        self.state = State::Checking;
        cx.notify();
        let track = self.track;
        let found = bridge::run_blocking(cx, move || setup.check(track));
        self.working = Some(cx.spawn(async move |this, cx| {
            let found = found.await;
            let _ = this.update(cx, |this, cx| {
                this.state = match found {
                    Ok(Some(offer)) => State::Offered(offer),
                    Ok(None) => State::UpToDate,
                    Err(problem) => State::Failed(problem),
                };
                cx.notify();
            });
        }));
    }

    /// Installs the offered build and restarts. Only the person's own click
    /// calls this.
    pub fn install(&mut self, cx: &mut Context<Self>) {
        let (Some(setup), State::Offered(offer)) = (self.setup.clone(), self.state.clone()) else {
            return;
        };
        self.state = State::Installing(offer.clone());
        cx.notify();
        let installed = bridge::run_blocking(cx, move || {
            setup
                .installed
                .prepare(&offer, &*setup.source, &setup.quitting)?
                .install(setup.number, PATIENCE, &setup.quitting)
        });
        self.working = Some(cx.spawn(async move |this, cx| {
            let installed = installed.await;
            let _ = this.update(cx, |this, cx| match installed {
                // The new build has its window open.
                Ok(()) => cx.quit(),
                Err(problem) => {
                    this.state = State::Failed(problem);
                    cx.notify();
                }
            });
        }));
    }
}

#[cfg(test)]
mod tests;
