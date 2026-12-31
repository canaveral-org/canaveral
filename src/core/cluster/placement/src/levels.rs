//! Priority levels: which work gets room first, and what work on a level
//! may be asked to do to make room for higher work.

use crate::{
    ErrorCode, Object, PlacementNode, PlacementRequest, Timestamp, Version, WorkKind, make_room,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// A level keeps its ID when it is renamed or moved. An ID is never used
/// again after its level is removed.
pub type LevelId = u16;

/// Not a level: the choice of work that takes the default of its kind.
pub const DEFAULT_LEVEL: LevelId = 0;
pub const CRITICAL: LevelId = 1;
pub const HIGH: LevelId = 2;
pub const NORMAL: LevelId = 3;
pub const LOW: LevelId = 4;

pub const MAX_LEVELS: usize = 16;
const MAX_LEVEL_NAME: usize = 64;
/// Enough to replace every level many times over.
const MAX_LEVEL_ID: LevelId = 10_000;

/// The most waiting copies of apps and virtual machines that are followed.
pub const MAX_WAITING_SLOTS: usize = 1_024;

/// How long work waits before a machine is kept free for it. Without that,
/// smaller work on the same level could take every bit of room that frees.
pub const KEEP_ROOM_AFTER_SECONDS: u64 = 600;

/// The most that work on a level gives up for higher work. Each includes the
/// ones before it.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GivesWay {
    Nothing,
    /// A model leaves memory and is loaded again later.
    Unload,
    /// An environment keeps its files and boots again later.
    Pause,
    /// Work is stopped and starts again later.
    Stop,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Level {
    pub id: LevelId,
    pub name: String,
    pub gives_way: GivesWay,
}

/// Kinds of work with a default level of their own. A database runs as its
/// server, or as the service it is bound to if it has none. Models do not run
/// on the cluster yet.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LevelKind {
    Database,
    App,
    Vm,
    Model,
    Sandbox,
    Desktop,
    Browser,
    Simulator,
}

impl LevelKind {
    pub const ALL: [Self; 8] = [
        Self::Database,
        Self::App,
        Self::Vm,
        Self::Model,
        Self::Sandbox,
        Self::Desktop,
        Self::Browser,
        Self::Simulator,
    ];

    /// The least policy that lets this kind give way. A sandbox gives up its
    /// running capacity by pausing with its files kept, even on a level that
    /// only allows unloading. A simulator requires permission to stop.
    fn needs(self) -> GivesWay {
        match self {
            Self::Model | Self::Sandbox => GivesWay::Unload,
            Self::Desktop | Self::Browser => GivesWay::Pause,
            Self::Database | Self::App | Self::Vm | Self::Simulator => GivesWay::Stop,
        }
    }
}

impl From<WorkKind> for LevelKind {
    fn from(kind: WorkKind) -> Self {
        match kind {
            WorkKind::App => Self::App,
            WorkKind::Vm => Self::Vm,
            WorkKind::Sandbox => Self::Sandbox,
            WorkKind::Desktop => Self::Desktop,
            WorkKind::Browser => Self::Browser,
            WorkKind::Simulator => Self::Simulator,
        }
    }
}

/// A removed level and the one that took its work over. A list, not a map:
/// a number as a map key does not survive the log's untagged encoding.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Replaced {
    pub id: LevelId,
    pub by: LevelId,
}

/// The cluster's levels, highest first.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PriorityLevels {
    pub levels: Vec<Level>,
    /// The level of each kind of work that did not choose one.
    pub defaults: BTreeMap<LevelKind, LevelId>,
    /// The highest level a project may choose, unless it has its own.
    pub project_maximum: LevelId,
    /// The level that took over from each removed one, by ID.
    pub replaced: Vec<Replaced>,
    pub version: Version,
}

impl Default for PriorityLevels {
    fn default() -> Self {
        let level = |id, name: &str, gives_way| Level {
            id,
            name: name.into(),
            gives_way,
        };
        Self {
            levels: vec![
                level(CRITICAL, "Critical", GivesWay::Nothing),
                level(HIGH, "High", GivesWay::Nothing),
                level(NORMAL, "Normal", GivesWay::Pause),
                level(LOW, "Low", GivesWay::Unload),
            ],
            defaults: LevelKind::ALL
                .into_iter()
                .map(|kind| {
                    let level = match kind {
                        LevelKind::Database => CRITICAL,
                        LevelKind::App | LevelKind::Vm => HIGH,
                        LevelKind::Model => LOW,
                        LevelKind::Sandbox
                        | LevelKind::Desktop
                        | LevelKind::Browser
                        | LevelKind::Simulator => NORMAL,
                    };
                    (kind, level)
                })
                .collect(),
            project_maximum: HIGH,
            replaced: Vec::new(),
            version: 1,
        }
    }
}

/// A level in a replacement of the whole list. A new one has no ID yet.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LevelEdit {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<LevelId>,
    pub name: String,
    pub gives_way: GivesWay,
}

/// The whole list as an operator wants it: renamed, reordered, extended or
/// shortened. Each removed level names the one that takes its work over.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PriorityLevelsEdit {
    pub levels: Vec<LevelEdit>,
    pub defaults: BTreeMap<LevelKind, LevelId>,
    pub project_maximum: LevelId,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replace: Vec<Replaced>,
}

/// What a piece of work asked for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LevelChoice {
    /// Nothing: the default of its kind.
    Default(LevelKind),
    Level(LevelId),
    /// A number from 0 to 7, from before there were levels.
    Number(u8),
}

/// The level one app, virtual machine or database was given.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkLevel {
    pub kind: LevelKind,
    pub id: Uuid,
    pub level: LevelId,
}

/// What one project may choose, and what it chose.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectPriority {
    /// The highest level the project may choose. `None` follows the cluster.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maximum: Option<LevelId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub work: Vec<WorkLevel>,
}

impl ProjectPriority {
    pub fn level(&self, kind: LevelKind, id: Uuid) -> Option<LevelId> {
        self.work
            .iter()
            .find(|work| (work.kind, work.id) == (kind, id))
            .map(|work| work.level)
    }
}

/// One copy of an app or virtual machine that has no machine, and since when.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WaitingSlot {
    pub object: Object,
    pub replica: u16,
    pub since: Timestamp,
}

/// A level a project may choose, as its members see it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LevelOption {
    #[serde(flatten)]
    pub level: Level,
    /// Whether the project may choose it.
    pub allowed: bool,
}

/// The levels as one project sees them, highest first.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectPriorityView {
    pub levels: Vec<LevelOption>,
    pub defaults: BTreeMap<LevelKind, LevelId>,
    /// The highest level the project may choose.
    pub maximum: LevelId,
    pub work: Vec<WorkLevel>,
}

impl PriorityLevels {
    /// Whether this kind at `victim` may give way to a strictly higher level.
    pub fn may_displace(&self, kind: LevelKind, victim: usize, challenger: usize) -> bool {
        victim > challenger
            && self
                .levels
                .get(victim)
                .is_some_and(|level| kind.needs() <= level.gives_way)
    }

    pub fn has(&self, id: LevelId) -> bool {
        self.levels.iter().any(|level| level.id == id)
    }

    /// What a project's members see. Levels that were removed since show as
    /// the ones that took over.
    pub fn for_project(&self, project: &ProjectPriority) -> ProjectPriorityView {
        let maximum = self.maximum(project.maximum);
        ProjectPriorityView {
            levels: self
                .levels
                .iter()
                .enumerate()
                .map(|(place, level)| LevelOption {
                    level: level.clone(),
                    allowed: place >= maximum,
                })
                .collect(),
            defaults: self.defaults.clone(),
            maximum: self.levels[maximum].id,
            work: project
                .work
                .iter()
                .map(|work| WorkLevel {
                    level: self.levels
                        [self.resolve(LevelChoice::Level(work.level), project.maximum)]
                    .id,
                    ..*work
                })
                .collect(),
        }
    }

    /// The place of a level, 0 for the highest. A removed level has the
    /// place of the one that took over.
    pub fn rank(&self, id: LevelId) -> Option<usize> {
        let id = self
            .replaced
            .iter()
            .find(|replaced| replaced.id == id)
            .map_or(id, |replaced| replaced.by);
        self.levels.iter().position(|level| level.id == id)
    }

    /// The place of the work's level. A choice above `maximum`, the
    /// project's, counts as the maximum. A default always counts in full.
    pub fn resolve(&self, choice: LevelChoice, maximum: Option<LevelId>) -> usize {
        let last = self.levels.len().saturating_sub(1);
        let chosen = match choice {
            LevelChoice::Default(kind) => {
                return self
                    .defaults
                    .get(&kind)
                    .and_then(|id| self.rank(*id))
                    .unwrap_or(last);
            }
            LevelChoice::Level(id) => id,
            LevelChoice::Number(0..=1) => LOW,
            LevelChoice::Number(2..=5) => NORMAL,
            LevelChoice::Number(_) => HIGH,
        };
        let chosen = self.rank(chosen).unwrap_or(last);
        chosen.max(self.maximum(maximum))
    }

    /// The place of the highest level a project may choose.
    pub fn maximum(&self, project: Option<LevelId>) -> usize {
        self.rank(project.unwrap_or(self.project_maximum))
            .unwrap_or_default()
    }

    /// Whether a project with this maximum may choose the level.
    pub fn may_choose(&self, id: LevelId, maximum: Option<LevelId>) -> Result<(), ErrorCode> {
        let known = self.levels.iter().position(|level| level.id == id);
        let place = known.ok_or(ErrorCode::InvalidRequest)?;
        if place < self.maximum(maximum) {
            return Err(ErrorCode::PriorityLevelNotAllowed);
        }
        Ok(())
    }

    pub fn edited(&self, edit: &PriorityLevelsEdit) -> Result<Self, ErrorCode> {
        let invalid = Err(ErrorCode::InvalidRequest);
        if edit.levels.is_empty() || edit.levels.len() > MAX_LEVELS {
            return invalid;
        }
        let old: BTreeSet<_> = self.levels.iter().map(|level| level.id).collect();
        let gone = self.replaced.iter().map(|replaced| replaced.id);
        let mut next = old.iter().copied().chain(gone).max().unwrap_or_default();
        let mut names = BTreeSet::new();
        let mut kept = BTreeSet::new();
        let mut levels = Vec::with_capacity(edit.levels.len());
        for level in &edit.levels {
            let name = level.name.trim();
            let id = match level.id {
                Some(id) if old.contains(&id) => id,
                Some(_) => return invalid,
                None => {
                    next += 1;
                    if next > MAX_LEVEL_ID {
                        return invalid;
                    }
                    next
                }
            };
            if name.is_empty()
                || name.len() > MAX_LEVEL_NAME
                || name.chars().any(char::is_control)
                || !names.insert(name.to_lowercase())
                || !kept.insert(id)
            {
                return invalid;
            }
            levels.push(Level {
                id,
                name: name.into(),
                gives_way: level.gives_way,
            });
        }
        let replace: BTreeMap<_, _> = edit
            .replace
            .iter()
            .map(|replaced| (replaced.id, replaced.by))
            .collect();
        if replace.len() != edit.replace.len()
            || !old.difference(&kept).eq(replace.keys())
            || !replace.values().all(|id| kept.contains(id))
            || !kept.contains(&edit.project_maximum)
            || !LevelKind::ALL.iter().eq(edit.defaults.keys())
            || !edit.defaults.values().all(|id| kept.contains(id))
        {
            return invalid;
        }
        let mut replaced = self.replaced.clone();
        for replaced in &mut replaced {
            replaced.by = replace.get(&replaced.by).copied().unwrap_or(replaced.by);
        }
        replaced.extend(replace.into_iter().map(|(id, by)| Replaced { id, by }));
        replaced.sort_unstable_by_key(|replaced| replaced.id);
        Ok(Self {
            levels,
            defaults: edit.defaults.clone(),
            project_maximum: edit.project_maximum,
            replaced,
            version: self.version,
        })
    }
}

/// Running work that could give its room to other work.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Occupant {
    pub workload: Uuid,
    pub kind: LevelKind,
    /// The place of its level, 0 for the highest.
    pub rank: usize,
}

/// The work that has to give way on `node` for `request`, work on the level
/// at `rank`. Only lower work whose own level allows it is taken, from the
/// lowest level up, and never more than is needed. `None` when even all of
/// it would not make enough room: then nothing is interrupted.
pub fn give_way(
    levels: &PriorityLevels,
    request: &PlacementRequest,
    rank: usize,
    node: PlacementNode<'_>,
    occupants: &[Occupant],
) -> Option<Vec<Uuid>> {
    let mut lower: Vec<_> = occupants
        .iter()
        .filter(|occupant| levels.may_displace(occupant.kind, occupant.rank, rank))
        .collect();
    lower.sort_by_key(|occupant| (std::cmp::Reverse(occupant.rank), occupant.workload));
    let leaving: Vec<_> = lower.iter().map(|occupant| occupant.workload).collect();
    make_room(request, node, &leaving)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::work::tests::{filled, machine, request};

    const APPS: LevelChoice = LevelChoice::Default(LevelKind::App);

    fn edit(levels: &PriorityLevels) -> PriorityLevelsEdit {
        PriorityLevelsEdit {
            levels: levels
                .levels
                .iter()
                .map(|level| LevelEdit {
                    id: Some(level.id),
                    name: level.name.clone(),
                    gives_way: level.gives_way,
                })
                .collect(),
            defaults: levels.defaults.clone(),
            project_maximum: levels.project_maximum,
            replace: Vec::new(),
        }
    }

    #[test]
    fn every_kind_starts_on_its_default_level() {
        let levels = PriorityLevels::default();
        let names = LevelKind::ALL.map(|kind| {
            let rank = levels.resolve(LevelChoice::Default(kind), None);
            levels.levels[rank].name.as_str()
        });
        assert_eq!(
            names,
            [
                "Critical", "High", "High", "Low", "Normal", "Normal", "Normal", "Normal"
            ]
        );
        // Shipped levels pass the checks an operator's edit has to pass.
        assert_eq!(levels.edited(&edit(&levels)), Ok(levels.clone()));
    }

    #[test]
    fn a_choice_counts_up_to_the_maximum_and_a_default_in_full() {
        let levels = PriorityLevels::default();
        let rank = |choice, maximum| levels.resolve(choice, maximum);
        assert_eq!(levels.may_choose(HIGH, None), Ok(()));
        assert_eq!(levels.may_choose(LOW, None), Ok(()));
        assert_eq!(
            levels.may_choose(CRITICAL, None),
            Err(ErrorCode::PriorityLevelNotAllowed)
        );
        assert_eq!(levels.may_choose(CRITICAL, Some(CRITICAL)), Ok(()));
        assert_eq!(levels.may_choose(9, None), Err(ErrorCode::InvalidRequest));
        // A maximum lowered later also holds for earlier choices.
        assert_eq!(rank(LevelChoice::Level(HIGH), Some(NORMAL)), 2);
        assert_eq!(rank(LevelChoice::Level(LOW), Some(NORMAL)), 3);
        assert_eq!(rank(LevelChoice::Number(7), Some(NORMAL)), 2);
        assert_eq!(rank(APPS, Some(LOW)), 1);
        assert_eq!(rank(LevelChoice::Default(LevelKind::Database), None), 0);
    }

    #[test]
    fn the_old_numbers_keep_their_order_as_levels() {
        let levels = PriorityLevels::default();
        let ranks: Vec<_> = (0..=7)
            .map(|number| levels.resolve(LevelChoice::Number(number), None))
            .collect();
        assert_eq!(ranks, [3, 3, 2, 2, 2, 2, 1, 1]);
    }

    #[test]
    fn levels_can_be_renamed_moved_added_and_removed() {
        let shipped = PriorityLevels::default();
        let mut wanted = edit(&shipped);
        // Remove Normal, put a new level on top and rename Low.
        wanted.levels.remove(2);
        wanted.levels[2].name = " Leftovers ".into();
        wanted.levels.insert(
            0,
            LevelEdit {
                id: None,
                name: "Emergency".into(),
                gives_way: GivesWay::Nothing,
            },
        );
        for level in wanted.defaults.values_mut() {
            if *level == NORMAL {
                *level = LOW;
            }
        }
        assert_eq!(shipped.edited(&wanted), Err(ErrorCode::InvalidRequest));
        wanted.replace = vec![Replaced {
            id: NORMAL,
            by: LOW,
        }];
        let changed = shipped.edited(&wanted).unwrap();
        let ids: Vec<_> = changed.levels.iter().map(|level| level.id).collect();
        assert_eq!(ids, [5, CRITICAL, HIGH, LOW]);
        assert_eq!(changed.levels[3].name, "Leftovers");
        // Work that chose the removed level, or a number, is not lost.
        assert_eq!(changed.resolve(LevelChoice::Level(NORMAL), None), 3);
        assert_eq!(changed.resolve(LevelChoice::Number(4), None), 3);
        assert_eq!(
            changed.may_choose(NORMAL, None),
            Err(ErrorCode::InvalidRequest)
        );

        // A level removed later passes on what it had taken over, and its
        // ID is not given out again.
        let mut wanted = edit(&changed);
        wanted.levels.pop();
        wanted.levels.push(LevelEdit {
            id: None,
            name: "Last".into(),
            gives_way: GivesWay::Stop,
        });
        wanted.levels.remove(0);
        wanted.replace = vec![Replaced { id: LOW, by: HIGH }, Replaced { id: 5, by: HIGH }];
        for level in wanted.defaults.values_mut() {
            if *level == LOW {
                *level = HIGH;
            }
        }
        let changed = changed.edited(&wanted).unwrap();
        assert_eq!(changed.levels.last().unwrap().id, 6);
        assert_eq!(changed.resolve(LevelChoice::Level(NORMAL), None), 1);
        assert_eq!(changed.resolve(LevelChoice::Number(0), None), 1);
    }

    #[test]
    fn a_list_that_would_lose_work_is_refused() {
        let shipped = PriorityLevels::default();
        let refuse = |change: fn(&mut PriorityLevelsEdit)| {
            let mut wanted = edit(&shipped);
            change(&mut wanted);
            assert_eq!(
                shipped.edited(&wanted),
                Err(ErrorCode::InvalidRequest),
                "{wanted:?}"
            );
        };
        refuse(|edit| edit.levels.clear());
        refuse(|edit| edit.levels[0].name = "  ".into());
        refuse(|edit| edit.levels[0].name = "HIGH".into());
        refuse(|edit| edit.levels[0].id = Some(HIGH));
        refuse(|edit| edit.levels[0].id = Some(77));
        refuse(|edit| edit.project_maximum = 77);
        refuse(|edit| {
            edit.defaults.remove(&LevelKind::Vm);
        });
        refuse(|edit| {
            edit.defaults.insert(LevelKind::Vm, 77);
        });
        refuse(|edit| edit.replace.push(Replaced { id: LOW, by: HIGH }));
        refuse(|edit| {
            edit.levels.pop();
            edit.defaults.insert(LevelKind::Model, NORMAL);
            edit.replace.push(Replaced { id: LOW, by: LOW });
        });
    }

    /// Who gives way on a full machine that holds this work, 250 millicores
    /// each and numbered from 1.
    fn leaves(
        levels: &PriorityLevels,
        asked_cpu: u64,
        rank: usize,
        work: [(LevelKind, usize); 4],
    ) -> Option<BTreeSet<u128>> {
        let node = machine();
        let (ledger, ids) = filled(&node, &[250; 4]);
        let occupants: Vec<_> = ids
            .into_iter()
            .zip(work)
            .map(|(workload, (kind, rank))| Occupant {
                workload,
                kind,
                rank,
            })
            .collect();
        let host = PlacementNode {
            node: &node,
            ledger: &ledger,
        };
        give_way(levels, &request(asked_cpu), rank, host, &occupants)
            .map(|ids| ids.iter().map(Uuid::as_u128).collect())
    }

    #[test]
    fn apps_databases_and_machines_are_never_interrupted_as_shipped() {
        let levels = PriorityLevels::default();
        // Not even when an owner put them on the lowest level.
        for rank in 1..=3 {
            let work = [
                (LevelKind::App, rank),
                (LevelKind::Database, rank),
                (LevelKind::Vm, rank),
                (LevelKind::App, rank),
            ];
            assert_eq!(leaves(&levels, 250, 0, work), None);
        }
    }

    #[test]
    fn only_lower_work_gives_way_and_no_more_than_needed() {
        let levels = PriorityLevels::default();
        let work = [
            (LevelKind::App, 1),
            (LevelKind::Sandbox, 2),
            (LevelKind::Sandbox, 2),
            (LevelKind::Model, 3),
        ];
        // The lowest level first, and one is enough.
        assert_eq!(leaves(&levels, 250, 1, work), Some([4].into()));
        assert_eq!(leaves(&levels, 500, 1, work), Some([2, 4].into()));
        // Equal work never gives way.
        assert_eq!(leaves(&levels, 500, 2, work), None);
        // Nothing is interrupted when all of it would still not be enough.
        assert_eq!(leaves(&levels, 1_000, 1, work), None);
    }

    #[test]
    fn work_gives_way_only_as_far_as_its_level_allows() {
        let mut levels = PriorityLevels::default();
        let work = |kind| {
            [
                (LevelKind::App, 1),
                (LevelKind::App, 1),
                (LevelKind::App, 1),
                (kind, 2),
            ]
        };
        // Normal allows a pause, and a simulator cannot be paused.
        assert_eq!(
            leaves(&levels, 250, 1, work(LevelKind::Desktop)),
            Some([4].into())
        );
        assert_eq!(leaves(&levels, 250, 1, work(LevelKind::Simulator)), None);
        levels.levels[2].gives_way = GivesWay::Stop;
        assert_eq!(
            leaves(&levels, 250, 1, work(LevelKind::Simulator)),
            Some([4].into())
        );
        levels.levels[2].gives_way = GivesWay::Unload;
        assert_eq!(leaves(&levels, 250, 1, work(LevelKind::Desktop)), None);
        assert_eq!(
            leaves(&levels, 250, 1, work(LevelKind::Sandbox)),
            Some([4].into())
        );
        assert_eq!(
            leaves(&levels, 250, 1, work(LevelKind::Model)),
            Some([4].into())
        );
    }
}
