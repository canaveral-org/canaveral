//! A setting's name, value and optional change, in the order they are read.

use gpui_kit::{
    base::ElementExt as _, div, AnyElement, App, ElementId, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, RenderOnce, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, TestSupportExt as _, Window,
};

use super::{look::hsla, measure, palette, OnSelect};

pub struct SettingRow {
    id: ElementId,
    name: SharedString,
    spoken: SharedString,
    value: AnyElement,
    plain_text: Option<SharedString>,
    note: Option<SharedString>,
    action: Option<(ElementId, &'static str, OnSelect)>,
}

impl SettingRow {
    pub fn new(
        id: impl Into<ElementId>,
        name: impl Into<SharedString>,
        value: impl Into<SharedString>,
    ) -> Self {
        let name = name.into();
        let value = value.into();
        let spoken = if name.is_empty() {
            value.clone()
        } else {
            format!("{name}, {value}").into()
        };
        let mut row = Self::with_value(id, name, value.clone());
        row.spoken = spoken;
        row.plain_text = Some(value);
        row
    }

    /// A value that can be acted on, such as a link to a service.
    pub fn with_value(
        id: impl Into<ElementId>,
        name: impl Into<SharedString>,
        value: impl IntoElement,
    ) -> Self {
        let name = name.into();
        Self {
            id: id.into(),
            spoken: name.clone(),
            name,
            value: value.into_any_element(),
            plain_text: None,
            note: None,
            action: None,
        }
    }

    pub(crate) fn spoken_label(mut self, name: String) -> Self {
        self.spoken = name.into();
        self
    }

    pub fn note(mut self, note: impl Into<SharedString>) -> Self {
        self.note = Some(note.into());
        self
    }

    pub fn action(
        mut self,
        id: impl Into<ElementId>,
        label: &'static str,
        invoke: OnSelect,
    ) -> Self {
        self.action = Some((id.into(), label, invoke));
        self
    }

    fn render(self, ruled: bool, width: Pixels, window: &Window, cx: &App) -> impl IntoElement {
        let palette = palette(cx);
        let edge = hsla(palette.edge);
        let ink = hsla(palette.ink);
        let hover = hsla(palette.hover);
        let rem = measure::rem_size(cx);
        let at = |size: gpui_kit::Rems| size.to_pixels(rem);
        let name_width = if width > at(measure::SETTING_WRAP) {
            at(measure::SETTING_NAME_WIDE)
        } else {
            at(measure::SETTING_NAME)
        };
        let measure_text = |text: &SharedString| {
            let style = window.text_style();
            window
                .text_system()
                .shape_line(
                    text.clone(),
                    at(measure::BODY),
                    &[style.to_run(text.len())],
                    None,
                )
                .width
        };
        let action_width = self
            .action
            .as_ref()
            .map_or(measure::ORIGIN, |(_, label, _)| {
                measure_text(&SharedString::from(*label)) + at(measure::XL)
            });
        let named = !self.name.is_empty();
        let stacked = named
            && (width < at(measure::SETTING_MIN)
                || measure_text(&self.name) > name_width - at(measure::LG)
                || self
                    .plain_text
                    .as_ref()
                    .is_some_and(|text| measure_text(text) > width - name_width - action_width));
        let action = self.action.map(|(id, label, invoke)| {
            let surface = div()
                .text_size(measure::BODY)
                .text_color(hsla(palette.quiet))
                .line_height(measure::SETTING_LINE)
                .flex()
                .items_center()
                .h(measure::SETTING_LINE)
                .border_1()
                .border_color(gpui_kit::transparent_black())
                .px(measure::SM)
                .rounded(measure::CONTROL_CORNER)
                .hover(move |this| this.bg(hover).text_color(ink))
                .child(div().id("setting-action-text").test_support().child(label));
            div().flex_none().child(super::pressable(
                id,
                format!("{label} {}", self.name),
                surface,
                move |_, window, cx| invoke(window, cx),
            ))
        });

        div()
            .id(self.id)
            .test_support()
            .role(Role::Row)
            .aria_label(self.spoken)
            .relative()
            .flex()
            .flex_wrap()
            .items_start()
            .gap_y(measure::XS)
            .min_h(measure::BAR)
            .py(measure::MD)
            .text_size(measure::BODY)
            .line_height(measure::SETTING_LINE)
            .text_color(ink)
            .children(ruled.then(|| {
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top_0()
                    .h(measure::EDGE)
                    .bg(edge)
            }))
            .children(named.then(|| {
                div()
                    .id("setting-name")
                    .test_support()
                    .flex_none()
                    .min_w_0()
                    .w(if stacked { width } else { name_width })
                    .max_w_full()
                    .pr(measure::LG)
                    .child(self.name)
            }))
            .child(
                div()
                    .flex()
                    .flex_grow(1.)
                    .flex_basis(if stacked || !named {
                        width
                    } else {
                        width - name_width
                    })
                    .max_w_full()
                    .min_w_0()
                    .items_start()
                    .gap(measure::SM)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(div().id("setting-value").test_support().child(self.value))
                            .children(self.note.map(|note| {
                                div()
                                    .text_size(measure::DETAIL)
                                    .line_height(measure::SETTING_NOTE_LINE)
                                    .text_color(hsla(palette.quiet))
                                    .child(note)
                            })),
                    )
                    .children(action),
            )
    }
}

/// A list of settings with a rule between rows and no rule around the list.
pub fn setting_rows(
    id: impl Into<ElementId>,
    name: impl Into<SharedString>,
    rows: Vec<SettingRow>,
    _: &App,
) -> impl IntoElement {
    SettingRows {
        id: id.into(),
        name: name.into(),
        rows,
    }
}

#[derive(IntoElement)]
struct SettingRows {
    id: ElementId,
    name: SharedString,
    rows: Vec<SettingRow>,
}

impl RenderOnce for SettingRows {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let initial = window
            .viewport_size()
            .width
            .min(measure::SETTING_ROWS.to_pixels(window.rem_size()));
        let measured = window.use_keyed_state(self.id.clone(), cx, move |_, _| initial);
        let width = *measured.read(cx);
        div()
            .id(self.id)
            .test_support()
            .role(Role::Table)
            .aria_label(self.name)
            .flex()
            .flex_col()
            .w_full()
            .max_w(measure::SETTING_ROWS)
            .children(
                self.rows
                    .into_iter()
                    .enumerate()
                    .map(|(index, row)| row.render(index > 0, width, window, cx)),
            )
            .on_prepaint(move |bounds, window, cx| {
                if bounds.size.width != *measured.read(cx) {
                    window.defer(cx, move |window, cx| {
                        measured.update(cx, |width, _| *width = bounds.size.width);
                        window.refresh();
                    });
                }
            })
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use gpui_kit::{
        px, size, test::TestWindowExt as _, AppContext as _, Context, Render, TestAppContext,
        VisualTestContext, Window,
    };

    use super::*;

    struct Example;

    impl Render for Example {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            crate::kit::detail_panel::detail_content(
                setting_rows(
                    "example",
                    "Settings",
                    vec![SettingRow::new("disk", "Disk space", "40 GB")
                        .note("Available to every copy.")
                        .action("change-disk", "Change", Rc::new(|_, _| {}))],
                    cx,
                )
                .into_any_element(),
            )
        }
    }

    #[gpui_kit::test]
    async fn a_setting_shares_a_baseline_and_wraps_under_its_name(cx: &mut TestAppContext) {
        let (window, _) = cx
            .update(|cx| {
                crate::kit::init(cx);
                gpui_kit::open_window(crate::window_options(), cx, |_, cx| cx.new(|_| Example))
            })
            .await
            .unwrap();
        let visual = VisualTestContext::from_window(window, cx);
        for percent in [100, 200] {
            cx.update(|cx| crate::kit::text_size::set(percent, cx));
            let scale = f32::from(percent) / 100.;
            for (width, offset) in [
                (1000., 200.),
                (529., 200.),
                (528., 120.),
                (328., 120.),
                (327., 0.),
            ] {
                visual.simulate_resize(size(px(width * scale), px(480. * scale)));
                cx.update_window(window, |_, window, cx| window.render_frame(cx))
                    .unwrap();
                cx.run_until_parked();
                cx.update_window(window, |_, window, cx| {
                    window.render_frame(cx);
                    let row = window.find("disk").bounds();
                    let name = window.find("setting-name").bounds();
                    let value = window.find("setting-value").bounds();
                    let change = window.find("setting-action-text").bounds();
                    assert_eq!(name.left(), row.left());
                    // The three boxes use the same font and line height, so
                    // matching top edges with equal heights means equal baselines.
                    assert_eq!(value.top(), change.top());
                    assert_eq!(name.size.height, value.size.height);
                    assert_eq!(value.size.height, change.size.height);
                    assert_eq!(row.size.width, px((width - 48.).min(720.) * scale));
                    if offset > 0. {
                        assert_eq!(name.top(), value.top());
                        assert_eq!(value.left() - name.left(), px(offset * scale));
                    } else {
                        assert_eq!(name.left(), value.left());
                        assert!(name.bottom() <= value.top());
                    }
                    assert!(change.right() <= row.right());
                })
                .unwrap();
            }
        }
    }
}
