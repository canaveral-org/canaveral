//! A setting's name, value and optional change, in the order they are read.

use gpui_kit::{
    AnyElement, App, ElementId, InteractiveElement as _, IntoElement, Length, ParentElement as _,
    Pixels, RenderOnce, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window, base::ElementExt as _, div,
};

use super::{OnSelect, look::hsla, measure, palette};

pub struct SettingRow {
    id: ElementId,
    name: SharedString,
    spoken: SharedString,
    value: AnyElement,
    plain_text: Option<SharedString>,
    note: Option<SharedString>,
    action: Option<(ElementId, &'static str, OnSelect)>,
    other_actions: Vec<super::RowAction>,
    below: Option<AnyElement>,
}

/// The least width of a name and of what stands beside it. What does not fit in
/// the row together goes below its name.
struct Columns {
    name: Length,
    value: Length,
}

impl Columns {
    fn on_page() -> Self {
        Self {
            name: measure::SETTING_NAME_WIDE.into(),
            value: measure::SETTING_CONTENT.into(),
        }
    }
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
            other_actions: Vec::new(),
            below: None,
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

    /// The less frequent actions for this setting, in one menu.
    pub fn other_actions(mut self, actions: Vec<super::RowAction>) -> Self {
        self.other_actions = actions;
        self
    }

    /// More about this setting below its value and any controls.
    pub fn below(mut self, content: impl IntoElement) -> Self {
        self.below = Some(content.into_any_element());
        self
    }

    /// The columns in a panel as wide as this, which has less room for names.
    fn columns_in_panel(&self, width: Pixels, window: &Window, cx: &App) -> Columns {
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
        Columns {
            name: if stacked { width } else { name_width }.into(),
            value: if stacked || !named {
                width
            } else {
                width - name_width
            }
            .into(),
        }
    }

    fn render(self, ruled: bool, columns: Columns, cx: &App) -> impl IntoElement {
        let palette = palette(cx);
        let edge = hsla(palette.edge);
        let ink = hsla(palette.ink);
        let hover = hsla(palette.hover);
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
        let menu = (!self.other_actions.is_empty()).then(|| {
            let id = ElementId::Name(format!("actions-{}", self.id).into());
            let label = crate::model::text::row_actions(&self.name);
            // Beside the first line, although the button is higher than it.
            div()
                .flex()
                .flex_none()
                .items_center()
                .h(measure::SETTING_LINE)
                .child(super::menu::row_actions(id, label, self.other_actions))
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
            .children((!self.name.is_empty()).then(|| {
                div()
                    .id("setting-name")
                    .test_support()
                    .flex_none()
                    .min_w_0()
                    .w(columns.name)
                    .max_w_full()
                    .pr(measure::LG)
                    .child(self.name)
            }))
            .child(
                div()
                    .flex()
                    .flex_grow(1.)
                    .flex_basis(columns.value)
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
                                    .id("setting-note")
                                    .test_support()
                                    .role(Role::Label)
                                    .aria_label(note.clone())
                                    .text_size(measure::DETAIL)
                                    .line_height(measure::SETTING_NOTE_LINE)
                                    .text_color(hsla(palette.quiet))
                                    .child(note)
                            })),
                    )
                    .children(action)
                    .children(menu),
            )
            .children(
                self.below
                    .map(|below| div().flex_none().w_full().pt(measure::LG).child(below)),
            )
    }
}

/// A list of settings with a rule between rows and no rule around the list.
pub fn setting_rows(
    id: impl Into<ElementId>,
    name: impl Into<SharedString>,
    rows: Vec<SettingRow>,
    _: &App,
) -> SettingRows {
    SettingRows {
        id: id.into(),
        name: name.into(),
        rows,
        in_panel: false,
    }
}

#[derive(IntoElement)]
pub struct SettingRows {
    id: ElementId,
    name: SharedString,
    rows: Vec<SettingRow>,
    in_panel: bool,
}

impl SettingRows {
    /// Keeps a name and its value on one line in the narrow width of a panel.
    pub fn in_panel(self) -> Self {
        Self {
            in_panel: true,
            ..self
        }
    }
}

impl RenderOnce for SettingRows {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let measured = self.in_panel.then(|| {
            let initial = window
                .viewport_size()
                .width
                .min(measure::SETTING_ROWS.to_pixels(window.rem_size()));
            window.use_keyed_state(self.id.clone(), cx, move |_, _| initial)
        });
        let width = measured.as_ref().map(|measured| *measured.read(cx));
        let rows = self.rows.into_iter().enumerate().map(|(index, row)| {
            let columns = width.map_or_else(Columns::on_page, |width| {
                row.columns_in_panel(width, window, cx)
            });
            row.render(index > 0, columns, cx)
        });
        let list = div()
            .id(self.id)
            .test_support()
            .role(Role::Table)
            .aria_label(self.name)
            .flex()
            .flex_col()
            .w_full()
            .max_w(measure::SETTING_ROWS)
            .children(rows);
        match measured {
            None => list.into_any_element(),
            Some(measured) => list
                .on_prepaint(move |bounds, window, cx| {
                    if bounds.size.width != *measured.read(cx) {
                        window.defer(cx, move |window, cx| {
                            measured.update(cx, |width, _| *width = bounds.size.width);
                            window.refresh();
                        });
                    }
                })
                .into_any_element(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use gpui_kit::{
        AppContext as _, Context, Render, TestAppContext, VisualTestContext, Window, px, size,
        test::TestWindowExt as _,
    };

    use super::*;

    struct Example {
        in_panel: bool,
    }

    impl Render for Example {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let rows = setting_rows(
                "example",
                "Settings",
                vec![
                    SettingRow::new("disk", "Disk space", "40 GB")
                        .note("Available to every copy.")
                        .action("change-disk", "Change", Rc::new(|_, _| {})),
                ],
                cx,
            );
            if self.in_panel {
                crate::kit::detail_panel::detail_content(rows.in_panel().into_any_element())
                    .into_any_element()
            } else {
                crate::kit::inset(rows).into_any_element()
            }
        }
    }

    #[gpui_kit::test]
    async fn a_setting_on_a_page_shares_a_baseline_and_wraps_under_its_name(
        cx: &mut TestAppContext,
    ) {
        let widths = [(1000., 200.), (528., 200.), (527., 0.)];
        a_setting_fits(false, &widths, cx).await;
    }

    #[gpui_kit::test]
    async fn a_setting_in_a_panel_shares_a_baseline_and_wraps_under_its_name(
        cx: &mut TestAppContext,
    ) {
        let widths = [
            (1000., 200.),
            (529., 200.),
            (528., 120.),
            (328., 120.),
            (327., 0.),
        ];
        a_setting_fits(true, &widths, cx).await;
    }

    /// Draws the row at each width, where the value stands this far from the
    /// name, or below it at none.
    async fn a_setting_fits(in_panel: bool, widths: &[(f32, f32)], cx: &mut TestAppContext) {
        let (window, _) = cx
            .update(|cx| {
                crate::kit::init(cx);
                gpui_kit::open_window(crate::window_options(), cx, move |_, cx| {
                    cx.new(move |_| Example { in_panel })
                })
            })
            .await
            .unwrap();
        let visual = VisualTestContext::from_window(window, cx);
        for percent in [100, 200] {
            cx.update(|cx| crate::kit::text_size::set(percent, cx));
            let scale = f32::from(percent) / 100.;
            for &(width, offset) in widths {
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
