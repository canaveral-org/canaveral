//! How the form for a new service is drawn: what is needed at the top, the
//! rest in cards that say their value and open for a change, the block as it
//! will be on the canvas beside them, and the buttons always in sight.

use canaveral_sdk::types::{ImageLookup, ImagePlatform, ImageProblemCode};
use gpui_kit::{
    div, prelude::FluentBuilder as _, px, svg, AnyElement, App, Context, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
};

use super::{
    super::sizing::{beside, choice, choices, hue, quiet, Choice, Drawing},
    form, Image, NewServiceScreen, Stage,
};
use crate::{
    canvas::{self, BlockVisual},
    kit::{self, Symbol},
    model::{
        errors::{self, Wording},
        look::{Kind, Tone},
        route::Route,
        service_create::{Part, Verdict},
        text::{self, new_service as words},
    },
    project_canvas::{map::service_draft, provider::service_kind},
};

/// The width from which the picture fits beside the form.
const WIDE: f32 = 640.;
/// The most copies that are drawn on one line. More are only counted.
const MOST_MARKS: usize = 8;

type Act = fn(&mut NewServiceScreen, &mut Window, &mut Context<NewServiceScreen>);

/// What went wrong and what to do, also said aloud.
fn problem(id: &'static str, tone: Tone, wording: &Wording, cx: &App) -> AnyElement {
    let what = SharedString::from(wording.what.clone());
    div()
        .id(id)
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .id("what")
                .role(Role::Label)
                .aria_label(what.clone())
                .text_sm()
                .text_color(hue(tone.text(kit::palette(cx))))
                .child(what),
        )
        .child(quiet("then", vec![wording.then.to_string()], cx))
        .child(kit::announcement(
            "announcement",
            format!("{} {}", wording.what, wording.then),
        ))
        .into_any_element()
}

impl NewServiceScreen {
    fn act(
        &self,
        id: &'static str,
        label: &'static str,
        enabled: bool,
        act: Act,
        cx: &Context<Self>,
    ) -> AnyElement {
        let act = cx.listener(move |this, _, window, cx| act(this, window, cx));
        kit::action(id, label, None, enabled, act).into_any_element()
    }

    /// The image that was found: what it is, whether it can run, and the kind
    /// of machine it is for.
    fn found(
        &self,
        found: &ImageLookup,
        chosen: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (title, place) = words::image(found);
        let name = words::from(&title, &place);
        let head = kit::card_head(Symbol::Kind(Kind::Service), title, place, cx);
        let state = found
            .platforms
            .get(chosen)
            .map(|platform| self.verdict(platform, cx));
        let technical = kit::fields("image-fields", words::technical(found), cx);
        let technical = kit::technical("image-technical", technical, window, cx);
        let waits = found.platforms.iter().all(|one| !one.available);
        let parts = [
            Some(head.into_any_element()),
            state,
            Some(self.kinds(found, chosen, cx)),
            waits.then(|| quiet("machines-missing", vec![words::WAITS.into()], cx)),
            Some(technical.into_any_element()),
        ];
        let parts = parts.into_iter().flatten().collect();
        kit::card("image-found", name, None, parts).into_any_element()
    }

    /// Whether the image can run, why not, and the button that helps when
    /// there is one.
    fn verdict(&self, platform: &ImagePlatform, cx: &Context<Self>) -> AnyElement {
        let command = !self.command.value(cx).trim().is_empty();
        let check = self.check && !self.all_ports(cx).is_empty();
        let (verdict, left) = form::verdict(platform, command, check);
        let (tone, word) = words::verdict(verdict);
        let why = words::why(verdict, &left);
        let help = left.iter().find_map(|one| match one.code {
            ImageProblemCode::StartCommand => Some(self.act(
                "help-command",
                words::SET_COMMAND,
                self.editing(),
                |this, window, cx| {
                    this.open = Some(Part::Command);
                    this.command.focus(window, cx);
                    cx.notify();
                },
                cx,
            )),
            ImageProblemCode::HealthCheck if verdict != Verdict::Blocked => Some(self.act(
                "help-check",
                words::ADD_CHECK,
                self.editing(),
                |this, window, cx| {
                    this.open = Some(Part::Ports);
                    this.check = true;
                    if this.all_ports(cx).is_empty() {
                        this.port_number.focus(window, cx);
                    }
                    cx.notify();
                },
                cx,
            )),
            _ => None,
        });
        div()
            .id("verdict")
            .flex()
            .flex_col()
            .gap_2()
            .child(kit::status("state", tone, word, cx))
            .when(!why.is_empty(), |this| this.child(quiet("why", why, cx)))
            .children(help)
            .child(kit::announcement("said", word))
            .into_any_element()
    }

    /// The kinds of machine that the image is for, one of them chosen.
    fn kinds(&self, found: &ImageLookup, chosen: usize, cx: &Context<Self>) -> AnyElement {
        let several = found.platforms.len() > 1;
        let cards = found.platforms.iter().enumerate().map(|(index, platform)| {
            let name = words::architecture(platform.architecture.as_str());
            // Two readings may differ for a moment, so none is never said of
            // a kind that a machine can run.
            let machines = match platform.available {
                true => self
                    .machines(platform, cx)
                    .filter(|machines| machines.count > 0)
                    .map(|machines| words::machines(machines.count)),
                false => Some(words::NO_MACHINE.into()),
            };
            let facts = machines.into_iter().chain([words::download(platform)]);
            let facts: Vec<_> = facts.map(SharedString::from).collect();
            let quiet = kit::colors(cx).quiet;
            let one = Choice {
                id: platform.architecture.as_str().to_owned().into(),
                said: format!("{name}, {}", facts.join(", ")),
                name,
                chosen: several.then_some(index == chosen),
                on: form::can_choose(found, platform),
                width: 128.,
                facts: facts
                    .into_iter()
                    .map(|fact| div().text_xs().text_color(quiet).child(fact))
                    .map(IntoElement::into_any_element)
                    .collect(),
            };
            choice(
                one,
                move |this: &mut Self, window, cx| this.choose(index, window, cx),
                cx,
            )
        });
        choices(
            "machines",
            words::MACHINES.into(),
            several,
            cards.collect(),
            cx,
        )
    }

    /// One part of the settings: closed it says its value, and all of it opens
    /// it. What is wrong in it is said there too.
    fn part(
        &self,
        part: Part,
        id: &'static str,
        title: &'static str,
        value: String,
        content: impl FnOnce(&Context<Self>) -> Vec<AnyElement>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let open = self.open == Some(part);
        let palette = kit::palette(cx);
        let colors = kit::colors(cx);
        let wrong = self.entry(cx).err().into_iter().flatten();
        let mut wrong = wrong.filter(|(at, _)| *at == Some(part));
        let wrong = wrong.next().map(|(_, wording)| wording);
        // An open part says it below its fields.
        let shown = match &wrong {
            Some(wording) if !open => {
                kit::status("wrong", Tone::Danger, wording.what.clone(), cx).into_any_element()
            }
            _ => div()
                .truncate()
                .text_xs()
                .text_color(colors.quiet)
                .child(SharedString::from(value.clone()))
                .into_any_element(),
        };
        let said = match &wrong {
            Some(wording) => format!("{title}: {value}. {}", wording.what),
            None => format!("{title}: {value}"),
        };
        let hover = hue(palette.tile);
        let head = div()
            .flex()
            .items_center()
            .gap_3()
            .p(kit::points(14.))
            .border_2()
            .border_color(gpui_kit::transparent_black())
            // Inside the edge of the card.
            .rounded(px(9.))
            .hover(move |style| style.bg(hover))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(shown),
            )
            .child(
                svg()
                    .path(if open {
                        "icons/chevron-down.svg"
                    } else {
                        "icons/chevron-right.svg"
                    })
                    .flex_none()
                    .size_4()
                    .text_color(colors.quiet),
            );
        let toggle = cx.listener(move |this: &mut Self, _, _, cx| this.toggle(part, cx));
        let head = kit::pressable(id, said, head, toggle).expanded(open);
        let content = open.then(|| {
            div()
                .flex()
                .flex_col()
                .gap_4()
                .px_4()
                .pt_3()
                .pb_4()
                .children(content(cx))
                .children(wrong.map(|wording| problem("wrong", Tone::Danger, &wording, cx)))
        });
        kit::card::surface(cx)
            .w_full()
            .child(head)
            .children(content)
            .into_any_element()
    }

    fn size_content(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        let drawing = Drawing {
            machines: &self.chosen_machines(cx),
            editing: self.editing(),
            of: Self::resizing,
            width: 200.,
        };
        drawing.parts(&self.sizing, cx)
    }

    /// The ports as things to take away and to add, and the health check.
    fn ports_content(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        let palette = kit::palette(cx);
        let colors = kit::colors(cx);
        let ports = self.ports.iter().enumerate().map(|(index, port)| {
            let cross = div()
                .flex()
                .items_center()
                .justify_center()
                .size_6()
                .rounded(px(6.))
                .border_1()
                .border_color(gpui_kit::transparent_black())
                .child(
                    svg()
                        .path("icons/close.svg")
                        .size(kit::points(12.))
                        .text_color(colors.ink),
                );
            let remove = cx.listener(move |this, _, _, cx| this.remove_port(index, cx));
            div()
                .id(("port", index))
                .role(Role::ListItem)
                .aria_label(words::port(port))
                .flex()
                .items_center()
                .gap_1()
                .h_7()
                .pl_3()
                .pr_1()
                .rounded(px(8.))
                .bg(hue(palette.tile))
                .text_sm()
                .child(SharedString::from(words::port(port)))
                .child(kit::pressable(
                    ("remove-port", index),
                    words::remove_port(port),
                    cross,
                    remove,
                ))
        });
        let list = (!self.ports.is_empty()).then(|| {
            div()
                .id("ports-list")
                .role(Role::List)
                .aria_label(words::PORTS)
                .flex()
                .flex_wrap()
                .gap_2()
                .children(ports)
                .into_any_element()
        });
        let add = self.act(
            "add-port",
            words::ADD_PORT,
            self.editing() && self.ports.len() < form::MAX_PORTS,
            Self::add_port,
            cx,
        );
        let fields = [&self.port_number, &self.port_name];
        let fields = fields.map(|field| field.render(cx).into_any_element());
        let screen = cx.entity().downgrade();
        let check = (!self.all_ports(cx).is_empty()).then(|| {
            kit::check(
                "service-check",
                words::CHECK_FIELD,
                self.check,
                move |checked, _, cx| {
                    let _ = screen.update(cx, |this, cx| {
                        this.check = checked;
                        cx.notify();
                    });
                },
            )
            .into_any_element()
        });
        // What is typed now may be right, and is what counts.
        let right = matches!(self.typed_port(cx), Some(Ok(_)));
        let refused = self.port_problem.as_ref().filter(|_| !right);
        let refused = refused.map(|wording| problem("port-problem", Tone::Danger, wording, cx));
        let parts = [list, Some(beside(fields)), Some(add), refused, check];
        parts.into_iter().flatten().collect()
    }

    fn internet_content(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        let screen = cx.entity().downgrade();
        let check = kit::check(
            "service-internet",
            words::INTERNET_FIELD,
            self.internet,
            move |checked, _, cx| {
                let _ = screen.update(cx, |this, cx| {
                    if this.editing() {
                        this.internet = checked;
                        cx.notify();
                    }
                });
            },
        );
        let help = [words::INTERNET_HELP, words::INTERNET_WAITS].map(Into::into);
        vec![
            check.into_any_element(),
            quiet("internet-help", help.into(), cx),
        ]
    }

    fn command_content(&self, platform: &ImagePlatform, cx: &Context<Self>) -> Vec<AnyElement> {
        vec![
            self.command.render(cx).into_any_element(),
            quiet(
                "command-default",
                vec![words::command_default(platform)],
                cx,
            ),
        ]
    }

    fn variables_content(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        let rows = self.variables.iter().enumerate().map(|(index, variable)| {
            let row = variable.row;
            let remove = cx.listener(move |this, _, _, cx| {
                if this.editing() {
                    this.variables.retain(|one| one.row != row);
                    cx.notify();
                }
            });
            let remove = kit::action(
                ("remove-variable", row),
                words::REMOVE_VARIABLE,
                Some(words::remove_variable(index + 1)),
                true,
                remove,
            );
            let fields = [&variable.name, &variable.value];
            div()
                .id(("variable", row))
                .role(Role::Group)
                .aria_label(words::variable(index + 1))
                .flex()
                .items_end()
                .gap_2()
                .children(fields.map(|field| div().flex_1().min_w_0().child(field.render(cx))))
                .child(remove)
                .into_any_element()
        });
        let warning = quiet(
            "variables-warning",
            vec![words::VARIABLES_WARNING.into()],
            cx,
        );
        let add = self.act(
            "add-variable",
            words::ADD_VARIABLE,
            self.variables.len() < form::MAX_VARIABLES,
            Self::add_variable,
            cx,
        );
        [warning].into_iter().chain(rows).chain([add]).collect()
    }

    /// What has a good default, each in a card with its value.
    fn settings(&self, platform: &ImagePlatform, cx: &Context<Self>) -> AnyElement {
        let [cpu, memory] = self.amounts(cx);
        let size = words::size(self.sizing.copies(), &cpu, &memory);
        let ports: Vec<_> = self.all_ports(cx).iter().map(words::port).collect();
        let ports = match ports.is_empty() {
            true => words::NO_PORTS.into(),
            false => ports.join(", "),
        };
        let command = match self.command.value(cx).trim() {
            "" => words::command_default(platform),
            command => command.into(),
        };
        // A row with nothing in it is left out.
        let filled = self.variables.iter().filter(|one| {
            !(one.name.value(cx).trim().is_empty() && one.value.value(cx).is_empty())
        });
        let variables = words::variables(filled.count());
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(self.part(
                Part::Size,
                "size",
                words::SIZE,
                size,
                |cx| self.size_content(cx),
                cx,
            ))
            .child(self.part(
                Part::Ports,
                "ports",
                words::PORTS,
                ports,
                |cx| self.ports_content(cx),
                cx,
            ))
            .child(self.part(
                Part::Internet,
                "internet",
                words::INTERNET,
                words::internet(self.internet).into(),
                |cx| self.internet_content(cx),
                cx,
            ))
            .child(self.part(
                Part::Command,
                "command",
                words::COMMAND,
                command,
                |cx| self.command_content(platform, cx),
                cx,
            ))
            .child(self.part(
                Part::Variables,
                "variables",
                words::VARIABLES,
                variables,
                |cx| self.variables_content(cx),
                cx,
            ))
            .into_any_element()
    }

    /// What the service will be called, and its image once one is known.
    fn named(&self, cx: &App) -> (String, Option<String>) {
        let name = self.name.value(cx);
        let name = match name.trim() {
            "" => words::NAMELESS,
            name => name,
        };
        let image = match &self.image {
            Image::Found { found, .. } if !self.renamed(cx) => Some(words::image(found).0),
            _ => None,
        };
        (name.into(), image)
    }

    /// The block as the form describes it now.
    pub fn block(&self, cx: &App) -> BlockVisual {
        let (name, image) = self.named(cx);
        let copies = usize::try_from(self.copies()).unwrap_or_default();
        service_draft(&name, image, copies)
    }

    /// The block as it will be on the canvas, drawn by the canvas. Without room
    /// beside the form it is one line above it.
    fn preview(&self, wide: bool, cx: &App) -> AnyElement {
        let (name, image) = self.named(cx);
        let name = name.as_str();
        let said = words::preview(name, image.as_deref(), self.copies());
        let copies = usize::try_from(self.copies()).unwrap_or_default();
        let palette = kit::palette(cx);
        let preview = div()
            .id("preview")
            .test_support()
            .role(Role::Image)
            .aria_label(said)
            .flex()
            .flex_none();
        if !wide {
            let kind = service_kind();
            let color = kind.color.shown(
                kit::theme::shown(cx),
                kit::system::contrast(cx),
                kit::palette(cx),
            );
            let marks = (copies <= MOST_MARKS).then(|| {
                let tones = vec![Tone::Active; copies];
                kit::copies("marks", "", &tones, Kind::Service, cx)
            });
            return preview
                .items_center()
                .gap_3()
                .px_6()
                .py_2()
                .border_b_1()
                .border_color(hue(palette.edge))
                .child(
                    svg()
                        .path(kind.icon)
                        .flex_none()
                        .size_4()
                        .text_color(hue(color)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(SharedString::from(name.to_owned())),
                )
                .children(marks)
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(kit::colors(cx).quiet)
                        .child(words::copies(self.sizing.copies())),
                )
                .into_any_element();
        }
        let block = service_draft(name, image, copies);
        preview
            .flex_col()
            .gap_3()
            .p_4()
            .rounded(px(16.))
            .border_1()
            .border_color(hue(palette.edge))
            .bg(hue(palette.canvas))
            .child(
                div()
                    .text_xs()
                    .text_color(kit::colors(cx).quiet)
                    .child(words::PREVIEW),
            )
            .child(canvas::picture(
                &service_kind(),
                block,
                kit::theme::shown(cx),
            ))
            .into_any_element()
    }

    /// Draws nothing, and finds out how wide the form is. A panel beside the
    /// canvas is narrow in a wide window.
    fn measure(&self, cx: &Context<Self>) -> impl IntoElement {
        let view = cx.weak_entity();
        gpui_kit::canvas(
            move |bounds, _, cx| {
                let width = bounds.size.width;
                // After this frame, which is already laid out.
                cx.defer(move |cx| {
                    let _ = view.update(cx, |view, cx| {
                        if view.width != Some(width) {
                            view.width = Some(width);
                            cx.notify();
                        }
                    });
                });
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .w_full()
        .h(px(0.))
    }

    /// The buttons, and above them what is missing or what went wrong.
    fn footer(&self, cx: &Context<Self>) -> AnyElement {
        let missing = match self.editing() {
            true => self.entry(cx).err().into_iter().flatten().next(),
            false => None,
        };
        let missing = missing.map(|(_, wording)| wording.what);
        let said = match &self.stage {
            Stage::Editing(Some(wording)) | Stage::Uncertain(wording) => {
                Some(problem("problem", Tone::Danger, wording, cx))
            }
            _ => None,
        };
        let lacks = missing
            .clone()
            .map(|text| quiet("missing", vec![text.into_owned()], cx));
        let main = match self.stage {
            Stage::Uncertain(_) => {
                let retry = cx.listener(|this, _, _, cx| this.retry(cx));
                kit::main_action("retry", text::TRY_AGAIN, true, retry).into_any_element()
            }
            _ => {
                let label = match (self.editing(), &self.plan) {
                    (false, _) => text::dialogs::SENDING,
                    (true, None) => words::CREATE,
                    (true, Some(plan)) if plan.added => words::DONE,
                    (true, Some(_)) => words::ADD_TO_CANVAS,
                };
                let ready = self.editing() && self.canvas_changes && missing.is_none();
                let create = cx.listener(|this, _, window, cx| this.create(window, cx));
                kit::main_action("create", label, ready, create).into_any_element()
            }
        };
        let added = self.plan.as_ref().filter(|plan| plan.added);
        if let Some(plan) = added {
            let drop = plan.drop.clone();
            let back = kit::action(
                "drop",
                words::NOT_WANTED,
                None,
                self.editing() && self.canvas_changes,
                move |_, window, cx| {
                    let drop = drop.clone();
                    window.defer(cx, move |window, cx| drop(window, cx));
                },
            );
            return Self::buttons(said, lacks, vec![main, back.into_any_element()], cx);
        }
        let cancel = self.act(
            "cancel",
            text::CANCEL,
            true,
            |this, window, cx| {
                let navigate = this.navigate.clone();
                window.defer(cx, move |window, cx| navigate(Route::Services, window, cx));
            },
            cx,
        );
        Self::buttons(said, lacks, vec![main, cancel], cx)
    }

    fn buttons(
        said: Option<AnyElement>,
        lacks: Option<AnyElement>,
        actions: Vec<AnyElement>,
        cx: &App,
    ) -> AnyElement {
        div()
            .id("footer")
            .flex()
            .flex_none()
            .flex_col()
            .gap_3()
            .px_6()
            .py_4()
            .border_t_1()
            .border_color(hue(kit::palette(cx).edge))
            .children(said)
            .children(lacks)
            .child(kit::row("actions", actions))
            .into_any_element()
    }
}

impl Render for NewServiceScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session.read(cx).state().me().is_none() {
            let signed_out = super::super::signed_out(&self.session, cx);
            return div().p_6().child(signed_out).into_any_element();
        }
        self.showing = true;
        if let Some(service) = self.made.take() {
            let (organisation, project) = self.project;
            let navigate = self.navigate.clone();
            window.defer(cx, move |window, cx| {
                navigate(Route::Service(organisation, project, service), window, cx);
            });
        }
        let looking = matches!(self.image, Image::Looking(_));
        let named = div()
            .flex()
            .items_end()
            .gap_2()
            // The field is no wider than this, and its button is beside it.
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .max_w_96()
                    .child(self.field.render(cx)),
            )
            .child(self.act(
                "look-up",
                words::LOOK_UP,
                self.editing() && !looking,
                Self::look_up,
                cx,
            ));
        let looked_up = match &self.image {
            Image::Unknown => quiet("hint", vec![words::HINT.into()], cx),
            Image::Looking(_) => {
                kit::status("looking", Tone::Busy, words::LOOKING, cx).into_any_element()
            }
            Image::Failed(wording) => problem("image-problem", Tone::Danger, wording, cx),
            Image::Found { .. } if self.renamed(cx) => {
                problem("image-problem", Tone::Warning, &errors::IMAGE_RENAMED, cx)
            }
            Image::Found { found, chosen, .. } => self.found(found, *chosen, window, cx),
        };
        let settings = match self.renamed(cx) {
            true => None,
            false => self
                .chosen()
                .map(|(_, platform)| self.settings(platform, cx)),
        };
        let form = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .max_w(kit::points(560.))
            .gap_4()
            .child(named)
            .child(looked_up)
            .child(self.name.render(cx))
            .children(settings);
        // The picture is beside the form, and above it where there is no room.
        let wide = self
            .width
            .is_some_and(|width| kit::in_points(width, cx) >= WIDE);
        // Where little is in sight, the picture goes below the form.
        let low = kit::is_low(window, cx);
        let form = div()
            .flex()
            .map(|this| {
                if low && !wide {
                    this.flex_col()
                } else {
                    this.items_start()
                }
            })
            .gap_6()
            .p_6()
            .child(form)
            .children((self.plan.is_none() && (wide || low)).then(|| self.preview(wide, cx)));
        div()
            .w_full()
            .relative()
            .flex()
            .flex_col()
            .child(self.measure(cx))
            .children((self.plan.is_none() && !wide && !low).then(|| self.preview(false, cx)))
            .map(|this| {
                if low {
                    // It scrolls with what is around it.
                    this.child(form)
                } else {
                    this.h_full().child(kit::scrolling("form", form))
                }
            })
            .child(self.footer(cx))
            .into_any_element()
    }
}
