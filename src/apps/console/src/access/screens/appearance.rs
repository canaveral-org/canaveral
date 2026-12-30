//! The appearance of this Console, with a place to try colours before keeping them.

use crate::kit::{ButtonKind, ButtonState};
use gpui_kit::{
    div, rgb, App, AppContext as _, Context, Div, ElementId, Entity, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, Role, ScrollHandle,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
};

use crate::{
    kit::{
        self, points,
        theme::{self, Said},
        Field,
    },
    model::{
        look::Tone,
        palette::{Appearance, Palette},
        text::{appearance as words, CANCEL, TRY_AGAIN},
        themes::{BuiltIn, Choice, Mode, Theme, ThemeError},
    },
};

#[derive(Default)]
pub struct AppearanceScreen;

impl AppearanceScreen {
    fn open(&mut self, edit: Edit, window: &mut Window, cx: &mut Context<Self>) {
        let title = match edit {
            Edit::New => words::ADD,
            Edit::Existing(_) => words::EDIT_TITLE,
            Edit::Import => words::IMPORT,
        };
        let editor = cx.new(|cx| Editor::new(edit, window, cx));
        let weak = editor.downgrade();
        let scroll = editor.read(cx).scroll.clone();
        let first = editor.read(cx).fields[0].clone();
        kit::open_dialog_with_footer(
            title,
            editor.into(),
            |_| true,
            move |_| {
                weak.upgrade().map(|editor| {
                    let save =
                        move |_: &gpui_kit::ClickEvent, window: &mut Window, cx: &mut App| {
                            editor.update(cx, |editor, cx| editor.save(window, cx));
                        };
                    kit::row(
                        "theme-form-actions",
                        vec![
                            kit::button_of(
                                "cancel-theme",
                                CANCEL,
                                ButtonKind::Usual,
                                ButtonState::Ready,
                                |_, window, cx| kit::close_dialog(window, cx),
                            )
                            .into_any_element(),
                            kit::button_of(
                                "save-theme",
                                words::SAVE,
                                ButtonKind::Main,
                                ButtonState::Ready,
                                save,
                            )
                            .into_any_element(),
                        ],
                    )
                    .into_any_element()
                })
            },
            Some(scroll),
            window,
            cx,
        );
        first.focus(window, cx);
        cx.notify();
    }

    fn offered(&self, appearance: Appearance, cx: &Context<Self>) -> impl IntoElement {
        let themes = theme::choices(cx);
        let chosen = themes.choice(appearance);
        let choices = BuiltIn::ALL
            .into_iter()
            .map(|built_in| (Choice::BuiltIn(built_in), built_in.theme()))
            .chain(
                themes
                    .own()
                    .iter()
                    .cloned()
                    .enumerate()
                    .map(|(index, theme)| (Choice::Own(index), theme)),
            );
        let cards = choices
            .filter(|(_, item)| item.appearance() == appearance)
            .map(|(choice, item)| {
                let id = match choice {
                    Choice::BuiltIn(built_in) => ElementId::from(built_in.key()),
                    Choice::Own(index) => ElementId::from(("theme", index)),
                };
                let name = item.name().to_owned();
                let palette = theme::derive(&item, kit::system::contrast(cx)).palette;
                let selected = choice == chosen;
                let current = kit::palette(cx);
                let surface = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .w(points(150.))
                    .max_w_full()
                    .p_2()
                    .rounded_lg()
                    .border_1()
                    .border_color(rgb(if selected {
                        current.focus
                    } else {
                        current.control_edge
                    }
                    .0))
                    .bg(rgb(if selected {
                        current.selected
                    } else {
                        current.raised
                    }
                    .0))
                    .child(swatch(&palette))
                    .child(div().child(name.clone()));
                kit::pressable(
                    id,
                    name.clone(),
                    surface,
                    cx.listener(move |_, _, _, cx| {
                        let (item, name) = (item.clone(), name.clone());
                        theme::change(cx, move |themes| {
                            if themes.select_theme(choice, &item) {
                                Said::Heard(words::chosen(&name))
                            } else {
                                Said::Shown(words::ALREADY_GONE)
                            }
                        });
                        cx.notify();
                    }),
                )
                .chosen(selected)
            })
            .collect::<Vec<_>>();
        let heading = words::theme_heading(appearance);
        kit::wide_section(
            heading,
            heading,
            div().flex().flex_wrap().gap_3().children(cards),
            cx,
        )
    }

    fn own(&self, cx: &Context<Self>) -> impl IntoElement {
        let actions = kit::row(
            "theme-actions",
            vec![
                kit::button_of(
                    "make-theme",
                    words::ADD,
                    ButtonKind::Usual,
                    ButtonState::Ready,
                    cx.listener(|this, _, window, cx| {
                        this.open(Edit::New, window, cx);
                    }),
                )
                .into_any_element(),
                kit::button_of(
                    "import-theme",
                    words::IMPORT,
                    ButtonKind::Usual,
                    ButtonState::Ready,
                    cx.listener(|this, _, window, cx| {
                        this.open(Edit::Import, window, cx);
                    }),
                )
                .into_any_element(),
                kit::button_of(
                    "copy-shown-theme",
                    words::COPY,
                    ButtonKind::Usual,
                    ButtonState::Ready,
                    |_, _, cx| {
                        copy(&theme::choices(cx).chosen(theme::shown(cx)), cx);
                    },
                )
                .into_any_element(),
            ],
        );
        let rows = theme::choices(cx)
            .own()
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let copied = item.clone();
                let name = item.name().to_owned();
                let (edited, deleted) = (item.clone(), item.clone());
                let mut row = vec![div().child(name.clone()).into_any_element()];
                row.push(
                    kit::button_of(
                        ("edit-theme", index),
                        words::EDIT,
                        ButtonKind::Usual,
                        ButtonState::Ready,
                        cx.listener(move |this, _, window, cx| {
                            this.open(Edit::Existing(edited.clone()), window, cx)
                        }),
                    )
                    .named(words::for_theme(words::EDIT, &name))
                    .into_any_element(),
                );
                row.push(
                    kit::button_of(
                        ("copy-theme", index),
                        words::COPY_ONE,
                        ButtonKind::Usual,
                        ButtonState::Ready,
                        move |_, _, cx| copy(&copied, cx),
                    )
                    .named(words::for_theme(words::COPY_ONE, &name))
                    .into_any_element(),
                );
                row.push(
                    kit::button_of(
                        ("delete-theme", index),
                        words::DELETE,
                        ButtonKind::Usual,
                        ButtonState::Ready,
                        cx.listener(move |_, _, window, cx| {
                            open_delete(&deleted, &cx.entity(), window, cx)
                        }),
                    )
                    .named(words::for_theme(words::DELETE, &name))
                    .into_any_element(),
                );
                kit::row(("own-theme", index), row)
            })
            .collect::<Vec<_>>();
        kit::wide_section(
            "own-themes",
            words::OWN,
            div()
                .flex()
                .flex_col()
                .gap_3()
                .child(kit::quiet(words::INTRO, cx))
                .child(actions)
                .children(rows),
            cx,
        )
    }
}

impl Render for AppearanceScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let labels = Mode::ALL.map(words::mode);
        let chosen = theme::choices(cx).mode;
        let display = Mode::ALL
            .into_iter()
            .zip(labels)
            .map(|(mode, label)| {
                let palette = kit::palette(cx);
                let surface = div()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(if mode == chosen {
                        palette.focus
                    } else {
                        palette.control_edge
                    }
                    .0))
                    .bg(rgb(if mode == chosen {
                        palette.selected
                    } else {
                        palette.raised
                    }
                    .0))
                    .child(label);
                kit::pressable(
                    mode.key(),
                    label,
                    surface,
                    cx.listener(move |_, _, _, cx| {
                        theme::change(cx, move |themes| {
                            themes.mode = mode;
                            Said::Heard(words::chosen(label))
                        });
                        cx.notify();
                    }),
                )
                .chosen(mode == chosen)
            })
            .collect::<Vec<_>>();
        div()
            .flex()
            .flex_col()
            .gap_6()
            .max_w(points(1024.))
            .child(
                div()
                    .id("appearance-title")
                    .role(gpui_kit::Role::Heading)
                    .aria_level(2)
                    .aria_label(words::TITLE)
                    .text_xl()
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .child(words::TITLE),
            )
            .children(theme::unsaved(cx).then(|| {
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(message("appearance-unsaved", words::WRITE_FAILED, cx))
                    .child(kit::button_of(
                        "save-appearance-again",
                        TRY_AGAIN,
                        ButtonKind::Usual,
                        ButtonState::Ready,
                        cx.listener(|_, _, _, cx| {
                            theme::save_again(cx);
                            cx.notify();
                        }),
                    ))
            }))
            .children(theme::notice(cx).map(|notice| {
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(message("appearance-notice", &notice, cx))
                    .child(kit::button_of(
                        "dismiss-appearance-notice",
                        words::DISMISS,
                        ButtonKind::Usual,
                        ButtonState::Ready,
                        cx.listener(|_, _, _, cx| {
                            theme::dismiss_notice(cx);
                            cx.notify();
                        }),
                    ))
            }))
            .child(kit::wide_section(
                "light-dark",
                words::LIGHT_AND_DARK,
                div().flex().flex_wrap().gap_2().children(display),
                cx,
            ))
            .child(self.offered(Appearance::Light, cx))
            .child(self.offered(Appearance::Dark, cx))
            .child(self.own(cx))
    }
}

fn swatch(palette: &Palette) -> Div {
    div()
        .flex()
        .items_end()
        .gap_2()
        .h(points(49.))
        .p_2()
        .rounded_md()
        .bg(rgb(palette.canvas.0))
        .border_1()
        .border_color(rgb(palette.edge.0))
        .child(
            div()
                .flex_1()
                .h_full()
                .rounded_sm()
                .bg(rgb(palette.raised.0))
                .border_1()
                .border_color(rgb(palette.edge.0))
                .child(
                    div()
                        .m_2()
                        .w_5()
                        .h(gpui_kit::px(2.))
                        .rounded_full()
                        .bg(rgb(palette.ink.0)),
                ),
        )
        .child(div().w_5().h_3().rounded_sm().bg(rgb(palette.action.0)))
}

/// A block of the preview: its name, and its state with the mark of it.
fn block((name, state): (&'static str, &'static str), tone: Option<Tone>, p: &Palette) -> Div {
    let ink = match tone {
        Some(Tone::Danger) => p.danger,
        _ => p.quiet,
    };
    let mark = tone.map_or(p.change, |tone| tone.mark(p));
    let block = div()
        .flex()
        .flex_col()
        .gap_1()
        .p_3()
        .rounded_md()
        .bg(rgb(p.raised.0))
        .border_1()
        .border_color(rgb(tone.map_or(p.change, |_| p.edge).0))
        .child(div().font_weight(FontWeight::SEMIBOLD).child(name))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_size(points(12.5))
                .text_color(rgb(ink.0))
                .child(kit::mark::mark_in(
                    tone.unwrap_or(Tone::Active),
                    8.,
                    rgb(mark.0).into(),
                ))
                .child(state),
        );
    match tone {
        Some(_) => block,
        None => block.border_dashed(),
    }
}

/// A piece of a project in the colours of `item`: what does well, what is in
/// trouble, what waits, and the main button.
fn preview(item: &Theme, cx: &App) -> impl IntoElement {
    let derived = theme::derive(item, kit::system::contrast(cx));
    let p = derived.palette;
    let sample = div()
        .id("theme-sample")
        .test_support()
        .role(Role::Image)
        .aria_label(words::SAMPLE)
        .flex()
        .flex_wrap()
        .items_center()
        .gap_3()
        .p_3()
        .rounded_md()
        .bg(rgb(p.canvas.0))
        .text_color(rgb(p.ink.0))
        .child(block(words::SAMPLE_WELL, Some(Tone::Active), &p))
        .child(block(words::SAMPLE_TROUBLE, Some(Tone::Danger), &p))
        .child(block(words::SAMPLE_WAITING, None, &p))
        .child(
            div()
                .px_3()
                .py_2()
                .rounded_md()
                .bg(rgb(p.action.0))
                .text_color(rgb(p.action_ink.0))
                .child(words::SAMPLE_ACTION),
        );
    kit::wide_section(
        "theme-preview",
        words::PREVIEW,
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(sample)
            .children(derived.adjusted.then(|| {
                div()
                    .child(kit::quiet(words::MOVED, cx))
                    .child(kit::announcement("colours-adjusted", words::MOVED))
            })),
        cx,
    )
}

#[derive(Clone)]
enum Edit {
    New,
    Existing(Theme),
    Import,
}

struct Editor {
    edit: Edit,
    fields: Vec<Field>,
    scroll: ScrollHandle,
    tried: bool,
}

impl Editor {
    fn new(edit: Edit, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let fields = if matches!(edit, Edit::Import) {
            vec![Field::multiline(
                "theme-text",
                words::THEME_TEXT,
                window,
                cx,
            )]
        } else {
            let theme = match &edit {
                Edit::Existing(item) => Some(item.clone()),
                _ => None,
            };
            let name = theme
                .as_ref()
                .map_or_else(String::new, |theme| theme.name().to_owned());
            let theme = theme.unwrap_or_else(|| theme::choices(cx).chosen(theme::shown(cx)));
            [
                ("theme-name", words::NAME, name),
                (
                    "theme-background",
                    words::BACKGROUND,
                    theme.background.hex(),
                ),
                ("theme-ink", words::TEXT, theme.text.hex()),
                (
                    "theme-accent",
                    words::ACCENT,
                    theme.accent.map_or_else(String::new, |color| color.hex()),
                ),
            ]
            .into_iter()
            .map(|(id, label, value)| {
                let field = Field::new(id, label, false, window, cx);
                field.set(&value, window, cx);
                field
            })
            .collect()
        };
        for field in &fields {
            field.on_change(cx, |_, cx| cx.notify()).detach();
            field.on_submit(window, cx, Self::save).detach();
        }
        Self {
            edit,
            fields,
            scroll: ScrollHandle::new(),
            tried: false,
        }
    }

    fn item(&self, preview: bool, cx: &App) -> Result<Theme, ThemeError> {
        let value = |index: usize| self.fields[index].value(cx);
        let item = match self.edit {
            Edit::Import => Theme::from_text(&value(0)),
            _ => {
                let name = value(0);
                let name = if preview { words::PREVIEW } else { &name };
                Theme::from_fields(name, &value(1), &value(2), &value(3))
            }
        }?;
        match theme::derive(&item, kit::system::contrast(cx)).orange {
            Some(error) => Err(error),
            None => Ok(item),
        }
    }

    fn error_field(&self, error: ThemeError) -> usize {
        match (&self.edit, error) {
            (Edit::Import, _) | (_, ThemeError::Name) => 0,
            (_, ThemeError::Background) => 1,
            (_, ThemeError::Text | ThemeError::OrangeText) => 2,
            (_, ThemeError::Accent | ThemeError::OrangeAccent) => 3,
            _ => 0,
        }
    }

    fn preview(&self, cx: &App) -> Option<Theme> {
        self.item(true, cx).ok()
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.item(false, cx) {
            Ok(item) => {
                let original = match &self.edit {
                    Edit::Existing(original) => Some(original.clone()),
                    Edit::New | Edit::Import => None,
                };
                theme::change(cx, move |themes| {
                    if themes.save_edit(original.as_ref(), item.clone()) {
                        Said::Heard(words::SAVED.into())
                    } else {
                        Said::Shown(words::EDIT_CHANGED)
                    }
                });
                kit::close_dialog(window, cx);
            }
            Err(error) => {
                self.tried = true;
                let index = self.error_field(error);
                self.fields[index].focus(window, cx);
                self.fields[index].reveal_in(&self.scroll);
                kit::announce(words::error(error), cx);
                cx.notify();
            }
        }
    }
}

impl Render for Editor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let sample = self.preview(cx);
        let error = self.item(false, cx).err().filter(|error| {
            self.tried || matches!(error, ThemeError::OrangeText | ThemeError::OrangeAccent)
        });
        div()
            .flex()
            .flex_col()
            .gap_3()
            .children(matches!(self.edit, Edit::Import).then(|| kit::quiet(words::PASTE, cx)))
            .children(self.fields.iter().enumerate().map(|(index, field)| {
                let error = error
                    .filter(|error| index == self.error_field(*error))
                    .map(words::error);
                field.render_with_error(false, error, cx)
            }))
            .children(sample.map(|item| preview(&item, cx)))
    }
}

fn message(id: &'static str, text: &str, cx: &App) -> impl IntoElement {
    div()
        .child(kit::quiet(text.to_owned(), cx))
        .child(kit::announcement(id, text.to_owned()))
}
fn copy(item: &Theme, cx: &mut App) {
    kit::copy(&item.to_text(), cx);
    kit::announce(words::COPIED, cx);
}

struct Delete {
    question: String,
}

impl Render for Delete {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("delete-theme-question")
            .role(gpui_kit::Role::Label)
            .aria_label(self.question.clone())
            .child(self.question.clone())
    }
}

fn open_delete(
    original: &Theme,
    page: &Entity<AppearanceScreen>,
    window: &mut Window,
    cx: &mut App,
) {
    let content = cx.new(|_| Delete {
        question: words::delete(original.name()),
    });
    let focus = cx.focus_handle();
    let cancel = focus.clone();
    let page = page.downgrade();
    let original = original.clone();
    kit::open_dialog_with_footer(
        words::DELETE_TITLE,
        content.into(),
        |_| true,
        move |_| {
            let page = page.clone();
            let original = original.clone();
            Some(
                kit::row(
                    "delete-theme-actions",
                    vec![
                        kit::button_of(
                            "keep-theme",
                            CANCEL,
                            ButtonKind::Usual,
                            ButtonState::Ready,
                            |_, window, cx| {
                                kit::close_dialog(window, cx);
                            },
                        )
                        .focus(&cancel)
                        .into_any_element(),
                        kit::button_of(
                            "confirm-delete-theme",
                            words::DELETE,
                            ButtonKind::Danger,
                            ButtonState::Ready,
                            move |_, window, cx| {
                                let original = original.clone();
                                theme::change(cx, move |themes| {
                                    if themes.delete_theme(&original) {
                                        Said::Heard(words::DELETED.into())
                                    } else {
                                        Said::Shown(words::ALREADY_GONE)
                                    }
                                });
                                kit::close_dialog(window, cx);
                                if let Some(page) = page.upgrade() {
                                    page.update(cx, |_, cx| cx.notify());
                                }
                            },
                        )
                        .into_any_element(),
                    ],
                )
                .into_any_element(),
            )
        },
        None,
        window,
        cx,
    );
    window.focus(&focus, cx);
}
