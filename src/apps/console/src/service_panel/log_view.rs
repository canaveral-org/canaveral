//! The same virtual log list in the canvas panel and on a service's own screen.

use canaveral_sdk::types::ServiceReplicaLogsState;
use gpui_kit::{
    base::A11yDisabledExt as _, div, list, px, AnyElement, App, AppContext as _, Context, Entity,
    EventEmitter, FollowMode, HighlightStyle, InteractiveElement as _, IntoElement, KeyDownEvent,
    ListAlignment, ListOffset, ListState, ParentElement, Pixels, Render, Role, SharedString,
    StatefulInteractiveElement, Styled, StyledText, TestSupportExt as _, UnderlineStyle, Window,
};
use jiff::tz::TimeZone;

use crate::{
    api::{
        service_logs::{LogReader, ReadState},
        Place,
    },
    kit::{
        self,
        search::{SearchField, SearchKey},
        Pick,
    },
};

use super::{
    model::{
        log_words as words,
        logs::{brought_up, collect_keys, Entry, Filter, History, Key, PageChanges, Sources},
    },
    view::said,
    Close, ServicePanel,
};

pub(super) struct LogView {
    reader: Entity<LogReader>,
    sources: Sources,
    search: SearchField,
    filter: Filter,
    applied: Filter,
    filtering: bool,
    list: ListState,
    shown: Vec<Key>,
    seen: u64,
    revision: u64,
    shown_lines: usize,
    new_lines: usize,
    last: ReadState,
    zone: TimeZone,
    size: u16,
    layout_sources: (bool, bool),
    focus: gpui_kit::FocusHandle,
    notice_rows: Vec<String>,
    compact: bool,
    close: Option<Close>,
    _read: gpui_kit::Subscription,
}

struct ServiceMissing;

impl EventEmitter<ServiceMissing> for LogView {}

impl LogView {
    pub(super) fn new(
        place: Place,
        sources: Sources,
        close: Option<Close>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let reader = cx.new(|cx| LogReader::new(place, cx));
        let list = ListState::new(0, ListAlignment::Top, px(280.))
            .with_uniform_item_height(px(42. * kit::text_size::scale(cx)));
        list.set_follow_mode(FollowMode::Tail);
        Self {
            _read: cx.observe(&reader, |this, _, cx| this.received(cx)),
            reader,
            sources,
            search: SearchField::new(
                words::SEARCH,
                words::SEARCH,
                |this: &mut Self, cx| {
                    this.filter.search(&this.search.value(cx));
                    this.refilter(cx);
                },
                window,
                cx,
            ),
            filter: Filter::default(),
            applied: Filter::default(),
            filtering: false,
            list,
            shown: Vec::new(),
            seen: 0,
            revision: 0,
            shown_lines: 0,
            new_lines: 0,
            last: ReadState::Loading,
            zone: TimeZone::system(),
            size: kit::text_size::percent(cx),
            layout_sources: (false, false),
            focus: cx.focus_handle().tab_stop(true),
            notice_rows: Vec::new(),
            compact: kit::is_low(window, cx),
            close,
        }
    }

    pub(super) fn set_paused(&self, paused: bool, cx: &mut App) {
        self.reader
            .update(cx, |reader, _| reader.set_paused(paused));
    }

    pub(super) fn authorized(&self, cx: &App) -> bool {
        self.reader.read(cx).authorized(cx)
    }

    pub(super) fn sources(&mut self, sources: Sources, cx: &mut Context<Self>) {
        if self.sources != sources {
            self.sources = sources;
            cx.notify();
        }
    }

    fn copies(&self, cx: &App) -> Vec<u64> {
        let copies = self.reader.read(cx).history.copies.keys().copied();
        let mut options = (0..self.sources.copies.min(32))
            .chain(copies)
            .chain(self.filter.copy)
            .collect::<Vec<_>>();
        options.sort_unstable();
        options.dedup();
        options
    }

    fn containers(&self, cx: &App) -> Vec<String> {
        let kept = self
            .reader
            .read(cx)
            .history
            .containers
            .keys()
            .map(ToString::to_string);
        let mut options: Vec<_> = self
            .sources
            .containers
            .iter()
            .cloned()
            .chain(kept)
            .chain(self.filter.container.iter().cloned())
            .collect();
        options.sort_unstable();
        options.dedup();
        options
    }

    fn state_text(&self, copy: u64, cx: &App) -> Option<String> {
        let history = &self.reader.read(cx).history;
        let copy_log = history.copies.get(&copy)?;
        let name = copy_log
            .machine
            .and_then(|id| self.sources.machines.get(&id));
        Some(words::state(
            copy,
            copy_log.state.as_ref()?,
            name.map(String::as_str),
        ))
    }

    fn received(&mut self, cx: &mut Context<Self>) {
        let reader = self.reader.read(cx);
        let state = reader.state;
        let mut say = Vec::new();
        let changed = self.last != state;
        if changed {
            match state {
                ReadState::Current if matches!(self.last, ReadState::Behind(_)) => {
                    say.push(words::CURRENT.into())
                }
                ReadState::Behind(since) => say.push(words::behind(since, &self.zone)),
                ReadState::Missing => say.push(words::MISSING.into()),
                ReadState::Refused if reader.authorized(cx) => say.push(words::REFUSED.into()),
                _ => {}
            }
        }
        say.extend(
            reader
                .changes
                .availability
                .iter()
                .filter_map(|&copy| self.state_text(copy, cx)),
        );
        if changed && state == ReadState::Missing {
            cx.emit(ServiceMissing);
        }
        if !say.is_empty() {
            kit::announce(&say.join(" "), cx);
        }
        self.last = state;
        let reader = self.reader.read(cx);
        if matches!(state, ReadState::Refused | ReadState::Missing) {
            self.replace(Vec::new(), 0, cx);
        } else if reader.revision == self.revision + 1 {
            self.apply_page(&reader.history, &reader.changes);
        } else if reader.revision != self.revision {
            // A coalesced notification can skip a page's changes.
            let (shown, lines) = self.project_all(&reader.history);
            self.replace(shown, lines, cx);
        }
        let reader = self.reader.read(cx);
        self.revision = reader.revision;
        if reader.changes.provenance_changed {
            self.list.remeasure();
        }
        cx.notify();
    }

    fn apply_page(&mut self, history: &History, page: &PageChanges) {
        if self.list.is_following_tail() {
            self.seen = history.serial;
            self.new_lines = 0;
        }
        let mut removed = Vec::new();
        for &(key, line) in &page.evicted {
            if let Ok(index) = self.shown.binary_search(&key) {
                removed.push(index);
                if line {
                    self.shown_lines -= 1;
                    self.new_lines = self
                        .new_lines
                        .saturating_sub(usize::from(key.2 > self.seen));
                }
            }
        }
        for key in &page.moved {
            if let Ok(index) = self.shown.binary_search(key) {
                removed.push(index);
            }
        }
        removed.sort_unstable();
        removed.dedup();
        while let Some(last) = removed.pop() {
            let mut first = last;
            while removed.last().is_some_and(|&it| it + 1 == first) {
                first = removed.pop().expect("adjacent removed row");
            }
            self.shown.drain(first..=last);
            let prefix = self.notice_rows.len();
            self.list.splice(prefix + first..prefix + last + 1, 0);
        }

        // Merge only the keys introduced in this page. Adjacent arrivals
        // share a splice and keep the list's measured rows and scroll anchor.
        let mut inserts: Vec<(usize, Vec<Key>)> = Vec::new();
        for &key in &page.added {
            let row = &history.rows[&key];
            if !self.applied.shows(key, row) {
                continue;
            }
            if matches!(row.entry, Entry::Line(_)) {
                self.shown_lines += 1;
                self.new_lines += usize::from(key.2 > self.seen);
            }
            let at = self.shown.partition_point(|old| *old < key);
            if let Some((_, keys)) = inserts.last_mut().filter(|(index, _)| *index == at) {
                keys.push(key);
            } else {
                inserts.push((at, vec![key]));
            }
        }
        for (index, keys) in inserts.into_iter().rev() {
            let at = self.notice_rows.len() + index;
            self.list.splice(at..at, keys.len());
            self.shown.splice(index..index, keys);
        }
    }

    fn shows_gap(&self, history: &History) -> bool {
        self.shown.iter().any(|key| {
            let row = history.rows.get(key);
            row.is_some_and(|row| matches!(row.entry, Entry::Gap(_)))
        })
    }

    fn project_all(&self, history: &History) -> (Vec<Key>, usize) {
        collect_keys(
            &self.applied,
            history.rows.iter().map(|(&key, row)| (key, &**row)),
        )
    }

    fn replace(&mut self, keys: Vec<Key>, lines: usize, cx: &mut Context<Self>) {
        self.list.reset_with_uniform_height(
            self.notice_rows.len() + keys.len(),
            px(38. * kit::text_size::scale(cx)),
        );
        self.shown = keys;
        self.shown_lines = lines;
        self.bottom(cx);
    }

    fn refilter(&mut self, cx: &mut Context<Self>) {
        if self.filtering || self.filter == self.applied {
            return;
        }
        let reader = self.reader.read(cx);
        let serial = reader.history.serial;
        let filter = self.filter.clone();
        let rows: Vec<_> = reader
            .history
            .rows
            .iter()
            .map(|(&key, row)| (key, row.clone()))
            .collect();
        self.filtering = true;
        cx.spawn(async move |this, cx| {
            let (filter, found) = cx
                .background_executor()
                .spawn(async move {
                    let rows = rows.iter().map(|(key, row)| (*key, &**row));
                    let (found, _) = collect_keys(&filter, rows);
                    (filter, found)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.filtering = false;
                let reader = this.reader.read(cx);
                if !reader.authorized(cx)
                    || matches!(reader.state, ReadState::Refused | ReadState::Missing)
                {
                    return;
                }
                if this.filter != filter {
                    this.refilter(cx);
                    cx.notify();
                } else {
                    // Lines that arrived or left meanwhile do not start the
                    // search again: it would never end while many arrive.
                    let (keys, lines) = brought_up(found, serial, &filter, &reader.history);
                    this.applied = filter;
                    this.replace(keys, lines, cx);
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn bottom(&mut self, cx: &mut Context<Self>) {
        self.list.set_follow_mode(FollowMode::Tail);
        self.seen = self.reader.read(cx).history.serial;
        self.new_lines = 0;
        cx.notify();
    }

    /// Scrolls by about this much, so that a line starts at the top of the view.
    fn step(&self, by: Pixels) {
        if by > px(0.) && self.list.is_following_tail() {
            return;
        }
        let from = self.list.logical_scroll_top();
        self.list.scroll_by(by);
        let to = self.list.logical_scroll_top();
        if let Some(line) = self.list.bounds_for_item(to.item_ix) {
            let view = self.list.viewport_bounds().size.height;
            let rest = to_line_start(from, to, by, line.size.height, view);
            self.list.scroll_by(rest);
        }
    }

    fn key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let page = (self.list.viewport_bounds().size.height - px(36.)).max(px(36.));
        match event.keystroke.key.as_str() {
            "up" => self.step(-px(36.)),
            "down" => self.step(px(36.)),
            "pageup" => self.list.scroll_by(-page),
            "pagedown" => self.list.scroll_by(page),
            "home" => self.list.scroll_to(ListOffset::default()),
            "end" => self.bottom(cx),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn copy(&self, cx: &mut App) {
        if !self.authorized(cx) {
            return;
        }
        let rows = &self.reader.read(cx).history.rows;
        let text = self
            .shown
            .iter()
            .filter_map(|key| {
                let row = rows.get(key)?;
                let Entry::Line(line) = &row.entry else {
                    return None;
                };
                Some(words::copied_line(
                    row.millis?,
                    key.1,
                    &line.container,
                    &line.text,
                ))
            })
            .collect::<Vec<_>>()
            .join("\n");
        if !text.is_empty() {
            kit::copy(&text, cx);
            kit::announce(words::COPIED, cx);
        }
    }

    fn row(&self, index: usize, cx: &App) -> AnyElement {
        if let Some(note) = self.notice_rows.get(index) {
            return said(("log-note", index), note.clone())
                .w_full()
                .py(px(4.))
                .pr(px(14.))
                .text_color(kit::colors(cx).quiet)
                .into_any_element();
        }
        let reader = self.reader.read(cx);
        let Some((key, row)) = self
            .shown
            .get(index - self.notice_rows.len())
            .and_then(|key| Some((key, reader.history.rows.get(key)?)))
        else {
            return div().into_any_element();
        };
        let row_element = div()
            .id(("log-row", key.2 as usize))
            .test_support()
            .role(Role::ListItem)
            .flex()
            .flex_col()
            .min_w_0()
            .w_full();
        match &row.entry {
            Entry::Restart => divider(
                row_element,
                words::restart(key.1, row.millis, &self.zone, false),
                words::restart(key.1, row.millis, &self.zone, true),
                cx,
            ),
            Entry::Gap(gap) => {
                let text = words::gap(key.1, *gap);
                divider(row_element, text.clone(), text, cx)
            }
            Entry::Line(line) => {
                let (copies, containers) = self.layout_sources;
                let before = reader
                    .history
                    .copies
                    .get(&key.1)
                    .is_some_and(|copy| copy.from_before(row));
                let at = row.millis.unwrap_or_default();
                let mut header = vec![words::local(at, &self.zone, false)];
                header.extend(copies.then(|| words::copy(key.1)));
                header.extend(containers.then(|| line.container.to_string()));
                header.extend(line.error.then(|| words::ERROR_OUTPUT.into()));
                header.extend(before.then(|| words::BEFORE.into()));
                let label = format!(
                    "{}. {}",
                    std::iter::once(words::local(at, &self.zone, true))
                        .chain(header.iter().skip(1).cloned())
                        .collect::<Vec<_>>()
                        .join(", "),
                    line.text,
                );
                let header = header.into_iter().map(|part| div().min_w_0().child(part));
                let marks = self
                    .applied
                    .highlights(&line.text)
                    .into_iter()
                    .map(|range| {
                        (
                            range,
                            HighlightStyle {
                                underline: Some(UnderlineStyle {
                                    thickness: px(1.5),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            },
                        )
                    });
                let text =
                    StyledText::new(SharedString::from(line.text.as_ref())).with_highlights(marks);
                row_element
                    .aria_label(label)
                    .border_l_2()
                    .border_color(if line.error {
                        super::view::hsla(kit::palette(cx).danger)
                    } else {
                        gpui_kit::transparent_black()
                    })
                    .pl(px(6.))
                    .text_color(kit::colors(cx).ink)
                    .pr(px(14.))
                    .py(px(if self.compact { 2. } else { 4. }))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_x(kit::points(8.))
                            .text_color(kit::colors(cx).quiet)
                            .children(header),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .whitespace_normal()
                            .font_family(kit::theme::mono(cx))
                            .child(text),
                    )
                    .into_any_element()
            }
        }
    }

    fn notices(&self, cx: &App) -> Vec<String> {
        let reader = self.reader.read(cx);
        let mut notices: Vec<_> = match reader.state {
            ReadState::Behind(since) => vec![words::behind(since, &self.zone)],
            _ => Vec::new(),
        };
        for (&copy, read) in &reader.history.copies {
            if self.filter.copy.is_some_and(|chosen| copy != chosen) {
                continue;
            }
            if read
                .state
                .as_ref()
                .is_some_and(|state| *state != ServiceReplicaLogsState::Available)
            {
                notices.extend(self.state_text(copy, cx));
            }
        }
        if reader.history.trimmed {
            notices.push(words::TRIMMED.into());
        }
        notices
    }

    fn sync_notice_rows(&mut self, notes: Vec<String>) {
        if self.notice_rows == notes {
            return;
        }
        let length = self.notice_rows.len();
        if length == notes.len() {
            self.list.remeasure_items(0..length);
        } else {
            self.list.splice(0..length, notes.len());
        }
        self.notice_rows = notes;
    }
}

fn divider(
    row: impl StatefulInteractiveElement + ParentElement + Styled + IntoElement,
    text: String,
    label: String,
    cx: &App,
) -> AnyElement {
    let edge = gpui_kit::rgb(kit::palette(cx).edge.0);
    row.aria_label(label)
        .pr(px(14.))
        .py(px(4.))
        .text_color(kit::colors(cx).quiet)
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(div().w(px(10.)).h(px(1.)).bg(edge).flex_none())
                .child(div().min_w_0().child(text))
                .child(div().flex_1().min_w(px(12.)).h(px(1.)).bg(edge)),
        )
        .into_any_element()
}

fn pick<T: Clone + PartialEq + 'static>(
    compact: bool,
    (id, name, all): (&'static str, &'static str, &'static str),
    options: Vec<T>,
    chosen: Option<&T>,
    label: impl Fn(&T) -> String,
    apply: impl Fn(&mut Filter, Option<T>) + 'static,
    cx: &Context<LogView>,
) -> Option<AnyElement> {
    if options.len() <= 1 {
        return None;
    }
    let selected = chosen.and_then(|chosen| options.iter().position(|one| one == chosen));
    let choices = std::iter::once(all.to_owned())
        .chain(options.iter().map(label))
        .map(|label| Pick {
            label,
            refused: None,
        })
        .collect();
    let view = cx.weak_entity();
    let selected = Some(selected.map_or(0, |i| i + 1));
    let choose = move |index: usize, _: &mut Window, cx: &mut App| {
        let value = index
            .checked_sub(1)
            .and_then(|index| options.get(index).cloned());
        let _ = view.update(cx, |this, cx| {
            apply(&mut this.filter, value);
            this.refilter(cx);
        });
    };
    let choice = if compact {
        kit::pick_compact(id, name, choices, selected, choose).into_any_element()
    } else {
        kit::pick(id, name, choices, selected, choose).into_any_element()
    };
    Some(
        div()
            .min_w_0()
            .max_w_full()
            .child(choice)
            .into_any_element(),
    )
}

impl Render for LogView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.compact = kit::is_low(window, cx);
        self.search.set_compact(self.compact);
        let space = px(if self.compact { 4. } else { 8. });
        let frame = div()
            .id("logs")
            .test_support()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .gap(px(if self.compact { 2. } else { 10. }))
            .text_size(kit::points(13.))
            .line_height(kit::points(if self.compact { 14. } else { 17. }));
        if !self.authorized(cx) {
            return frame;
        }
        self.reader.update(cx, |reader, cx| reader.seen(cx));
        let copies = self.copies(cx);
        let containers = self.containers(cx);
        // A selected source is itself still a choice if the service changed.
        let layouts = (
            copies.len() > 1 && self.filter.copy.is_none(),
            containers.len() > 1 || self.filter.container.is_some(),
        );
        let size = kit::text_size::percent(cx);
        if self.layout_sources != layouts || self.size != size {
            self.list.remeasure();
            self.layout_sources = layouts;
            self.size = size;
        }
        let reader = self.reader.read(cx);
        if self.list.is_following_tail() {
            self.seen = reader.history.serial;
            self.new_lines = 0;
        }
        let mut notice = self.notices(cx);
        let has_notice = !notice.is_empty();
        let inline = self.compact || notice.len() > 3;
        self.sync_notice_rows(if inline {
            std::mem::take(&mut notice)
        } else {
            Vec::new()
        });
        let reader = self.reader.read(cx);
        let (shown, newer) = (self.shown_lines, self.new_lines);
        // Only the chosen copies count. What another one wrote says nothing
        // about a copy whose machine does not answer.
        let (mut readable_copy, mut unread_copy, mut has_lines) = (false, false, false);
        for (&number, copy) in &reader.history.copies {
            use ServiceReplicaLogsState::{Available, NoOutput};
            if self.applied.copy.is_none_or(|selected| selected == number) {
                readable_copy |= copy.state == Some(Available);
                unread_copy |= !matches!(copy.state, None | Some(Available | NoOutput));
                has_lines |= copy.lines > 0;
            }
        }
        let empty = match reader.state {
            ReadState::Loading => Some(words::LOADING),
            ReadState::Missing => Some(words::MISSING),
            ReadState::Refused => Some(words::REFUSED),
            _ if shown > 0 => None,
            _ if self.filtering => None,
            // The notice about the copy, or the row about missing lines, says why.
            _ if !has_lines && (unread_copy || self.shows_gap(&reader.history)) => None,
            _ if self.applied.searching() && (has_lines || readable_copy) => Some(words::NO_MATCH),
            _ if has_lines => Some(words::NONE_SHOWN),
            ReadState::Current if readable_copy && !reader.history.trimmed => Some(words::EMPTY),
            ReadState::Current if !has_notice => Some(words::NONE_REPORTED),
            _ => None,
        };
        let search = self.search.render(
            |this, key, window, cx| {
                if key == SearchKey::Close && this.search.has_text(cx) {
                    this.search.clear(window, cx);
                    this.filter.search("");
                    this.refilter(cx);
                } else if key == SearchKey::Close {
                    if let Some(close) = this.close.clone() {
                        close(window, cx);
                    }
                } else {
                    cx.propagate();
                }
            },
            cx,
        );
        let tools = div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap(space)
            .child(
                div()
                    .flex()
                    .flex_grow(1.)
                    .flex_shrink(1.)
                    // The choices go to a second row before the words of the
                    // search are cut off.
                    .flex_basis(kit::points(280.))
                    .min_w(kit::points(if self.compact { 190. } else { 160. }))
                    .items_center()
                    .gap(space)
                    .child(div().flex_1().min_w_0().child(search))
                    .child(kit::action_sized(
                        "copy-logs",
                        words::COPY,
                        Some(words::COPY_LINES.into()),
                        shown > 0,
                        self.compact,
                        cx.listener(|this, _, _, cx| this.copy(cx)),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .max_w_full()
                    .items_center()
                    .gap(px(4.))
                    .children(pick(
                        self.compact,
                        ("log-copy", words::COPIES, words::ALL_COPIES),
                        copies,
                        self.filter.copy.as_ref(),
                        |copy| words::copy(*copy),
                        |filter, value| filter.copy = value,
                        cx,
                    ))
                    .children(pick(
                        self.compact,
                        ("log-container", words::CONTAINERS, words::ALL_CONTAINERS),
                        containers,
                        self.filter.container.as_ref(),
                        Clone::clone,
                        |filter, value| filter.container = value,
                        cx,
                    )),
            );
        let view = cx.entity();
        let body = div()
            .size_full()
            .child(
                list(self.list.clone(), move |index, _, cx| {
                    view.read(cx).row(index, cx)
                })
                .size_full(),
            )
            .child(kit::scrollbar("log-scrollbar", &self.list));
        let body = div()
            .id("log-lines")
            .test_support()
            .track_focus(&self.focus)
            .role(Role::List)
            .aria_label(words::LINES)
            .on_key_down(cx.listener(|this, key, _, cx| this.key(key, cx)))
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(kit::focus_frame(body, &self.focus, window, cx))
            .a11y_disabled(false);
        let bar = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(kit::points(4.))
            .children(self.filter.searching().then(|| {
                said(
                    "log-matches",
                    if self.filtering {
                        words::SEARCHING.to_owned()
                    } else {
                        words::matches(shown)
                    },
                )
            }))
            .children((newer > 0).then(|| {
                let label = words::new_lines(newer);
                let face = div()
                    .px(kit::points(8.))
                    .py(kit::points(4.))
                    .child(label.clone());
                kit::pressable(
                    "new-logs",
                    label,
                    face,
                    cx.listener(|this, _, window, cx| {
                        this.bottom(cx);
                        window.focus(&this.focus, cx);
                    }),
                )
            }));
        frame
            .child(tools)
            .children((!notice.is_empty()).then(|| {
                div().text_color(kit::colors(cx).quiet).children(
                    notice
                        .into_iter()
                        .enumerate()
                        .map(|(i, note)| said(("log-note", i), note)),
                )
            }))
            .children((self.filter.searching() || newer > 0).then_some(bar))
            .children(empty.map(|text| said("empty-logs", text).text_color(kit::colors(cx).quiet)))
            .child(body)
    }
}

impl ServicePanel {
    pub(super) fn start_logs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.logs.is_some() {
            return;
        }
        let service = self.service.read(cx);
        let Some(read) = service.shown(cx) else {
            return;
        };
        let sources = Sources::new(&read.resource, service.nodes(cx));
        let logs = cx.new(|cx| LogView::new(self.place, sources, self.beside.clone(), window, cx));
        logs.update(cx, |logs, cx| {
            logs.set_paused(self.change_unavailable.is_some(), cx)
        });
        let observe = cx.subscribe(&logs, |this, _, _: &ServiceMissing, cx| {
            let service = this.service.read(cx).service().clone();
            service.update(cx, |service, cx| service.reload(cx));
        });
        self.logs = Some((logs, observe));
    }
}

/// How much further a step goes to end where a line starts: at the furthest
/// start that it passed or, when it passed none, at the next one if that is
/// near. In a low view with large text no line would be whole otherwise. A long
/// line is read part by part. `line` is the height of the line at `to`.
fn to_line_start(
    from: ListOffset,
    to: ListOffset,
    by: Pixels,
    line: Pixels,
    view: Pixels,
) -> Pixels {
    let hidden = to.offset_in_item;
    if hidden == px(0.) {
        return hidden;
    }
    let up = by < px(0.);
    let next = to.item_ix + 1;
    let (passed, back, on) = if up {
        let passed = next < from.item_ix || (next == from.item_ix && from.offset_in_item > px(0.));
        (passed, line - hidden, -hidden)
    } else {
        (to.item_ix > from.item_ix, -hidden, line - hidden)
    };
    if passed {
        back
    } else if on.abs() < by.abs() && (by + on).abs() <= view {
        on
    } else {
        px(0.)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where a step ends in a list of lines that are all this high.
    fn step(from: f32, by: f32, line: f32, view: f32) -> f32 {
        let at = |place: f32| ListOffset {
            item_ix: (place / line).floor() as usize,
            offset_in_item: px(place.rem_euclid(line)),
        };
        let to = (from + by).max(0.);
        to + f32::from(to_line_start(at(from), at(to), px(by), px(line), px(view)))
    }

    #[test]
    fn a_step_in_a_log_ends_where_a_line_starts() {
        // Several short lines in a step: the furthest that it passes.
        assert_eq!(step(100., -36., 20., 300.), 80.);
        assert_eq!(step(100., 36., 20., 300.), 120.);
        assert_eq!(step(110., -36., 20., 300.), 80.);
        assert_eq!(step(100., -36., 18., 300.), 72.);
        // Large text in a low view. The line that was cut off comes first.
        assert_eq!(step(130.5, -36., 60., 109.5), 120.);
        assert_eq!(step(120., -36., 60., 109.5), 60.);
        assert_eq!(step(178.5, -36., 60., 61.5), 120.);
        assert_eq!(step(60., 36., 60., 61.5), 120.);
        assert_eq!(step(10., -36., 60., 61.5), 0.);
    }

    #[test]
    fn a_step_never_skips_a_part_of_a_long_line() {
        assert_eq!(step(500., -36., 400., 100.), 464.);
        assert_eq!(step(500., 36., 400., 100.), 536.);
        // Its start and its end are in reach again.
        assert_eq!(step(450., -36., 400., 100.), 400.);
        assert_eq!(step(740., 36., 400., 100.), 800.);
    }
}
