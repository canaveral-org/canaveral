//! A project at a glance, for its card: its canvas in small, how many of its
//! services are healthy and what asks for attention.

use std::collections::BTreeMap;

use super::{
    layout::{arrange, height},
    map::{Answers, Map, Thing},
    places,
};
use crate::{
    api::ProjectLists,
    canvas::BlockVisual,
    model::{
        look::{Kind, Miniature, MiniatureBlock, Tone},
        text::volumes,
    },
};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Outline {
    pub miniature: Miniature,
    pub services: usize,
    pub healthy: usize,
    pub vms: usize,
    pub running: usize,
    pub volumes: usize,
    pub addresses: usize,
    pub databases: usize,
    pub secrets: usize,
    /// What the first service does that is not healthy.
    pub other: Option<String>,
    /// What the first virtual machine does that does not run.
    pub idle: Option<String>,
    /// What someone has to look at, by its name and what is wrong, the worst
    /// first.
    pub attention: Vec<(String, String, Tone)>,
}

impl Outline {
    pub fn new(things: &ProjectLists) -> Self {
        let map = Map::new(Answers {
            services: &things.services,
            vms: &things.vms,
            volumes: &things.volumes,
            databases: &things.databases,
            databases_unknown: false,
            plugins: &[],
            routes: &things.routes,
            secrets: &things.secrets,
            hostnames: None,
            nodes: &[],
        });
        let (drawing, _) = super::presentation::drawing(&map);
        let places = arrange(&drawing, &places::kept(&things.places));
        let mut outline = Self::default();
        let mut order = BTreeMap::new();
        for (thing, block) in &map.blocks {
            let tone = block.state.as_ref().map_or(Tone::Idle, |state| state.tone);
            let kind = match thing {
                Thing::Service(_) => {
                    outline.services += 1;
                    if tone == Tone::Active {
                        outline.healthy += 1;
                    } else if let (None, Some(state)) = (&outline.other, &block.state) {
                        outline.other = Some(state.text.clone());
                    }
                    Kind::Service
                }
                Thing::Vm(_) => {
                    outline.vms += 1;
                    if tone == Tone::Active {
                        outline.running += 1;
                    } else if let (None, Some(state)) = (&outline.idle, &block.state) {
                        outline.idle = Some(state.text.clone());
                    }
                    Kind::Vm
                }
                Thing::Volume(_) => {
                    outline.volumes += 1;
                    Kind::Volume
                }
                Thing::Route(_) => {
                    outline.addresses += 1;
                    Kind::Address
                }
                Thing::Database(_) => {
                    outline.databases += 1;
                    Kind::Database
                }
                Thing::Secret(_) => {
                    outline.secrets += 1;
                    Kind::Secret
                }
            };
            if let Some(state) = &block.state {
                if matches!(tone, Tone::Warning | Tone::Danger) {
                    let item = (block.label.clone(), state.text.clone(), tone);
                    outline.attention.push(item);
                }
            }
            let Some(place) = places.get(thing) else {
                continue;
            };
            let drawn = &drawing.blocks[thing];
            order.insert(*thing, outline.miniature.blocks.len());
            outline.miniature.blocks.push(MiniatureBlock {
                name: short(*thing, block),
                kind,
                tone: drawn.state.as_ref().map_or(tone, |state| state.tone),
                x: place.x,
                y: place.y,
                width: crate::kit::measure::CANVAS_BLOCK,
                height: height(drawn),
            });
        }
        outline.miniature.lines = drawing
            .lines
            .iter()
            .map(|line| (order[&line.from], order[&line.to]))
            .collect();
        outline
            .attention
            .sort_by_key(|(name, _, tone)| (*tone != Tone::Danger, name.clone()));
        outline
    }

    /// How the project is doing: what is wrong first, and otherwise how many
    /// of its services are healthy, or of its virtual machines run if it has no
    /// services. The lists do not tell whether an address takes traffic.
    pub fn standing(&self) -> (Tone, String) {
        if let Some((name, what, tone)) = self.attention.first() {
            let more = match self.attention.len() {
                1 => String::new(),
                count => format!(", and {} more", count - 1),
            };
            return (*tone, format!("{name}: {what}{more}"));
        }
        match (self.healthy, self.services) {
            _ if self.miniature.blocks.is_empty() => (Tone::Idle, "Nothing in it yet".into()),
            (_, 0) if self.vms > 0 => self.machines(),
            (_, 0) => (Tone::Idle, "No services".into()),
            (1, 1) => (Tone::Active, "Service healthy".into()),
            (healthy, services) if healthy == services => {
                (Tone::Active, format!("{services} services healthy"))
            }
            (0, 1) => (Tone::Busy, self.other.clone().unwrap_or_default()),
            (healthy, services) => (
                Tone::Busy,
                format!("{healthy} of {services} services healthy"),
            ),
        }
    }

    fn machines(&self) -> (Tone, String) {
        match (self.running, self.vms) {
            (1, 1) => (Tone::Active, "Virtual machine running".into()),
            (running, vms) if running == vms => {
                (Tone::Active, format!("{vms} virtual machines running"))
            }
            (0, 1) => (Tone::Busy, self.idle.clone().unwrap_or_default()),
            (running, vms) => (
                Tone::Busy,
                format!("{running} of {vms} virtual machines running"),
            ),
        }
    }

    /// What to say beside [`Self::standing`]: how many services are healthy
    /// where something is wrong, and where all are, what was not looked at.
    pub fn health(&self) -> Option<String> {
        let (healthy, services) = (self.healthy, self.services);
        if !self.attention.is_empty() {
            return (services > 1).then(|| format!("{healthy} of {services} healthy"));
        }
        let unchecked = match self.addresses {
            0 => return None,
            1 => "Address unchecked",
            _ => "Addresses unchecked",
        };
        (services > 0 && healthy == services).then(|| unchecked.into())
    }

    /// The short count at the foot of a project's picture.
    pub fn healthy_count(&self) -> Option<String> {
        (self.services > 0).then(|| format!("{} of {} healthy", self.healthy, self.services))
    }

    /// How many there are of each kind that it has, in words.
    pub fn counts(&self) -> Vec<(Kind, usize, String)> {
        [
            (Kind::Service, self.services, "service", "services"),
            (Kind::Vm, self.vms, "virtual machine", "virtual machines"),
            (Kind::Volume, self.volumes, "volume", "volumes"),
            (Kind::Address, self.addresses, "address", "addresses"),
            (Kind::Database, self.databases, "database", "databases"),
            (Kind::Secret, self.secrets, "secret", "secrets"),
        ]
        .into_iter()
        .filter(|(_, count, ..)| *count > 0)
        .map(|(kind, count, one, many)| {
            let word = if count == 1 { one } else { many };
            (kind, count, format!("{count} {word}"))
        })
        .collect()
    }
}

/// A name for a small block. Of a folder that is its last part, and of a volume
/// that nobody named its size.
fn short(thing: Thing, block: &BlockVisual) -> String {
    let label = block.label.as_str();
    let named = match thing {
        Thing::Volume(_) if label.starts_with('/') => label.rsplit('/').next(),
        Thing::Volume(id) if label == volumes::unnamed(id) => {
            let detail = block.detail.as_deref();
            detail.and_then(|detail| Some(detail.split_once(", ")?.1))
        }
        _ => None,
    };
    let named = named.filter(|name| !name.is_empty());
    named.unwrap_or(label).into()
}
