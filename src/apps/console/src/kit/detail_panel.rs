//! Shared surfaces and rows for details beside a workspace.

use gpui_kit::{
    AnyElement, App, ClickEvent, Div, ElementId, InteractiveElement as _, IntoElement,
    ParentElement as _, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
    component::{
        button::{ButtonCustomVariant, ButtonVariants as _},
        tooltip::Tooltip,
    },
    div,
    prelude::FluentBuilder as _,
};

use gpui_kit::{
    Stateful,
    base::{ObservedElement, StyledExt as _},
    component::Sizable as _,
};

use super::{Gap, Icon, Symbol, card, column, kind_color, line, look::hsla, measure, palette};
use crate::model::{
    look::{Kind, Tone},
    palette::Rgb,
};

/// The place occupied by a panel alongside the work.
pub(crate) fn inset_panel(contents: impl IntoElement, full: bool) -> impl IntoElement {
    super::panel_width(div().child(contents), full).when(!full, |panel| panel.pt(measure::LG))
}

/// The frame colour and open corner of an inset panel.
pub(crate) fn detail_surface(inset: bool, in_scrolling_page: bool, cx: &App) -> Div {
    let palette = palette(cx);
    div()
        .size_full()
        .min_h_0()
        .min_w_0()
        .flex()
        .flex_col()
        .bg(hsla(palette.grouped))
        .text_color(hsla(palette.ink))
        .text_size(measure::BODY)
        .when(in_scrolling_page, |panel| panel.h_auto())
        .when(inset, |panel| {
            panel.relative().rounded_tl(measure::FRAME_CORNER).child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded_tl(measure::FRAME_CORNER)
                    .border_t_1()
                    .border_l_1()
                    .border_color(hsla(palette.edge)),
            )
        })
}

/// A heading, a standing and the controls for the panel on one centre line.
pub(crate) fn detail_heading(
    title_id: &'static str,
    name: Option<(Kind, SharedString)>,
    standing: Option<AnyElement>,
    actions: Vec<AnyElement>,
    compact: bool,
    cx: &App,
) -> impl IntoElement {
    let icon = if compact {
        measure::ICON
    } else {
        measure::ICON_LARGE
    };
    line("panel-heading", Gap::Related)
        .test_support()
        .flex_none()
        .px(measure::XL)
        .when(compact, |head| {
            head.py(measure::XS).line_height(measure::ICON_LARGE)
        })
        .when(!compact, |head| {
            head.pt(measure::PANEL_HEAD_TOP)
                .pb(measure::PANEL_HEAD_BOTTOM)
        })
        .child(
            div()
                .id("panel-identity")
                .flex()
                .min_w_0()
                .items_center()
                .gap(if compact { measure::SM } else { measure::MD })
                .flex_1()
                .min_w_0()
                .when_some(name, |head, (kind, name)| {
                    head.child(
                        div()
                            .id("panel-kind")
                            .test_support()
                            .size(icon)
                            .flex_none()
                            .child(
                                Symbol::Kind(kind)
                                    .icon()
                                    .size(icon)
                                    .text_color(kind_color(kind, cx)),
                            ),
                    )
                    .child(
                        div()
                            .id(title_id)
                            .test_support()
                            .role(Role::Heading)
                            .aria_level(2)
                            .aria_label(name.clone())
                            .min_w_0()
                            .truncate()
                            .text_size(if compact {
                                measure::BODY
                            } else {
                                measure::PANEL_TITLE
                            })
                            .font_semibold()
                            .child(name),
                    )
                })
                .children(standing),
        )
        .child(
            div()
                .id("panel-heading-actions")
                .test_support()
                .ml_auto()
                .flex()
                .flex_none()
                .children(actions),
        )
}

pub(crate) fn detail_content(body: AnyElement) -> Div {
    div().px(measure::XL).py(measure::LG).child(body)
}

pub(crate) fn active_tab(title: &'static str) -> Stateful<Div> {
    div()
        .id("active-tab")
        .role(Role::TabPanel)
        .aria_label(title)
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
}

pub(crate) fn detail_log(body: AnyElement, compact: bool) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .px(measure::XL)
        .pt(if compact { measure::SM } else { measure::LG })
        .child(body)
}

pub(crate) fn inset_card(
    id: impl Into<ElementId>,
    beside: bool,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    let light = beside && super::theme::shown(cx) == crate::model::palette::Appearance::Light;
    let inset = measure::MD.to_pixels(measure::rem_size(cx)) - measure::EDGE;
    card::surface(cx)
        .id(id)
        .test_support()
        .when(light, |card| card.bg(hsla(palette(cx).canvas)))
        .min_w_0()
        .flex()
        .flex_col()
        .gap(measure::SM)
        .p(inset)
}

pub(crate) fn detail_choice(title: String, current: String, unavailable: bool, cx: &App) -> Div {
    let theme = palette(cx);
    div()
        .flex()
        .flex_col()
        .gap(measure::XS)
        .px(measure::MD)
        .py(measure::SM)
        .rounded(measure::CONTROL_CORNER)
        .border_1()
        .border_color(gpui_kit::transparent_black())
        .when(unavailable, |choice| {
            choice.opacity(super::system::faded(measure::DISABLED_CONTROL, cx))
        })
        .when(!unavailable, |choice| {
            choice.hover(|style| style.bg(hsla(theme.tile)))
        })
        .child(title)
        .child(super::quiet(current, cx))
}

fn tone_edge(tone: Tone, cx: &App) -> Rgb {
    let palette = palette(cx);
    palette
        .grouped
        .towards(tone.mark(palette), measure::VERSION_EDGE_TINT)
}

/// One entry with its badge, a name and a quiet line, and its actions.
pub(crate) struct VersionRow {
    pub id: ElementId,
    pub badge: &'static str,
    pub name: String,
    /// The visible and exact forms of the timestamp and author.
    pub detail: Option<(String, String)>,
    pub actions: Vec<AnyElement>,
    pub warning: Option<String>,
}

/// A version with one shared card surface. Its health disclosure has a seam.
pub(crate) fn version_card(
    row: VersionRow,
    tone: Option<Tone>,
    footer: Option<AnyElement>,
    cx: &App,
) -> impl IntoElement {
    let palette = palette(cx);
    let badge_color = tone.map_or(palette.selected, |tone| {
        palette
            .grouped
            .towards(tone.mark(palette), measure::VERSION_BADGE_TINT)
    });
    let edge = tone.map_or_else(|| card::edge(cx), |tone| hsla(tone_edge(tone, cx)));
    let name = row.name.clone();
    let inset = |r: gpui_kit::Rems| r.to_pixels(measure::rem_size(cx)) - measure::EDGE;
    let body = div()
        .id("version-summary")
        .flex()
        .min_w_0()
        .items_center()
        .gap(measure::MD)
        .test_support()
        .min_h(inset(measure::ROW) - measure::EDGE)
        .px(inset(measure::MD))
        .py(inset(measure::MD))
        .line_height(measure::LG)
        .child(
            div()
                .id("version-badge")
                .test_support()
                .w(measure::VERSION_BADGE)
                .flex_none()
                .rounded(measure::CONTROL_CORNER)
                .bg(hsla(badge_color))
                .text_color(hsla(if tone.is_some() {
                    palette.ink
                } else {
                    palette.quiet
                }))
                .text_size(measure::HINT)
                .text_center()
                .font_semibold()
                .py(measure::XXS)
                .child(row.badge),
        )
        .child(
            column("version-description", Gap::None)
                .test_support()
                .flex_1()
                .min_w_0()
                .child(super::spoken(
                    "image",
                    name.clone(),
                    div().min_w_0().truncate().child(super::card_title(name)),
                ))
                .children(row.detail.map(|(shown, exact)| {
                    let tip: SharedString = exact.clone().into();
                    div()
                        .id("saved")
                        .role(Role::Label)
                        .aria_label(exact)
                        .min_w_0()
                        .text_size(measure::DETAIL)
                        .truncate()
                        .text_color(hsla(palette.quiet))
                        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                        .child(shown)
                })),
        )
        .child(
            div()
                .id("version-actions")
                .flex()
                .items_center()
                .gap(measure::SM)
                .test_support()
                .ml_auto()
                .flex_none()
                .children(row.actions),
        );
    card::surface(cx)
        .id(row.id)
        .test_support()
        .role(Role::Group)
        .aria_label(row.badge)
        .min_w_0()
        .overflow_hidden()
        .border_color(edge)
        .when_some(tone, |card, tone| {
            card.bg(hsla(
                palette
                    .grouped
                    .towards(tone.mark(palette), measure::VERSION_GROUND_TINT),
            ))
        })
        .child(body)
        .children(row.warning.map(|warning| {
            div()
                .px(inset(measure::MD))
                .pb(inset(measure::MD))
                .child(super::quiet_line("rollback-refused", warning, cx))
        }))
        .children(footer.map(|footer| {
            div()
                .border_t_1()
                .border_color(edge)
                .px(inset(measure::MD))
                .py(measure::SM)
                .child(footer)
        }))
}

/// One selectable program excerpt with its copy control on the same heading.
pub(crate) fn detail_excerpt(
    id: ElementId,
    name: String,
    message: String,
    wrote: bool,
    light: bool,
    labels: (&'static str, &'static str),
    cx: &App,
) -> impl IntoElement {
    let mut header = line("excerpt-heading", Gap::Small)
        .justify_between()
        .child(super::quiet_line("of", name, cx));
    if wrote {
        header = header.child(super::copy_button("copy-error", message.clone(), labels.1));
    }
    inset_card(id, light, cx).child(header).child(if wrote {
        // The text starts under its heading, not one inset further.
        div()
            .mx(-measure::TEXT_AREA_INSET)
            .child(super::SelectableCode {
                id: "words",
                name: labels.0,
                text: message,
            })
            .into_any_element()
    } else {
        super::paragraphs("words", vec![message], cx).into_any_element()
    })
}

/// A usual control on a tinted version card.
pub(crate) fn version_action(
    id: impl Into<ElementId>,
    label: &'static str,
    tone: Tone,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let edge = hsla(tone_edge(tone, cx));
    super::button::button_kind(id, super::ButtonKind::Usual)
        .custom(
            ButtonCustomVariant::new(cx)
                .color(edge)
                .hover(hsla(palette(cx).hover)),
        )
        .outline()
        .bg(gpui_kit::transparent_black())
        .small()
        .label(label)
        .on_click(on_click)
}

/// What an address row says, and what its Copy takes along.
pub(crate) struct DetailAddress {
    pub address: String,
    pub copied: String,
    pub audience: String,
    /// Why it takes no new visitors now.
    pub closed: Option<&'static str>,
    pub quiet: bool,
}

/// A plain address row. Copy keeps its keyboard stop when its icon is hidden.
pub(crate) fn detail_address(
    id: ElementId,
    row: DetailAddress,
    trailing: Option<String>,
    cx: &App,
) -> impl IntoElement {
    let DetailAddress {
        address,
        copied,
        audience,
        closed,
        quiet,
    } = row;
    let shown = address
        .strip_prefix("https://")
        .unwrap_or(&address)
        .to_owned();
    let copy_name = format!("Copy {shown}");
    let icon_color = hsla(if quiet {
        palette(cx).quiet
    } else {
        palette(cx).good
    });
    line(id, Gap::Small)
        .test_support()
        .role(Role::ListItem)
        .min_h(measure::XL)
        .group("detail-address")
        .child(
            Symbol::Kind(Kind::Address)
                .icon()
                .size(measure::ICON)
                .flex_none()
                .text_color(icon_color),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_color(hsla(if quiet {
                    palette(cx).quiet
                } else {
                    palette(cx).ink
                }))
                .child(super::spoken(
                    "address-value",
                    format!("{address}. {audience}"),
                    div().truncate().child(shown),
                ))
                // Below the address, which keeps the width of the row.
                .children(closed.map(|text| super::quiet_line("address-closed", text, cx))),
        )
        .child(
            super::button::button_kind("copy", super::ButtonKind::Quiet)
                .xsmall()
                .icon(Icon::Copy)
                .accessibility_label(copy_name.clone())
                .tooltip(copy_name)
                .flex_none()
                .opacity(measure::HIDDEN)
                .group_hover("detail-address", |style| style.opacity(measure::VISIBLE))
                .focus_visible(|style| style.opacity(measure::VISIBLE))
                .on_click(move |_, _, cx| {
                    super::copy(&copied, cx);
                    super::announce("Copied to the clipboard.", cx);
                }),
        )
        .children(trailing.map(|text| super::quiet_line("address-summary", text, cx)))
}

/// A heading that reveals rows, or the details behind a summary.
pub(crate) fn detail_fold(
    id: &'static str,
    title: String,
    mark: Option<Tone>,
    initially_open: bool,
    content: impl IntoElement,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let open = window.use_keyed_state(id, cx, move |_, _| initially_open);
    let expanded = *open.read(cx);
    let arrow = if expanded {
        Icon::ChevronDown
    } else {
        Icon::ChevronRight
    };
    let arrow_icon = |arrow| {
        gpui_kit::component::Icon::new(arrow)
            .size(measure::ICON)
            .flex_none()
    };
    let head = div().flex().min_w_0().items_center().gap(measure::SM);
    let head = match mark {
        None => head
            .child(arrow_icon(arrow))
            .child(super::card_title(title.clone())),
        Some(tone) => {
            let color = hsla(tone.mark(palette(cx)));
            let mark = match tone {
                Tone::Active => div()
                    .size(measure::ICON_SMALL)
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(measure::ROUND)
                    .border_1()
                    .border_color(color)
                    .child(gpui_kit::component::Icon::new(Icon::Check).size(measure::ICON_SMALL))
                    .into_any_element(),
                _ => div()
                    .size(measure::ICON_SMALL)
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(super::mark::mark(tone, measure::FOLD_MARK))
                    .into_any_element(),
            };
            head.w_full()
                .text_color(color)
                .text_size(measure::DETAIL)
                .child(mark)
                .child(div().min_w_0().flex_1().child(title.clone()))
                .child(arrow_icon(if expanded {
                    Icon::ChevronUp
                } else {
                    Icon::ChevronDown
                }))
        }
    };
    let toggle = super::pressable("toggle", title, head, move |_, _, cx| {
        open.update(cx, |open, cx| {
            *open = !*open;
            cx.notify();
        });
    })
    .expanded(expanded);
    column(id, Gap::Small)
        .test_support()
        .child(toggle)
        .when(expanded, |fold| fold.child(content))
}

pub(crate) enum VariableValue {
    Text(String),
    Code(String),
}

/// The shared row for variables, secrets, and connections. A rule stands
/// between two rows, so the first of a list is not `ruled`.
pub(crate) fn detail_value(
    id: ElementId,
    name: String,
    value: Option<VariableValue>,
    mark: Symbol,
    action: Option<AnyElement>,
    ruled: bool,
    cx: &App,
) -> impl IntoElement {
    let quiet = hsla(palette(cx).quiet);
    let (value, mono) = match value {
        Some(VariableValue::Text(value)) => (Some(value), false),
        Some(VariableValue::Code(value)) => (Some(value), true),
        None => (None, false),
    };
    let spoken = value
        .as_ref()
        .map_or_else(|| name.clone(), |value| format!("{name}. {value}"));
    div()
        .id(id)
        .test_support()
        .role(Role::ListItem)
        .aria_label(spoken)
        .flex()
        .min_w_0()
        .items_center()
        .gap(measure::MD)
        .min_h(measure::BAR_BUTTON)
        .when(ruled, |row| row.border_t_1())
        .border_color(card::edge(cx))
        .child(
            mark.icon()
                .size(measure::ICON)
                .flex_none()
                .text_color(quiet),
        )
        .child(
            div()
                .id("variable-name")
                .test_support()
                .w(measure::VARIABLE_NAME)
                .max_w(gpui_kit::relative(0.38))
                .flex_none()
                .truncate()
                .child(name),
        )
        .child(
            div()
                .id("variable-value")
                .test_support()
                .flex_1()
                .min_w_0()
                .text_color(quiet)
                .when(mono, |value| value.font_family(super::theme::mono(cx)))
                .children(value),
        )
        .children(action)
}

pub(crate) fn detail_section(
    id: &'static str,
    title: &'static str,
    actions: Vec<AnyElement>,
    content: impl IntoElement,
) -> impl IntoElement {
    column(id, Gap::Small)
        .test_support()
        .child(
            line("section-heading", Gap::Small)
                .justify_between()
                .child(super::spoken("title", title, super::card_title(title)))
                .child(
                    line("section-actions", Gap::Small)
                        .ml_auto()
                        .children(actions),
                ),
        )
        .child(content)
}

/// The inset of a boxed list inside the panel.
pub(crate) fn detail_card_list(
    id: &'static str,
    name: &'static str,
    rows: Vec<AnyElement>,
    cx: &App,
) -> impl IntoElement {
    let inset = measure::MD.to_pixels(measure::rem_size(cx)) - measure::EDGE;
    card::surface(cx)
        .id(id)
        .test_support()
        .role(Role::List)
        .aria_label(name)
        .flex()
        .flex_col()
        .min_w_0()
        .gap(measure::MD)
        .p(inset)
        .children(rows)
}
