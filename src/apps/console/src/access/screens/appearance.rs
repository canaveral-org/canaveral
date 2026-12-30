//! The appearance of this Console, with a place to try colours before keeping them.

use crate::kit::{ButtonKind, ButtonState};
use gpui_kit::{
    div, App, AppContext as _, Context, ElementId, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, ScrollHandle, StatefulInteractiveElement as _, Window,
};

use crate::{
    kit::{
        self,
        theme::{self, Said},
        Field, Gap, MainAction,
    },
    model::{
        palette::Appearance,
        text::{appearance as words, CANCEL, TRY_AGAIN},
        themes::{BuiltIn, Choice, Mode, Theme, ThemeError},
    },
};

#[derive(Default)]
pub struct AppearanceScreen;

impl AppearanceScreen {
    pub fn main_action(this: &Entity<Self>) -> MainAction {
        let this = this.clone();
        MainAction {
            id: "make-theme",
            label: words::ADD,
            enabled: true,
            on_click: std::rc::Rc::new(move |window, cx| {
                this.update(cx, |this, cx| this.open(Edit::New, window, cx));
            }),
        }
    }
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
                kit::theme_preview::tile(
                    id,
                    name.clone(),
                    &palette,
                    selected,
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
                    cx,
                )
            })
            .collect::<Vec<_>>();
        let heading = words::theme_heading(appearance);
        kit::wide_section(
            heading,
            heading,
            kit::line("theme-choices", Gap::Related).children(cards),
            cx,
        )
    }

    fn own(&self, cx: &Context<Self>) -> impl IntoElement {
        let actions = kit::row(
            "theme-actions",
            vec![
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
            kit::column("owned-theme-content", Gap::Related)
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
                kit::button_of(
                    mode.key(),
                    label,
                    kit::ButtonKind::Usual,
                    if mode == chosen {
                        kit::ButtonState::Chosen
                    } else {
                        kit::ButtonState::Ready
                    },
                    cx.listener(move |_, _, _, cx| {
                        theme::change(cx, move |themes| {
                            themes.mode = mode;
                            Said::Heard(words::chosen(label))
                        });
                        cx.notify();
                    }),
                )
            })
            .collect::<Vec<_>>();
        kit::page("appearance-settings")
            .children(theme::unsaved(cx).then(|| {
                kit::column("appearance-save-failure", Gap::Small)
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
                kit::column("appearance-notice-area", Gap::Small)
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
                kit::line("display-mode", Gap::Small).children(display),
                cx,
            ))
            .child(self.offered(Appearance::Light, cx))
            .child(self.offered(Appearance::Dark, cx))
            .child(self.own(cx))
    }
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
        kit::column("theme-editor", Gap::Related)
            .children(matches!(self.edit, Edit::Import).then(|| kit::quiet(words::PASTE, cx)))
            .children(self.fields.iter().enumerate().map(|(index, field)| {
                let error = error
                    .filter(|error| index == self.error_field(*error))
                    .map(words::error);
                field.render_with_error(false, error, cx)
            }))
            .children(sample.map(|item| kit::theme_preview::preview(&item, cx)))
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
