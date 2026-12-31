//! Take over the data of a node that was set up by hand, and give it back.
//!
//! Data is renamed, never copied. Two copies of a node could both start, and
//! the records of volumes know each disk by its file number.
use crate::{
    Error, Host, Installer, Kind, Manifest, Platform, Result, host::ROOT, layout::CONTAINERS,
    parent,
};
use serde::{Deserialize, Serialize};

/// The settings a taken-over executor keeps, below [`CONTAINERS`].
pub const KEPT_SETTINGS: &str = "adopted.json";

/// Where a setup made by hand keeps its data. All paths are absolute.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Takeover {
    pub state: String,
    /// Each path of the executor, and its place in the directory for
    /// containers.
    pub containers: Vec<(String, String)>,
    /// Settings that the executor's records depend on.
    pub settings: Option<String>,
}

/// A journaled takeover.
#[derive(Clone, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Adoption {
    moves: Vec<Move>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    settings: Option<String>,
    /// Removal has started to give everything back.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    returning: bool,
}

#[derive(Clone, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
struct Move {
    from: String,
    to: String,
    owner: (u32, u32),
    mode: u32,
}

impl Adoption {
    pub(crate) fn is(&self, state: &str, takeover: &Takeover) -> bool {
        self.settings == takeover.settings
            && self
                .moves
                .iter()
                .map(|step| (step.from.clone(), step.to.clone()))
                .eq(places(state, takeover))
    }
}

fn places<'a>(state: &str, takeover: &'a Takeover) -> impl Iterator<Item = (String, String)> + 'a {
    let containers = takeover
        .containers
        .iter()
        .map(|(from, place)| (from.clone(), format!("{CONTAINERS}/{place}")));
    std::iter::once((takeover.state.clone(), state.to_owned())).chain(containers)
}

impl<H: Host> Installer<'_, H> {
    pub(crate) fn plan_takeover(&self, takeover: &Takeover, containers: bool) -> Result<Adoption> {
        if self.layout.platform != Platform::Linux {
            return Err(Error::Invalid("taking over a setup requires Linux"));
        }
        if takeover.containers.is_empty() == containers {
            return Err(Error::Invalid(
                "take over an executor together with --runtime containers",
            ));
        }
        let mut moves = Vec::new();
        for (from, to) in places(self.layout.state, takeover) {
            let entry = self
                .host
                .entry(&from)?
                .filter(|entry| matches!(entry.kind, Kind::Directory | Kind::File))
                .ok_or_else(|| Error::Foreign(from.clone()))?;
            if self.host.entry(&to)?.is_some() {
                return Err(Error::Foreign(to));
            }
            moves.push(Move {
                from,
                to,
                owner: (entry.uid, entry.gid),
                mode: entry.mode,
            });
        }
        if moves.iter().any(|one| {
            moves
                .iter()
                .any(|other| one.from != other.from && within(&one.from, &other.from))
        }) {
            return Err(Error::Invalid(
                "the directories to take over must not contain each other",
            ));
        }
        Ok(Adoption {
            moves,
            settings: takeover.settings.clone(),
            returning: false,
        })
    }

    /// Each path gets its new owner before it moves, so that what is in the
    /// new place is always complete.
    pub(crate) fn take_over(&self, manifest: &Manifest) -> Result<()> {
        let Some(adoption) = &manifest.adoption else {
            return Ok(());
        };
        for step in &adoption.moves {
            if self.host.entry(&step.to)?.is_some() {
                continue;
            }
            let owner = if step.to == self.layout.state {
                manifest.account.owner()
            } else {
                self.ensure_dir(CONTAINERS, 0o700, ROOT)?;
                self.ensure_dir(parent(&step.to), 0o700, ROOT)?;
                ROOT
            };
            self.host.own_tree(&step.from, owner)?;
            if self
                .host
                .entry(&step.from)?
                .is_some_and(|entry| entry.kind == Kind::Directory)
            {
                self.host.set_directory(&step.from, 0o700, owner)?;
            }
            self.host.rename(&step.from, &step.to)?;
        }
        if let Some(settings) = &adoption.settings {
            let path = format!("{CONTAINERS}/{KEPT_SETTINGS}");
            self.put(&path, settings.as_bytes(), 0o600)?;
        }
        Ok(())
    }

    /// What an interrupted takeover still has to move: from, and to.
    pub fn unfinished_takeover(&self) -> Result<Vec<(String, String)>> {
        let Some(adoption) = self.load()?.and_then(|manifest| manifest.adoption) else {
            return Ok(Vec::new());
        };
        let mut left = Vec::new();
        for step in adoption.moves {
            if !adoption.returning && self.host.entry(&step.to)?.is_none() {
                left.push((step.from, step.to));
            }
        }
        Ok(left)
    }

    pub(crate) fn returning(manifest: &Manifest) -> bool {
        manifest
            .adoption
            .as_ref()
            .is_some_and(|data| data.returning)
    }

    /// Stop what makes containers and volumes, and only then look for any that
    /// the earlier setup could not continue. If there are some, the node goes
    /// on as it was. The keeper makes none, and would end those that run.
    pub(crate) fn hold_for_return(&self, manifest: &Manifest) -> Result<()> {
        if manifest.deployment.runtime.is_none() {
            return Ok(());
        }
        let held = self
            .stop_workers(&manifest.deployment)
            .and_then(|()| self.returnable(manifest));
        if let (Err(_), true, Some(release)) = (&held, manifest.active, &manifest.release) {
            // The first problem is the one to report.
            let _ = self.start_companions(&manifest.deployment, release);
        }
        held
    }

    fn returnable(&self, manifest: &Manifest) -> Result<()> {
        let binary = self.layout.binary;
        // Without the program, nothing on this node ever made a container.
        if self.host.entry(binary)?.is_some()
            && !self
                .host
                .run(binary, &["host-runtime", "vacant"])?
                .success()
        {
            return Err(Error::Invalid(
                "this node still has containers; run `uninstall --give-back` again to see them",
            ));
        }
        let volumes = format!("{CONTAINERS}/data/volumes");
        let moved = manifest
            .adoption
            .iter()
            .flat_map(|adoption| &adoption.moves)
            .any(|step| step.to == volumes);
        let snapshots = format!("{volumes}/.snapshots");
        let has = |directory: &str, kind: &str| -> Result<bool> {
            Ok(self.host.entry(directory)?.is_some()
                && self
                    .host
                    .children(directory)?
                    .iter()
                    .any(|name| name.starts_with(kind)))
        };
        if !moved && (has(&volumes, "volume-")? || has(&snapshots, "snapshot-")?) {
            return Err(Error::Invalid(
                "the earlier setup had no volumes, so it has no place for the ones in \
                 /var/lib/canaveral-containers/data/volumes; delete those volumes and their \
                 snapshots first",
            ));
        }
        Ok(())
    }

    /// Record that this removal gives the data back. Refuses while nothing
    /// has changed yet if a path is taken again.
    pub(crate) fn plan_return(&self, manifest: &mut Manifest) -> Result<()> {
        let adoption = manifest
            .adoption
            .as_mut()
            .ok_or(Error::Invalid("this installation took over no other setup"))?;
        for step in &adoption.moves {
            if self.host.entry(&step.to)?.is_some() && self.host.entry(&step.from)?.is_some() {
                return Err(Error::Foreign(step.from.clone()));
            }
        }
        adoption.returning = true;
        Ok(())
    }

    pub(crate) fn give_back(&self, manifest: &Manifest) -> Result<()> {
        let Some(adoption) = manifest.adoption.as_ref().filter(|data| data.returning) else {
            return Ok(());
        };
        for step in &adoption.moves {
            if self.host.entry(&step.to)?.is_some() {
                self.host.rename(&step.to, &step.from)?;
            }
            // Also after a takeover that stopped before the move.
            if let Some(entry) = self.host.entry(&step.from)? {
                self.host.own_tree(&step.from, step.owner)?;
                if entry.kind == Kind::Directory {
                    self.host.set_directory(&step.from, step.mode, step.owner)?;
                }
            }
        }
        Ok(())
    }
}

fn within(path: &str, directory: &str) -> bool {
    path.strip_prefix(directory)
        .is_some_and(|rest| rest.starts_with('/'))
}
