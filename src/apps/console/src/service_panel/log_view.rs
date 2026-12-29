//! The same virtual log list in the canvas panel and on a service's own screen.

use std::cmp::Ordering;

use canaveral_sdk::types::ServiceReplicaLogsState;
use gpui_kit::{
    div, list, px, AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FollowMode,
    HighlightStyle, InteractiveElement as _, IntoElement, KeyDownEvent, ListAlignment, ListOffset,
    ListState, ParentElement as _, Render, Role, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, StyledText, TestSupportExt as _, UnderlineStyle,
    Window,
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
        logs::{Entry, Filter, Key, Sources},
    },
    view::said,
    Close, ServicePanel,
};

pub(super) struct LogView {
    reader: Entity<LogReader>,
    sources: Sources,
    search: SearchField,
    filter: Filter,
    list: ListState,
    shown: Vec<Key>,
    seen: u64,
    projected: u64,
    shown_lines: usize,
    new_lines: usize,
    last: ReadState,
    zone: TimeZone,
    size: u16,
    layout_sources: (bool, bool),
    focus: gpui_kit::FocusHandle,
    notice_focus: gpui_kit::FocusHandle,
    notice_scroll: ScrollHandle,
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
            )
            .compact(),
            filter: Filter::default(),
            list,
            shown: Vec::new(),
            seen: 0,
            projected: 0,
            shown_lines: 0,
            new_lines: 0,
            last: ReadState::Loading,
            zone: TimeZone::system(),
            size: kit::text_size::percent(cx),
            layout_sources: (false, false),
            focus: cx.focus_handle().tab_stop(true),
            notice_focus: cx.focus_handle().tab_stop(true),
            notice_scroll: ScrollHandle::new(),
            close,
        }
    }

    pub(super) fn authorized(&self, cx: &App) -> bool {
        self.reader.read(cx).authorized(cx)
    }

    pub(super) fn sources(&mut self, sources: Sources, cx: &mut Context<Self>) {
        if self.sources != sources {
            self.sources = sources;
            self.project(true, cx);
            cx.notify();
        }
    }

    fn copies(&self, cx: &App) -> Vec<u64> {
        let copies = self.reader.read(cx).history.copies.keys().copied();
        let mut options = (0..self.sources.copies.min(32))
            .chain(copies)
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
        if self.projected != self.reader.read(cx).history.serial {
            self.project(false, cx);
        }
        if !self.reader.read(cx).changes.is_empty() {
            self.list.remeasure();
        }
        cx.notify();
    }

    fn project(&mut self, filtering: bool, cx: &App) {
        let reader = self.reader.read(cx);
        let history = &reader.history;
        if self.list.is_following_tail() {
            self.seen = history.serial;
        }
        let mut previous = self.shown.iter().copied().peekable();
        let (mut shown, mut shown_lines, mut newer) = (Vec::new(), 0, 0);
        for (&key, row) in &history.rows {
            while previous.peek().is_some_and(|&old| old < key) {
                previous.next();
            }
            let matches =
                if filtering || key.2 > self.projected || matches!(row.entry, Entry::Restart) {
                    self.filter.shows(key, row)
                } else {
                    previous.peek() == Some(&key)
                };
            if matches {
                shown.push(key);
                if matches!(row.entry, Entry::Line(_)) {
                    shown_lines += 1;
                    newer += usize::from(key.2 > self.seen);
                }
            }
        }
        (self.projected, self.shown_lines, self.new_lines) = (history.serial, shown_lines, newer);

        // Splice just changed ranges so measurements and the scroll anchor
        // of a row already on screen survive pages and interleaved arrivals.
        let (mut old, mut new) = (0, 0);
        let mut changes = Vec::new();
        while old < self.shown.len() || new < shown.len() {
            if self.shown.get(old) == shown.get(new) {
                old += 1;
                new += 1;
                continue;
            }
            let (start, inserted) = (old, new);
            while self.shown.get(old) != shown.get(new) {
                match (self.shown.get(old), shown.get(new)) {
                    (Some(a), Some(b)) if a.cmp(b) == Ordering::Less => old += 1,
                    (_, Some(_)) => new += 1,
                    (Some(_), None) => old += 1,
                    (None, None) => unreachable!(),
                }
            }
            changes.push((start..old, new - inserted));
        }
        for (range, count) in changes.into_iter().rev() {
            self.list.splice(range, count);
        }
        self.shown = shown;
    }

    fn refilter(&mut self, cx: &mut Context<Self>) {
        self.project(true, cx);
        self.bottom(cx);
    }

    fn bottom(&mut self, cx: &mut Context<Self>) {
        self.list.set_follow_mode(FollowMode::Tail);
        self.seen = self.reader.read(cx).history.serial;
        self.new_lines = 0;
        cx.notify();
    }

    fn key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let page = (self.list.viewport_bounds().size.height - px(36.)).max(px(36.));
        match event.keystroke.key.as_str() {
            "up" => self.list.scroll_by(-px(36.)),
            "down" => self.list.scroll_by(px(36.)),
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
        let reader = self.reader.read(cx);
        let Some((key, row)) = self
            .shown
            .get(index)
            .and_then(|key| Some((key, reader.history.rows.get(key)?)))
        else {
            return div().into_any_element();
        };
        let row_element = div()
            .id(("log-row", key.2 as usize))
            .role(Role::ListItem)
            .flex()
            .flex_col()
            .min_w_0()
            .pl(kit::points(8.))
            .pr(px(14.))
            .py(kit::points(4.));
        match &row.entry {
            Entry::Restart => row_element
                .aria_label(words::restart(key.1, row.millis, &self.zone, true))
                .border_t_1()
                .border_color(gpui_kit::rgb(kit::palette(cx).edge.0))
                .text_color(kit::colors(cx).quiet)
                .child(words::restart(key.1, row.millis, &self.zone, false))
                .into_any_element(),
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
                let marks = self.filter.highlights(&line.text).into_iter().map(|range| {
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
            if read.dropped {
                notices.push(words::dropped(copy));
            }
        }
        if reader.history.trimmed {
            notices.push(words::TRIMMED.into());
        }
        notices
    }

    fn notice_area(
        &self,
        notice: Vec<String>,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let area = div()
            .id("log-notices")
            .test_support()
            .role(Role::ScrollView)
            .aria_label(words::NOTICES)
            .track_focus(&self.notice_focus)
            .track_scroll(&self.notice_scroll)
            .overflow_y_scroll()
            .max_h(px(if kit::is_low(window, cx) { 64. } else { 92. }))
            .pr(px(14.))
            .text_color(kit::colors(cx).quiet)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let handle = &this.notice_scroll;
                let mut offset = handle.offset();
                let step = px(kit::text_size::scale(cx) * 18.);
                let end = -handle.max_offset().y;
                offset.y = match event.keystroke.key.as_str() {
                    "up" => offset.y + step,
                    "down" => offset.y - step,
                    "pageup" => offset.y + handle.bounds().size.height,
                    "pagedown" => offset.y - handle.bounds().size.height,
                    "home" => px(0.),
                    "end" => end,
                    _ => return,
                }
                .clamp(end, px(0.));
                handle.set_offset(offset);
                cx.stop_propagation();
                window.refresh();
            }))
            .children(
                notice
                    .into_iter()
                    .enumerate()
                    .map(|(i, note)| said(("log-note", i), note).min_w_0()),
            );
        div().flex_none().overflow_hidden().child(
            div()
                .border_1()
                .border_color(
                    if self.notice_focus.is_focused(window) && window.last_input_was_keyboard() {
                        gpui_kit::rgb(kit::palette(cx).ink.0).into()
                    } else {
                        gpui_kit::transparent_black()
                    },
                )
                .child(area)
                .child(kit::scrollbar("log-status-scrollbar", &self.notice_scroll)),
        )
    }
}

fn pick<T: Clone + PartialEq + 'static>(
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
    Some(
        div()
            .min_w_0()
            .max_w_full()
            .child(kit::pick_compact(
                id,
                name,
                choices,
                Some(selected.map_or(0, |i| i + 1)),
                move |index, _, cx| {
                    let value = index
                        .checked_sub(1)
                        .and_then(|index| options.get(index).cloned());
                    let _ = view.update(cx, |this, cx| {
                        apply(&mut this.filter, value);
                        this.refilter(cx);
                    });
                },
            ))
            .into_any_element(),
    )
}

impl Render for LogView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let frame = div()
            .id("logs")
            .test_support()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .gap(px(5.))
            .text_size(kit::points(13.))
            .line_height(kit::points(17.));
        if !self.authorized(cx) {
            return frame;
        }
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
        let notice = self.notices(cx);
        let (shown, newer) = (self.shown_lines, self.new_lines);
        let empty = match reader.state {
            ReadState::Loading => Some(words::LOADING),
            ReadState::Missing => Some(words::MISSING),
            ReadState::Refused => Some(words::REFUSED),
            _ if shown > 0 => None,
            _ if self.filter.searching() => Some(words::NO_MATCH),
            _ if !reader.history.containers.is_empty() => Some(words::NONE_SHOWN),
            _ => Some(words::EMPTY),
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
            .gap(px(4.))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w(px(160.))
                    .items_center()
                    .gap(px(4.))
                    .child(div().flex_1().min_w_0().child(search))
                    .child(kit::action_sized(
                        "copy-logs",
                        words::COPY,
                        Some(words::COPY_LINES.into()),
                        shown > 0,
                        true,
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
                        ("log-copy", words::COPIES, words::ALL_COPIES),
                        copies,
                        self.filter.copy.as_ref(),
                        |copy| words::copy(*copy),
                        |filter, value| filter.copy = value,
                        cx,
                    ))
                    .children(pick(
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
            .child(kit::focus_frame(body, &self.focus, window, cx));
        let bar = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(kit::points(4.))
            .children(
                self.filter
                    .searching()
                    .then(|| said("log-matches", words::matches(shown))),
            )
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
            .children((!notice.is_empty()).then(|| self.notice_area(notice, window, cx)))
            .children((self.filter.searching() || newer > 0).then_some(bar))
            .children(empty.map(|text| said("empty-logs", text).text_color(kit::colors(cx).quiet)))
            .child(body)
    }
}

impl ServicePanel {
    pub(super) fn logs_frame(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let (logs, _) = self.logs.as_ref().expect("showing logs");
        let service = self.service.read(cx);
        let known = service.known(cx);
        let compact = kit::is_low(window, cx);
        let body = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .px(px(12.))
            .pb(px(8.))
            .child(logs.clone());
        if self.beside.is_some() {
            let name = known.as_ref().map_or_else(
                || SharedString::from(crate::model::text::services::PANEL),
                |(service, _)| service.spec.name.clone().into(),
            );
            return self
                .beside_frame(name, cx)
                .child(
                    self.head(
                        known
                            .as_ref()
                            .map(|(service, copies)| (service, copies.as_slice())),
                        compact,
                        !compact,
                        cx,
                    ),
                )
                .child(self.switch_row(cx))
                .child(body)
                .into_any_element();
        }
        div()
            .id("service-panel")
            .test_support()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .pt(px(4.))
            .px(px(8.))
            .child(self.switch_row(cx))
            .child(body)
            .into_any_element()
    }

    pub(super) fn log_switch(&self, cx: &Context<Self>) -> impl IntoElement {
        let panel = cx.weak_entity();
        kit::views_sized(
            "service-views",
            words::VIEWS,
            [words::OVERVIEW, words::LOGS],
            usize::from(self.logs.is_some()),
            kit::text_size::percent(cx) > 100,
            move |index, window, cx| {
                let _ = panel.update(cx, |this, cx| {
                    match (*index, this.logs.is_some()) {
                        (0, true) => this.logs = None,
                        (1, false) => {
                            let service = this.service.read(cx);
                            let Some(read) = service.shown(cx) else {
                                return;
                            };
                            let sources = Sources::new(&read.resource, service.nodes(cx));
                            let logs = cx.new(|cx| {
                                LogView::new(this.place, sources, this.beside.clone(), window, cx)
                            });
                            let observe = cx.subscribe(&logs, |this, _, _: &ServiceMissing, cx| {
                                // The service read supplies the panel's usual missing-service state.
                                let service = this.service.read(cx).service().clone();
                                service.update(cx, |service, cx| service.reload(cx));
                            });
                            this.logs = Some((logs, observe));
                        }
                        _ => return,
                    }
                    cx.notify();
                    window.refresh();
                });
            },
        )
    }
}
