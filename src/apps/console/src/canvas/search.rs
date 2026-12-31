//! Finding a block by its name, its detail or its kind. What does not match
//! fades while the field is open, on the canvas and on the map.

use std::collections::HashSet;

use gpui_kit::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _, Role, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window, div,
    prelude::FluentBuilder as _, px, rgb, svg,
};

use super::{
    BlockView, GroupId, Refusal, Zoom,
    outline::told_apart,
    paint::OVERVIEW,
    scene::{Item, count},
    view::{CanvasView, Gesture, surface},
};
use crate::{
    kit::{
        self,
        search::{SearchField, SearchKey},
    },
    model::palette::Appearance,
};

/// How many are listed. More of them take longer to read than to type on.
const MOST: usize = 8;

pub(super) struct Search {
    pub field: SearchField,
    /// The text of the last answer.
    asked: String,
    /// The blocks may be others since then.
    pub stale: bool,
    found: Vec<Found>,
    /// What stands for the blocks that match.
    standing: HashSet<Item>,
    marked: usize,
    /// Keeps the marked one in sight where not all of them fit.
    scroll: ScrollHandle,
}

#[derive(Clone, Debug, PartialEq)]
struct Found {
    item: Item,
    icon: &'static str,
    label: String,
    detail: Option<String>,
    /// The collapsed group that hides it, and the name of that.
    within: Option<(GroupId, String)>,
}

impl Found {
    fn beside(&self) -> String {
        let group = self.within.as_ref().map(|(_, label)| format!("in {label}"));
        let parts: Vec<_> = self.detail.clone().into_iter().chain(group).collect();
        parts.join(", ")
    }

    fn words(&self) -> String {
        let beside = self.beside();
        let and = if beside.is_empty() { "" } else { ", " };
        format!("{}{and}{beside}", self.label)
    }
}

/// How well something fits all these words, where less is better.
fn rank(words: &[String], label: &str, others: [&str; 2]) -> Option<u8> {
    let label = label.to_lowercase();
    let others = others.map(str::to_lowercase);
    words.iter().try_fold(0, |worst, word| {
        let mut parts = label.split(|letter: char| !letter.is_alphanumeric());
        let rank = if label.starts_with(word) {
            0
        } else if parts.any(|part| part.starts_with(word)) {
            1
        } else if label.contains(word) {
            2
        } else if others.iter().any(|other| other.contains(word)) {
            3
        } else {
            return None;
        };
        Some(rank.max(worst))
    })
}

impl CanvasView {
    /// Opens the field to find a block with.
    pub fn find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(window, cx);
        if self.search.is_none() {
            let field = SearchField::new(
                "Find a block",
                "Name, detail or kind",
                |_: &mut Self, cx| cx.notify(),
                window,
                cx,
            );
            self.search = Some(Search {
                field,
                asked: String::new(),
                stale: false,
                found: Vec::new(),
                standing: HashSet::new(),
                marked: 0,
                scroll: ScrollHandle::new(),
            });
        }
        if let Some(search) = &self.search {
            search.field.focus(window, cx);
        }
        self.gesture = Gesture::Idle;
        self.notice = None;
        cx.notify();
    }

    fn matches_of(&self, asked: &str) -> Vec<Found> {
        let asked = asked.to_lowercase();
        let words: Vec<_> = asked.split_whitespace().map(String::from).collect();
        if words.is_empty() {
            return Vec::new();
        }
        let mut ranked = Vec::new();
        let mut consider = |found: Found, kind: &str| {
            let detail = found.detail.as_deref().unwrap_or_default();
            if let Some(rank) = rank(&words, &found.label, [detail, kind]) {
                ranked.push((rank, found));
            }
        };
        let kind = |item: Item| match item {
            Item::Block(id) => self.canvas.kind(id),
            Item::Group(_) => None,
        };
        for node in &self.scene.nodes {
            let found = Found {
                item: node.id,
                icon: node.icon,
                label: node.visual.label.clone(),
                detail: node.visual.detail.clone(),
                within: None,
            };
            consider(found, kind(node.id).map_or("", |kind| kind.name));
            let Item::Group(group) = node.id else {
                continue;
            };
            for &id in &node.blocks {
                let (label, detail) = match self.canvas.view(id, Zoom::Normal) {
                    Some(BlockView::Known(visual)) => (visual.label, visual.detail),
                    Some(BlockView::Unknown { kind } | BlockView::Failed { kind, .. }) => {
                        (kind, None)
                    }
                    None => continue,
                };
                let kind = kind(id.into());
                let found = Found {
                    item: id.into(),
                    icon: kind.map_or("icons/info.svg", |kind| kind.icon),
                    label,
                    detail,
                    within: Some((group, node.visual.label.clone())),
                };
                consider(found, kind.map_or("", |kind| kind.name));
            }
        }
        for (part, _) in self.canvas.parts() {
            let Some(BlockView::Known(visual)) = self.canvas.view(part, Zoom::Normal) else {
                continue;
            };
            let Some(kind) = self.canvas.kind(part) else {
                continue;
            };
            consider(
                Found {
                    item: part.into(),
                    icon: kind.icon,
                    label: visual.label,
                    detail: visual.detail,
                    within: None,
                },
                kind.name,
            );
        }
        ranked.sort_by_cached_key(|(rank, found)| (*rank, found.label.to_lowercase()));
        ranked.into_iter().map(|(_, found)| found).collect()
    }

    /// Looks again when the text or the blocks changed.
    pub(super) fn look_up(&mut self, cx: &Context<Self>) {
        let Some(search) = &self.search else {
            return;
        };
        let asked = search.field.value(cx);
        let typed = asked != search.asked;
        if !typed && !search.stale {
            return;
        }
        let found = self.matches_of(&asked);
        // The mark stays where it was when only the blocks changed.
        let kept = search.found.get(search.marked).filter(|_| !typed);
        let marked = kept
            .and_then(|kept| found.iter().position(|found| found.item == kept.item))
            .filter(|&index| index < MOST)
            .unwrap_or(0);
        let words = match found.first() {
            Some(first) => format!("{} found. {}", count(found.len()), first.words()),
            None if asked.trim().is_empty() => String::new(),
            None => "No block matches.".into(),
        };
        if let Some(search) = &mut self.search {
            search.standing = found
                .iter()
                .map(|found| match found.within {
                    Some((group, _)) => Item::Group(group),
                    None => match found.item {
                        Item::Block(id) => {
                            self.scene.node_for(id).map_or(found.item, |node| node.id)
                        }
                        Item::Group(_) => found.item,
                    },
                })
                .collect();
            (search.asked, search.stale) = (asked, false);
            (search.found, search.marked) = (found, marked);
            search.scroll.scroll_to_item(marked);
        }
        if typed {
            self.say(words);
        }
    }

    /// Whether this may be what the person looks for.
    pub(super) fn matches(&self, item: Item) -> bool {
        let standing = self.search.as_ref().map(|search| &search.standing);
        standing.is_none_or(|standing| standing.is_empty() || standing.contains(&item))
    }

    pub(super) fn search_mark(&self) -> Option<Item> {
        let search = self.search.as_ref()?;
        let found = search.found.get(search.marked)?;
        match found.item {
            Item::Block(block) => self.scene.node_for(block).map(|node| node.id),
            item @ Item::Group(_) => Some(item),
        }
    }

    pub(super) fn close_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.search.take().is_some() {
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    fn on_search_key(&mut self, key: SearchKey, window: &mut Window, cx: &mut Context<Self>) {
        self.look_up(cx);
        let Some(search) = &mut self.search else {
            return;
        };
        let listed = search.found.len().min(MOST);
        let step = match key {
            SearchKey::Close => return self.close_search(window, cx),
            SearchKey::Choose => {
                let marked = search.marked;
                return self.choose_found(marked, window, cx);
            }
            _ if listed == 0 => return,
            SearchKey::Next => 1,
            SearchKey::Previous => listed - 1,
        };
        search.marked = (search.marked + step) % listed;
        search.scroll.scroll_to_item(search.marked);
        let mut names = told_apart(search.found.iter().map(Found::words).collect());
        let words = names.swap_remove(search.marked);
        self.say(words);
        cx.notify();
    }

    /// Selects a block that was found and shows it, also from its group.
    fn choose_found(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let search = self.search.as_ref();
        let Some(found) = search.and_then(|search| search.found.get(index)).cloned() else {
            return;
        };
        self.close_search(window, cx);
        if let Some((group, _)) = found.within {
            self.fold(group, false, cx);
        }
        let node = match found.item {
            Item::Block(id) => self.scene.node_for(id),
            Item::Group(_) => self.scene.node(found.item),
        };
        let Some(area) = node.map(|node| node.area) else {
            if self.notice.is_none() {
                self.refuse(Refusal::new("This block is no longer shown."));
            }
            return;
        };
        match found.item {
            Item::Block(id) => self.select(Some(id), cx),
            Item::Group(_) => self.select_item(Some(found.item), cx),
        }
        // From far away it could be seen, but not read.
        if self.aimed().zoom < OVERVIEW {
            self.glide_to(self.fitted(area), cx);
        }
    }

    pub(super) fn render_search(
        &self,
        appearance: Appearance,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement> {
        let search = self.search.as_ref()?;
        let palette = kit::theme::palette_for(appearance, cx);
        let listed = search.found.len().min(MOST);
        let names = told_apart(search.found.iter().map(Found::words).collect());
        let rows = search.found.iter().zip(names).take(MOST).enumerate();
        let rows = rows.map(|(index, (found, name))| {
            let marked = index == search.marked;
            div()
                .id(("found", index))
                .test_support()
                .role(Role::ListBoxOption)
                .aria_label(name)
                .aria_selected(marked)
                .aria_position_in_set(index + 1)
                .aria_size_of_set(listed)
                .flex()
                .items_center()
                .gap_2()
                .flex_none()
                .h(kit::points(32.))
                .px_2()
                .rounded_md()
                .when(marked, |row| row.bg(rgb(palette.selected.0)))
                .when(!marked, |row| row.hover(|row| row.bg(rgb(palette.hover.0))))
                .child(
                    svg()
                        .path(found.icon)
                        .size_4()
                        .flex_none()
                        .text_color(rgb(palette.quiet.0)),
                )
                .child(
                    div()
                        .max_w(kit::points(200.))
                        .truncate()
                        .child(SharedString::from(found.label.clone())),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(rgb(palette.quiet.0))
                        .child(SharedString::from(found.beside())),
                )
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.choose_found(index, window, cx);
                }))
        });
        let more = search.found.len().saturating_sub(MOST);
        let note = if search.found.is_empty() && !search.asked.trim().is_empty() {
            Some("No block matches.".into())
        } else {
            (more > 0).then(|| format!("{more} more. Type more to find one of them."))
        };
        let list = div()
            .id("found")
            .role(Role::ListBox)
            .aria_label("Blocks that match")
            .flex()
            .flex_col()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&search.scroll)
            .children(rows);
        let panel = surface(palette, appearance)
            .relative()
            .w(kit::points(380.))
            .max_w_full()
            .max_h(px((self.viewport().y - 32.).max(0.)))
            .p_1p5()
            .gap_1()
            // Nothing below it gets the pointer.
            .occlude()
            .child(search.field.render(Self::on_search_key, cx))
            .when(!search.found.is_empty(), |panel| {
                panel.child(kit::scrolling_gestures(
                    "found-gestures",
                    &search.scroll,
                    list,
                ))
            })
            .children(note.map(|note: String| {
                div()
                    .px_2()
                    .py_1()
                    .text_color(rgb(palette.quiet.0))
                    .child(SharedString::from(note))
            }));
        Some(
            div()
                .absolute()
                .top_4()
                .w_full()
                .px_4()
                .flex()
                .justify_center()
                .child(panel),
        )
    }
}

#[cfg(test)]
impl CanvasView {
    /// The names of what was found, in order.
    pub fn found(&self) -> Vec<String> {
        let found = self.search.iter().flat_map(|search| &search.found);
        found.map(|found| found.label.clone()).collect()
    }
}
