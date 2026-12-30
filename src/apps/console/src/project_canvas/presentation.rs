//! The parts drawn together on one block. The underlying map keeps every
//! resource and connection for operations, the list, and Find.

use std::collections::BTreeMap;

use super::{
    map::{Map, Thing},
    text,
};
use crate::canvas::{BlockFooter, BlockRow, BlockState, BlockVisual, Tone};

const VOLUMES_SHOWN: usize = 3;

pub(super) fn parents(map: &Map) -> BTreeMap<Thing, Thing> {
    map.lines
        .iter()
        .filter_map(|line| match (line.from, line.to) {
            (address @ Thing::Route(_), service @ Thing::Service(_)) => Some((address, service)),
            (parent @ (Thing::Service(_) | Thing::Database(_)), part @ Thing::Volume(_)) => {
                Some((part, parent))
            }
            _ => None,
        })
        .chain(
            map.addresses_without_ports
                .iter()
                .map(|(&part, &parent)| (part, parent)),
        )
        .collect()
}

pub(super) fn drawing(map: &Map) -> (Map, BTreeMap<Thing, Thing>) {
    let parents = parents(map);
    let mut parts = BTreeMap::<_, Vec<_>>::new();
    for (&part, &parent) in &parents {
        parts.entry(parent).or_default().push(part);
    }
    for parts in parts.values_mut() {
        order_parts(parts, map);
    }
    let blocks = map
        .blocks
        .iter()
        .filter(|(thing, _)| !parents.contains_key(thing))
        .map(|(&thing, block)| {
            let mut shown = block.clone();
            shown.rows.clear();
            shown.indicators.clear();
            for row in &block.rows {
                if let BlockRow::Text { name, value } = row {
                    shown.decorate().notes.push(format!("{name}: {value}"));
                }
            }
            if matches!(thing, Thing::Volume(_)) {
                shown.decorate().footer.push(volume(block, None));
            }
            if matches!(thing, Thing::Route(_)) {
                shown.state.get_or_insert_with(text::address_unknown);
            }
            if let Some(parts) = parts.get(&thing) {
                dress(&mut shown, parts, map);
            }
            (thing, shown)
        })
        .collect();
    let lines = map
        .lines
        .iter()
        .filter(|line| !parents.contains_key(&line.from) && !parents.contains_key(&line.to))
        .copied()
        .collect();
    (
        Map {
            blocks,
            lines,
            ..Map::default()
        },
        parents,
    )
}

pub(super) fn order_parts(parts: &mut [Thing], map: &Map) {
    parts.sort_by(|first, second| {
        let address = |&thing| !matches!(thing, Thing::Route(_));
        let first_block = &map.blocks[first];
        let second_block = &map.blocks[second];
        let tone = |block| trouble(block).map(|state| state.tone);
        address(first)
            .cmp(&address(second))
            .then_with(|| tone(second_block).cmp(&tone(first_block)))
            .then_with(|| first_block.label.cmp(&second_block.label))
    });
}

fn dress(shown: &mut BlockVisual, parts: &[Thing], map: &Map) {
    let address = |part| {
        map.addresses.get(part).map(|address| {
            address
                .shown
                .strip_prefix("https://")
                .unwrap_or(&address.shown)
        })
    };
    let mut addresses: Vec<_> = parts.iter().filter_map(address).collect();
    addresses.sort_unstable();
    if let Some(first) = addresses.first() {
        shown.detail = Some((*first).into());
        if addresses.len() > 1 {
            shown.decorate().detail_tail = Some(text::more_addresses(addresses.len() - 1));
        }
    }
    let volumes: Vec<_> = parts
        .iter()
        .filter(|part| matches!(part, Thing::Volume(_)))
        .filter_map(|part| map.blocks.get(part))
        .collect();
    for block in volumes.iter().take(VOLUMES_SHOWN) {
        shown
            .decorate()
            .footer
            .push(volume(block, Some("icons/hard-drive.svg")));
    }
    if volumes.len() > VOLUMES_SHOWN {
        shown.decorate().footer.push(BlockFooter {
            label: text::more_volumes(volumes.len() - VOLUMES_SHOWN),
            ..Default::default()
        });
    }
    let unknown = text::address_unknown();
    let trouble = parts
        .iter()
        .filter_map(|part| {
            let block = map.blocks.get(part)?;
            let state = match part {
                Thing::Route(_) => {
                    let state = block.state.as_ref().unwrap_or(&unknown);
                    (state.tone != Tone::Active).then_some(state)
                }
                _ => trouble(block),
            }?;
            Some((block, state))
        })
        .max_by_key(|(_, state)| state.tone);
    if let Some((part, state)) = trouble {
        if shown.state.as_ref().is_none_or(|own| own.tone < state.tone) {
            shown.state = Some(BlockState {
                tone: state.tone,
                text: text::part_trouble(&part.label, &state.text),
            });
            shown.decorate().part_state = Some((part.label.clone(), state.text.clone()));
        }
    }
}

fn trouble(block: &BlockVisual) -> Option<&BlockState> {
    block
        .state
        .as_ref()
        .filter(|state| matches!(state.tone, Tone::Warning | Tone::Danger))
}

fn volume(block: &BlockVisual, icon: Option<&'static str>) -> BlockFooter {
    let fill = block.rows.iter().find_map(|row| match row {
        BlockRow::Meter { share, .. } => Some(*share),
        _ => None,
    });
    BlockFooter {
        part: None,
        icon,
        label: if icon.is_some() {
            block.label.clone()
        } else {
            text::SPACE_USED.into()
        },
        value: fill.map_or_else(|| text::SPACE_UNKNOWN.into(), text::volume_used),
        tone: trouble(block).map(|state| state.tone),
        fill,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project_canvas::map::{Address, Line};

    fn id(number: u8) -> canaveral_sdk::types::Id {
        format!("00000000-0000-4000-8000-{number:012}")
            .parse()
            .unwrap()
    }

    #[test]
    fn attached_parts_share_their_owners_block_and_report_the_worst_problem() {
        let service = Thing::Service(id(1));
        let database = Thing::Database(id(2));
        let used = Thing::Volume(id(3));
        let free = Thing::Volume(id(4));
        let unmatched = Thing::Route(id(5));
        let mut map = Map::default();
        for thing in [service, database, used, free, unmatched] {
            map.blocks.insert(thing, BlockVisual::default());
        }
        map.lines.insert(Line {
            from: database,
            to: used,
        });
        for number in 6..10 {
            let volume = Thing::Volume(id(number));
            let tone = if number == 9 {
                Tone::Warning
            } else {
                Tone::Active
            };
            map.blocks.insert(
                volume,
                BlockVisual {
                    label: format!("drive-{number}"),
                    state: Some(BlockState {
                        tone,
                        text: "Nearly full".into(),
                    }),
                    rows: vec![BlockRow::Meter {
                        name: "Space".into(),
                        value: "97% used".into(),
                        share: 0.97,
                    }],
                    ..Default::default()
                },
            );
            map.lines.insert(Line {
                from: service,
                to: volume,
            });
        }
        for number in 10..13 {
            let address = Thing::Route(id(number));
            let label = format!("host-{number}.example");
            let shown = format!("https://{label}");
            map.blocks.insert(
                address,
                BlockVisual {
                    label,
                    state: (number == 12).then(|| BlockState {
                        tone: Tone::Danger,
                        text: "Does not answer".into(),
                    }),
                    ..Default::default()
                },
            );
            map.addresses.insert(
                address,
                Address {
                    shown: shown.clone(),
                    copied: shown,
                },
            );
            map.lines.insert(Line {
                from: address,
                to: service,
            });
        }
        let (drawing, parents) = drawing(&map);
        assert_eq!(drawing.blocks.len(), 4);
        assert!(drawing.blocks.contains_key(&unmatched) && drawing.blocks.contains_key(&free));
        assert_eq!(parents[&used], database);
        assert!(drawing.lines.is_empty());
        assert_eq!(drawing.blocks[&database].footer().len(), 1);
        let shown = &drawing.blocks[&service];
        assert_eq!(shown.detail.as_deref(), Some("host-10.example"));
        assert_eq!(shown.detail_tail(), Some("and 2 more"));
        assert_eq!(shown.footer().len(), 4);
        assert_eq!(shown.footer()[0].value, "97% used");
        assert_eq!(shown.footer()[3].label, "1 more volume");
        assert_eq!(shown.state.as_ref().unwrap().tone, Tone::Danger);
        map.blocks.get_mut(&Thing::Route(id(12))).unwrap().state = None;
        let (drawn, _) = super::drawing(&map);
        assert_eq!(
            drawn.blocks[&service].state.as_ref().unwrap().text,
            "drive-9: Nearly full"
        );
    }
}
