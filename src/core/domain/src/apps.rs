//! The apps a project shows to its members: a tile an admin chose for a
//! service, and the little a member learns about it.

use canaveral_domain_foundation::{Timestamp, Version, label};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use uuid::Uuid;

/// The most apps one project shows.
pub const MAX_SHOWN_APPS: usize = 50;
/// How long a report about an app stands before another one replaces it.
pub const APP_REPORT_SECONDS: u64 = 60 * 60;
/// How long a new app or a new version may take before it counts as broken.
pub const APP_START_SECONDS: u64 = 10 * 60;
const MAX_APP_NAME: usize = 64;
const MAX_APP_DESCRIPTION: usize = 160;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppIcon {
    App,
    Book,
    Calendar,
    Camera,
    Chart,
    Chat,
    Checklist,
    Code,
    Document,
    Folder,
    Game,
    Home,
    Mail,
    Music,
    Shop,
    Video,
}

/// What an app opens.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum AppTarget {
    /// A port of the service, by name.
    Port { port: String },
    /// A public route of the project to the service.
    Address { route_id: Uuid },
}

/// What an admin chooses when they show a service.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AppTile {
    pub name: String,
    pub icon: AppIcon,
    pub description: String,
    pub opens: AppTarget,
}

impl AppTile {
    pub fn valid(&self) -> bool {
        let line = |text: &str, limit| {
            !text.trim().is_empty()
                && text.chars().count() <= limit
                && !text.chars().any(char::is_control)
        };
        line(&self.name, MAX_APP_NAME)
            && line(&self.description, MAX_APP_DESCRIPTION)
            && match &self.opens {
                AppTarget::Port { port } => label(port),
                AppTarget::Address { route_id } => !route_id.is_nil(),
            }
    }
}

/// Who told the admins that an app does not work, and when.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppReport {
    pub account_id: Uuid,
    pub at: Timestamp,
}

impl AppReport {
    /// Whether the report still stands, so that another one changes nothing.
    pub fn stands(&self, now: Timestamp) -> bool {
        now < self.at.saturating_add(APP_REPORT_SECONDS)
    }
}

/// The turns in a service's life that its current state does not keep.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppHistory {
    /// When the service was shown or last given a new version.
    pub changed_at: Timestamp,
    /// The last version of the service that worked, 0 when none did.
    pub worked: Version,
    /// Since when that version no longer works.
    pub stopped_at: Option<Timestamp>,
}

/// The stored record of one shown app, under the ID of its service.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShownApp {
    pub tile: AppTile,
    /// The accounts that chose the app as a favourite.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub favourites: BTreeSet<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<AppReport>,
    pub history: AppHistory,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppState {
    Works,
    Starting,
    Updating,
    Broken,
}

/// What the committed state says about the service behind an app.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct AppHealth {
    pub generation: Version,
    /// A replica of the current version is ready and its host still vouches
    /// for it.
    pub working: bool,
    /// The current version has already exited.
    pub failing: bool,
    /// An admin stopped the service.
    pub stopped: bool,
    /// When a host last vouched for a replica.
    pub heard_at: Option<Timestamp>,
}

/// One committed change of the service behind an app.
#[derive(Clone, Copy, Debug)]
pub(crate) struct AppTurn {
    pub generation: Version,
    /// The service got a new version.
    pub changed: bool,
    /// An admin started the service again after they had stopped it.
    pub started: bool,
    /// An admin has stopped the service.
    pub stopped: bool,
    /// A replica of the version is ready.
    pub ready: bool,
    /// When a host last vouched for a replica before this change.
    pub heard_at: Option<Timestamp>,
}

impl AppHistory {
    pub(crate) fn begin(health: &AppHealth, now: Timestamp) -> Self {
        Self {
            changed_at: now,
            worked: if health.working { health.generation } else { 0 },
            stopped_at: None,
        }
    }

    /// The plain state of a service and, when it is broken, since when.
    pub(crate) fn state(
        &self,
        health: &AppHealth,
        now: Timestamp,
    ) -> (AppState, Option<Timestamp>) {
        if health.stopped {
            // Nobody should wait for it.
            let since = self.stopped_at.unwrap_or(self.changed_at);
            return (AppState::Broken, Some(since));
        }
        if health.working {
            return (AppState::Works, None);
        }
        if self.worked == health.generation {
            // Nothing is written when a host falls silent, so the last time
            // it was heard says when the app stopped.
            let since = self.stopped_at.or(health.heard_at);
            return (AppState::Broken, Some(since.unwrap_or(self.changed_at)));
        }
        if health.failing || now >= self.changed_at.saturating_add(APP_START_SECONDS) {
            // A new version that did not help leaves it down since before.
            let since = self.stopped_at.unwrap_or(self.changed_at);
            (AppState::Broken, Some(since))
        } else if self.worked == 0 {
            (AppState::Starting, None)
        } else {
            (AppState::Updating, None)
        }
    }

    /// The state of a working service whose address does not answer. Nothing
    /// records since when.
    pub(crate) fn unreachable(&self, now: Timestamp) -> AppState {
        if now < self.changed_at.saturating_add(APP_START_SECONDS) {
            AppState::Starting
        } else {
            AppState::Broken
        }
    }

    /// Follows one committed change of the service.
    pub(crate) fn follow(&mut self, turn: AppTurn, now: Timestamp) {
        if turn.changed || turn.started {
            self.changed_at = now;
        }
        if turn.started {
            // It comes up from nothing, also when its version worked before.
            self.worked = 0;
            self.stopped_at = None;
        }
        if turn.stopped {
            // Its replicas may still be ready while they wind down.
            self.stopped_at = self.stopped_at.or(Some(now));
        } else if turn.ready {
            self.worked = turn.generation;
            self.stopped_at = None;
        } else if self.worked == turn.generation && self.stopped_at.is_none() {
            self.stopped_at = Some(turn.heard_at.unwrap_or(now).min(now));
        }
    }
}

/// One app as a caller sees it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppView {
    pub id: Uuid,
    pub name: String,
    pub icon: AppIcon,
    pub description: String,
    pub state: AppState,
    pub since: Option<Timestamp>,
    pub url: Option<String>,
    /// The service port the tile opens, while it accepts client connections.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<String>,
    pub favourite: bool,
    pub reported_at: Option<Timestamp>,
    /// Only for an admin.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opens: Option<AppTarget>,
    /// Only for an admin.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reported_by: Option<String>,
}

/// Everything a project's members are shown.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShownApps {
    pub items: Vec<AppView>,
    /// Whether the caller chooses what is shown.
    pub manages: bool,
    /// The names of the project's admins.
    pub admins: Vec<String>,
    /// The installation clock `since` and `reported_at` are measured with.
    pub clock: Timestamp,
}
