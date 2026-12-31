//! Viewports and the way focus and gestures move them.

use super::{in_points, measure};
use gpui_kit::{
    AnyElement, App, Bounds, Div, ElementId, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, RenderOnce, ScrollHandle, StatefulInteractiveElement as _,
    Styled as _, TestSupportExt as _, Window,
    base::{InteractiveElementExt as _, ScrollBounce},
    canvas,
    component::{
        ActiveTheme as _,
        scroll::{ScrollableElement, Scrollbar, ScrollbarHandle, ScrollbarMode},
    },
    div,
    prelude::FluentBuilder as _,
};

/// Makes `area` scroll when there is no room for all of it, and brings the
/// control that the keyboard moves to into view. `id` keeps the place in one
/// screen apart from the place in another.
pub fn scrolling(id: impl Into<ElementId>, area: Div) -> impl IntoElement {
    Scrolling {
        id: id.into(),
        children: vec![area.flex_none().min_h_full().into_any_element()],
        header: None,
    }
}

/// A bar that scrolls away to make room for a full page.
pub fn scrolling_page(
    id: impl Into<ElementId>,
    bar: Option<AnyElement>,
    page: impl IntoElement,
    page_has_focus: bool,
) -> impl IntoElement {
    let header = PageHeader {
        present: bar.is_some(),
        page_has_focus,
    };
    Scrolling {
        id: id.into(),
        children: vec![
            div().flex_none().children(bar).into_any_element(),
            div().flex_none().h_full().child(page).into_any_element(),
        ],
        header: Some(header),
    }
}

#[derive(Clone, Debug, PartialEq, gpui_kit::Action)]
#[action(namespace = console, no_json)]
pub(crate) struct RevealBounds(pub(crate) Bounds<Pixels>);

#[derive(IntoElement)]
struct Scrolling {
    id: ElementId,
    children: Vec<AnyElement>,
    header: Option<PageHeader>,
}

struct PageHeader {
    present: bool,
    page_has_focus: bool,
}

impl RenderOnce for Scrolling {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let handle = window
            .use_keyed_state(self.id.clone(), cx, |_, _| ScrollHandle::new())
            .read(cx)
            .clone();
        let scroll = handle.clone();
        let measure_header = self.header.map(|header| {
            let previous = window.use_keyed_state("page-header-height", cx, |_, _| None);
            let scroll = handle.clone();
            canvas(
                |_, _, _| (),
                move |_, (), window, cx| {
                    let height = if header.present {
                        scroll
                            .bounds_for_item(0)
                            .map_or(measure::ORIGIN, |bounds| bounds.size.height)
                    } else {
                        measure::ORIGIN
                    };
                    let before = *previous.read(cx);
                    if before == Some(height) {
                        return;
                    }
                    let previous = previous.clone();
                    let scroll = scroll.clone();
                    window.defer(cx, move |window, cx| {
                        previous.update(cx, |previous, _| *previous = Some(height));
                        if before.is_some_and(|before| height > before) && header.page_has_focus {
                            scroll.scroll_to_top_of_item(1);
                            window.refresh();
                        }
                    });
                },
            )
            .absolute()
            .inset_0()
        });
        let area = div()
            .id(self.id.clone())
            .flex()
            .flex_col()
            .size_full()
            .overflow_y_scroll()
            .lock_scroll_axis()
            .track_scroll(&handle)
            .children(self.children);
        div()
            .id("scroll-area")
            // The tests compare the place of the focus with this.
            .test_support()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .relative()
            .on_action(move |reveal: &RevealBounds, window, cx| {
                let viewport = scroll.bounds();
                let mut offset = scroll.offset();
                let shift = if reveal.0.top() < viewport.top() {
                    viewport.top() - reveal.0.top()
                } else {
                    (viewport.bottom() - reveal.0.bottom()).min(measure::ORIGIN)
                };
                offset.y = (offset.y + shift).clamp(-scroll.max_offset().y, measure::ORIGIN);
                scroll.set_offset(offset);
                window.refresh();
                cx.stop_propagation();
            })
            .child(gpui_kit::base::ScrollBounce::new(
                (self.id, "bounce"),
                &handle,
                area,
            ))
            .vertical_scrollbar(&handle)
            .children(measure_header)
    }
}

/// An index beside a scrollable settings page. In a narrow window the same
/// controls sit above the sections, in one menu when the window is also short.
pub(crate) fn indexed_sections(
    name: &'static str,
    sections: Vec<(&'static str, AnyElement)>,
    scroll: &ScrollHandle,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let narrow = in_points(window.viewport_size().width, cx) < measure::INDEX_WINDOW;
    let last = sections.len().saturating_sub(1);
    let adjusted = usize::from(narrow);
    let extent = scroll.max_offset().y;
    let current = if extent > measure::ORIGIN && -scroll.offset().y + measure::EDGE >= extent {
        last
    } else {
        scroll.top_item().saturating_sub(adjusted).min(last)
    };
    let index = if narrow && super::is_low(window, cx) {
        let scroll = scroll.clone();
        let options = sections
            .iter()
            .map(|(label, _)| super::Pick {
                label: (*label).into(),
                refused: None,
            })
            .collect();
        super::menu::pick_on_edge(
            "settings-index",
            name,
            options,
            Some(current),
            move |index, window, _| {
                scroll.scroll_to_top_of_item(index + adjusted);
                window.refresh();
            },
        )
        .into_any_element()
    } else {
        let buttons = sections
            .iter()
            .enumerate()
            .map(|(index, (label, _))| {
                let scroll = scroll.clone();
                let id = ElementId::Name(format!("settings-section-{index}").into());
                let scroll_index = index + adjusted;
                super::panel_navigation::index_link(
                    id,
                    label,
                    index == current,
                    move |window, _| {
                        scroll.scroll_to_top_of_item(scroll_index);
                        window.refresh();
                    },
                    cx,
                )
            })
            .collect::<Vec<_>>();
        super::panel_navigation::index_links(name)
            .flex_none()
            .items_start()
            .gap(measure::XS)
            // The words of a link stand on the edge, its ground around them.
            .ml(-measure::SM)
            .when(narrow, |index| index.flex_wrap())
            .when(!narrow, |index| {
                index.flex_col().w(measure::INDEX_WIDTH).mr(measure::SM)
            })
            .children(buttons)
            .into_any_element()
    };
    let (above, beside) = if narrow {
        (Some(index), None)
    } else {
        (None, Some(index))
    };
    div()
        .flex()
        .min_h_0()
        .flex_1()
        .gap(measure::LG)
        .pt(measure::LG)
        .px(measure::LG)
        .children(beside)
        .child(
            div()
                .id("scroll-area")
                .test_support()
                .track_scroll(scroll)
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .gap(measure::XL)
                .pr(measure::LG)
                .pb(measure::LG)
                // Room for the ground of the index, which this area would cut.
                .when(narrow, |area| {
                    area.ml(-measure::PICK_INSET).pl(measure::PICK_INSET)
                })
                .overflow_y_scroll()
                .children(above)
                .children(sections.into_iter().map(|(_, section)| section))
                .vertical_scrollbar(scroll),
        )
}

/// Gives a scrollable surface with its own offset a visible vertical thumb.
pub(crate) fn scrollbar(
    id: &'static str,
    handle: &(impl ScrollbarHandle + Clone),
) -> impl IntoElement {
    Scrollbar::vertical(handle)
        .id(id)
        .mode(ScrollbarMode::Always)
        // It lies on surfaces of more than one color.
        .styles(|styles| styles.track(|track| track.bg(gpui_kit::transparent_black())))
}

/// Shows around `view` that the keyboard works in it. This is for one that
/// draws what is in it by itself, where nothing may be selected yet.
pub(crate) fn focus_frame(
    view: impl IntoElement,
    focus: &FocusHandle,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let shown = focus.is_focused(window) && window.last_input_was_keyboard();
    let edge = if shown {
        cx.theme().ring
    } else {
        gpui_kit::transparent_black()
    };
    div()
        .relative()
        .size_full()
        .child(view)
        .child(div().absolute().inset_0().border_1().border_color(edge))
}

/// Scrolls `area` after this frame so that what was drawn at `parts` is in view,
/// or at the top of it with `first`.
pub fn scroll_to(
    area: &ScrollHandle,
    parts: Vec<Bounds<Pixels>>,
    first: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(bounds) = parts.into_iter().reduce(|a, b| a.union(&b)) else {
        return;
    };
    let top = bounds.top() - area.offset().y;
    let bottom = bounds.bottom() - area.offset().y;
    let area = area.clone();
    window.defer(cx, move |window, _| {
        let seen = area.bounds();
        let mut offset = area.offset();
        let y = if first || top + offset.y < seen.top() {
            seen.top() - top
        } else {
            offset.y
        };
        // The end counts most where not all of it fits: a field is below its
        // name and what is wrong with it.
        let y = y.min(seen.bottom() - bottom);
        let y = y.clamp(-area.max_offset().y, measure::ORIGIN);
        if offset.y != y {
            offset.y = y;
            area.set_offset(offset);
            window.refresh();
        }
    });
}

/// Routes an entire trackpad gesture to the indexed viewport where it starts.
pub fn indexed_scroll(area: impl ScrollableElement, handle: &ScrollHandle) -> ScrollBounce {
    scrolling_gestures(
        "indexed-scroll-gestures",
        handle,
        area.vertical_scrollbar(handle),
    )
}

pub(crate) fn scrolling_gestures(
    id: impl Into<ElementId>,
    handle: &(impl ScrollbarHandle + Clone),
    area: impl IntoElement,
) -> ScrollBounce {
    ScrollBounce::new(id, handle, area)
}
