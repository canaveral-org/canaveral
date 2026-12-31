//! The shared Console parts, with invented names and readings.

use std::rc::Rc;

use canaveral_console::{
    kit::{self, ButtonKind, ButtonState, Description, Gap, Identity, Item, Symbol},
    model::{
        live::LiveState,
        look::{Kind, Tone},
    },
};
use canaveral_sdk::types::AppIcon;
use gpui_kit::{
    App, AppContext as _, Context, Entity, IntoElement, ListAlignment, ListState,
    ParentElement as _, Render, Styled as _, Window, px,
};

#[derive(Clone, Copy)]
enum Part {
    Page,
    Section,
    Card,
    Grid,
    Rows,
    SettingRows,
    Details,
    Split,
    Panel,
    Bar,
    Canvas,
    Review,
    Dialog,
    Line,
    Column,
    Button,
    Icon,
    App,
    Find,
    Log,
    Badge,
    State,
    Field,
    Choice,
    Menu,
    Tabs,
    Switch,
    Meter,
    Ring,
    Chart,
    Name,
    Copy,
    Person,
    Machine,
    Address,
    Time,
    Heading,
    DetailHeading,
    Note,
    Reads,
    RetainedRead,
}

const PARTS: &[(Part, &str)] = &[
    (Part::Page, "Page"),
    (Part::Section, "Section"),
    (Part::Card, "Card"),
    (Part::Grid, "Grid"),
    (Part::Rows, "Rows"),
    (Part::SettingRows, "Setting rows"),
    (Part::Details, "Details table"),
    (Part::Split, "Split"),
    (Part::Panel, "Side panel"),
    (Part::Bar, "Bar"),
    (Part::Canvas, "Canvas controls"),
    (Part::Review, "Change review"),
    (Part::Dialog, "Dialog"),
    (Part::Line, "Line"),
    (Part::Column, "Column"),
    (Part::Button, "Button"),
    (Part::Icon, "Icon"),
    (Part::App, "App"),
    (Part::Find, "Find"),
    (Part::Log, "Log"),
    (Part::Badge, "Badge"),
    (Part::State, "State"),
    (Part::Field, "Field"),
    (Part::Choice, "Choice"),
    (Part::Menu, "Menu"),
    (Part::Tabs, "Tabs"),
    (Part::Switch, "View switch"),
    (Part::Meter, "Meter"),
    (Part::Ring, "Ring"),
    (Part::Chart, "Chart"),
    (Part::Name, "Name and detail"),
    (Part::Copy, "Text to copy"),
    (Part::Person, "Person"),
    (Part::Machine, "Machine"),
    (Part::Address, "Address"),
    (Part::Time, "Time"),
    (Part::Heading, "Heading"),
    (Part::DetailHeading, "Detail heading"),
    (Part::Note, "Note"),
    (Part::Reads, "Empty, loading, nothing found and failed"),
    (Part::RetainedRead, "Last read"),
];

pub(super) struct Parts {
    field: kit::Field,
    invalid: kit::Field,
    focus: gpui_kit::FocusHandle,
    tabs: [gpui_kit::FocusHandle; 3],
    search: kit::search::SearchField,
    logs: ListState,
}

impl Parts {
    pub(super) fn build(window: &mut Window, cx: &mut App) -> Entity<Self> {
        let field = kit::Field::new("project-name", "Project name", false, window, cx);
        field.set("Example Website", window, cx);
        cx.new(|cx| Self {
            field,
            invalid: kit::Field::new("missing-name", "Name", false, window, cx),
            focus: cx.focus_handle(),
            tabs: std::array::from_fn(|_| cx.focus_handle()),
            search: kit::search::SearchField::new("Find", "Find by name", |_, _| {}, window, cx),
            logs: ListState::new(1, ListAlignment::Top, px(100.)),
        })
    }

    fn sample(
        &self,
        part: Part,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let detail = |id, text| kit::quiet_line(id, text, cx).into_any_element();
        let card = |id: &'static str, text| {
            kit::card(id, text, None, vec![detail("card-detail", text)]).into_any_element()
        };
        let meter_colour = kit::kind_color(Kind::Service, cx);
        let mut group = kit::column("sample", Gap::Small);
        match part {
            Part::Bar => {
                group = group.child(
                    kit::bar("project-bar")
                        .child(kit::symbol_tile(Symbol::Rocket, cx))
                        .child(detail("project", "Example Website"))
                        .child(kit::button_of(
                            "find",
                            "Find or do",
                            ButtonKind::Usual,
                            ButtonState::Ready,
                            |_, _, _| {},
                        )),
                );
            }
            Part::App => {
                let app = kit::AppTile {
                    icon: AppIcon::Book,
                    name: "Library".into(),
                    description: "What we are reading.".into(),
                    tone: Tone::Active,
                    state: "Works".into(),
                    project: Some("Examples".into()),
                    notes: Vec::new(),
                    problem: None,
                };
                group = group.child(
                    app.with(
                        "app",
                        vec![
                            kit::open_button(
                                "open-app",
                                "Open",
                                "Open Library".into(),
                                |_, _, _| {},
                            )
                            .into_any_element(),
                        ],
                        Some(
                            kit::star(
                                "favourite",
                                "Library is a favourite".into(),
                                true,
                                true,
                                |_, _, _| {},
                            )
                            .into_any_element(),
                        ),
                        cx,
                    ),
                );
            }
            Part::Find => {
                group = group
                    .child(self.search.render(|_, _, _, _| {}, cx))
                    .child(Description::project("Example Website", None).head("found-project", cx));
            }
            Part::Log => {
                let output = || kit::log_view::Line {
                    copy: Some(1),
                    error_hint: None,
                    id: "output".into(),
                    label: "12:02:24, web, Connection released".into(),
                    time: "12:02:24".into(),
                    service: Some("web".into()),
                    source: vec![],
                    text: "Connection released".into(),
                    matches: vec![],
                    error: true,
                };
                group = group.child(
                    kit::log_view::frame(false)
                        .child(kit::log_view::toolbar(
                            false,
                            detail("search", "Search logs"),
                            [kit::log_view::follow(&self.logs, false).into_any_element()],
                            Vec::new(),
                        ))
                        .child(kit::log_view::notice(
                            "log-notice",
                            "web  Copy 1 started again.".into(),
                            None,
                            true,
                            cx,
                        ))
                        .child(kit::log_view::lines(
                            ("example-output", "Example log lines"),
                            &self.logs,
                            &self.focus,
                            move |_, _, cx| output().render(false, cx),
                            |_, _, _| {},
                            window,
                            cx,
                        )),
                );
            }
            Part::Page => {
                let body = kit::page("page")
                    .child(kit::page_heading(
                        "Projects",
                        Vec::new(),
                        (
                            None,
                            Some(kit::MainAction {
                                id: "create",
                                label: "New project",
                                enabled: true,
                                on_click: std::rc::Rc::new(|_, _| {}),
                            }),
                        ),
                    ))
                    .child(detail("project-count", "4 projects"));
                group = group.child(body);
            }
            Part::Section => {
                group = group.child(kit::wide_section(
                    "section",
                    "History",
                    detail("history", "No changes yet."),
                    cx,
                ));
                group = group
                    .child(kit::section(
                        "limits",
                        "Limits",
                        detail("cpu", "2 CPUs"),
                        cx,
                    ))
                    .child(kit::group(
                        "security",
                        "Security",
                        vec![detail("allowed", "HTTPS")],
                        cx,
                    ))
                    .child(kit::technical(
                        "technical",
                        detail("version", "Version 14"),
                        window,
                        cx,
                    ));
            }
            Part::Card => {
                group = group.child(card("at-rest", "At rest")).child(
                    kit::card(
                        "on-a-panel",
                        "On a panel",
                        Some(Rc::new(|_, _| {})),
                        vec![detail("card-detail", "Open example")],
                    )
                    .on_panel(cx),
                );
                group = group.child(
                    kit::card(
                        "project-preview",
                        "Example Website",
                        None,
                        vec![
                            kit::project_picture(kit::Picture::Locked, false, None, cx)
                                .into_any_element(),
                        ],
                    )
                    .project_preview("Example Website"),
                );
            }
            Part::Grid => {
                group = group
                    .child(kit::grid(
                        "wide-card-example",
                        "Project cards",
                        vec![card("wide-example", "Example store")],
                        kit::GridSize::Wide,
                    ))
                    .child(kit::grid(
                        "grid",
                        "Projects",
                        vec![card("one", "Website"), card("two", "Shop")],
                        kit::GridSize::Standard,
                    ));
            }
            Part::Rows => {
                group = group.child(kit::items(
                    "rows",
                    "Resources",
                    vec![
                        Item::described(
                            "web",
                            Description::resource(
                                Kind::Service,
                                "web",
                                "http 8080",
                                Some((Tone::Active, "Healthy".into())),
                            ),
                        )
                        .open(Rc::new(|_, _| {})),
                        Item::described(
                            "orders",
                            Description::resource(
                                Kind::Database,
                                "orders",
                                "PostgreSQL",
                                Some((Tone::Idle, "Stopped".into())),
                            ),
                        ),
                        Item::described(
                            "example-setting",
                            Description {
                                identity: Identity::None,
                                name: "Example time".into(),
                                detail: "How long an example is kept.".into(),
                                state: None,
                            },
                        )
                        .value("14 days".into(), "Our default".into())
                        .badge("Does not work yet"),
                    ],
                    cx,
                ));
            }
            Part::Details => {
                group = group.child(kit::fields(
                    "details",
                    vec![
                        ("Name", "web".into()),
                        ("State", "Saved".into()),
                        ("Sends to", "example-api, port http".into()),
                    ],
                    cx,
                ));
            }
            Part::Split => {
                group = group.child(kit::split(
                    card("work", "Project settings"),
                    Some(kit::panel_navigation::index(
                        "Settings sections",
                        ["Name", "People"],
                        0,
                        false,
                        |_, _, _| {},
                        cx,
                    )),
                ));
                group = group.child(kit::panel_navigation::index(
                    "Settings sections",
                    ["Image", "Ports"],
                    0,
                    true,
                    |_, _, _| {},
                    cx,
                ));
            }
            Part::Panel => {
                group = group.child(kit::panel_width(
                    gpui_kit::div().child(kit::side_panel(
                        "panel",
                        "orders",
                        |_, _| {},
                        vec![
                            detail("database", "PostgreSQL"),
                            card("active", "Active version"),
                        ],
                        cx,
                    )),
                    true,
                ));
            }
            Part::Canvas => {
                let noop: kit::OnSelect = Rc::new(|_, _| {});
                let make_bar = |title: &'static str, ready| {
                    kit::canvas_controls::changes(
                        title.into(),
                        ("Details", "Review changes", "Deploy"),
                        (ready, !ready),
                        noop.clone(),
                        noop.clone(),
                        cx,
                    )
                    .into_any_element()
                };
                group = group
                    .children(kit::canvas_controls::over_panel(Some(make_bar(
                        "Apply 2 changes",
                        true,
                    ))))
                    .children(kit::canvas_controls::over_panel(Some(make_bar(
                        "Waiting until the machine lets go of web-data.",
                        false,
                    ))))
                    .child(
                        gpui_kit::div()
                            .h(px(224.))
                            .child(kit::canvas_controls::viewport(
                                gpui_kit::div()
                                    .relative()
                                    .size_full()
                                    .child(kit::canvas_controls::focus_outline(cx)),
                                kit::canvas_controls::Actions {
                                    views: "Show as",
                                    canvas: "Canvas",
                                    list: "List",
                                    new: "New",
                                    new_name: "New service",
                                    enabled: true,
                                    primary: true,
                                    show_list: noop.clone(),
                                    add: noop.clone(),
                                },
                                None,
                                vec![vec![kit::canvas_controls::Tool {
                                    id: "sample-fit",
                                    name: "Show all",
                                    icon: kit::Icon::Maximize.into(),
                                    on_press: noop,
                                }]],
                                |_, _, _| {},
                                (false, window),
                                cx,
                            )),
                    );
            }
            Part::Review => {
                let row = kit::review::change(
                    0,
                    vec!["Changes the image.".into()],
                    None,
                    vec![
                        kit::review::quiet_button(
                            "sample-take-back",
                            "Take back",
                            None,
                            true,
                            |_, _, _| {},
                        )
                        .into_any_element(),
                    ],
                    cx,
                );
                group = group
                    .child(kit::review::group(
                        0,
                        "web".into(),
                        Symbol::Kind(Kind::Service),
                        Vec::new(),
                        vec![row.into_any_element()],
                        cx,
                    ))
                    .child(kit::review::actions(
                        kit::button_of(
                            "sample-deploy",
                            "Deploy",
                            ButtonKind::Main,
                            ButtonState::Ready,
                            |_, _, _| {},
                        )
                        .into_any_element(),
                        kit::button_of(
                            "sample-wait",
                            "Not yet",
                            ButtonKind::Usual,
                            ButtonState::Ready,
                            |_, _, _| {},
                        )
                        .into_any_element(),
                        kit::button_of(
                            "sample-take-back-all",
                            "Take back all",
                            ButtonKind::Quiet,
                            ButtonState::Ready,
                            |_, _, _| {},
                        )
                        .into_any_element(),
                        cx,
                    ));
            }
            Part::Dialog => {
                group = group
                    .child(kit::button_of(
                        "open-dialog",
                        "Open dialog",
                        ButtonKind::Main,
                        ButtonState::Ready,
                        |_, window, cx| {
                            let content = cx.new(|_| SampleDialog);
                            kit::open_dialog("Rename project", content.into(), true, window, cx);
                        },
                    ))
                    .child(kit::button_of(
                        "open-centered-dialog",
                        "Review changes",
                        ButtonKind::Usual,
                        ButtonState::Ready,
                        |_, window, cx| {
                            let content = cx.new(|_| SampleDialog);
                            kit::open_centered_dialog(
                                "Review changes",
                                content.into(),
                                |_| None,
                                window,
                                cx,
                            );
                        },
                    ));
            }
            Part::Line => {
                group = group.child(
                    kit::line("line", Gap::Group)
                        .child(detail("first", "First"))
                        .child(detail("second", "Second")),
                );
            }
            Part::Column => {
                group = group.child(
                    kit::column("column", Gap::Group)
                        .child(detail("first", "First"))
                        .child(detail("second", "Second")),
                );
            }
            Part::Button => {
                for (id, label, kind, state) in [
                    ("main", "Save", ButtonKind::Main, ButtonState::Ready),
                    ("usual", "Copy", ButtonKind::Usual, ButtonState::Ready),
                    ("quiet", "Cancel", ButtonKind::Quiet, ButtonState::Ready),
                    ("danger", "Remove", ButtonKind::Danger, ButtonState::Ready),
                    ("chosen", "Selected", ButtonKind::Usual, ButtonState::Chosen),
                    (
                        "off",
                        "Edit",
                        ButtonKind::Usual,
                        ButtonState::Off("Only a project admin can edit."),
                    ),
                    ("busy", "Saving", ButtonKind::Main, ButtonState::Busy),
                ] {
                    group = group.child(kit::button_of(id, label, kind, state, |_, _, _| {}));
                }
                group = group
                    .child(kit::inline_button(
                        "renew",
                        "Renew",
                        ButtonState::Ready,
                        |_, _, _| {},
                    ))
                    .child(kit::add_button(
                        "add-volume",
                        "Add a volume",
                        ButtonState::Ready,
                        |_, _, _| {},
                    ));
                let reason = "Only a project admin can edit.";
                group = group.child(
                    kit::button_of(
                        "off-with-explanation",
                        "Edit limits",
                        ButtonKind::Usual,
                        ButtonState::Off(reason),
                        |_, _, _| {},
                    )
                    .reason_below(reason),
                );
            }
            Part::Icon => {
                group = group.child(
                    kit::line("icons", Gap::Small)
                        .children(Kind::ALL.map(|kind| kit::symbol_tile(Symbol::Kind(kind), cx)))
                        .child(kit::icon_button(
                            "close",
                            kit::Icon::Close,
                            "Close",
                            true,
                            &self.focus,
                            |_, _, _| {},
                        )),
                );
                group = group
                    .child(kit::panel_navigation::symbol(
                        Symbol::Kind(Kind::Service),
                        cx,
                    ))
                    .child(kit::tile::tile(
                        "web",
                        meter_colour,
                        None,
                        2,
                        Tone::Active,
                        cx,
                    ));
            }
            Part::Badge => group = group.child(kit::badge("badge", "Does not work yet", cx)),
            Part::SettingRows => {
                let rows = kit::setting_rows(
                    "settings",
                    "Storage settings",
                    vec![
                        kit::SettingRow::new("disk", "Disk space", "40 GB")
                            .note("Available to every copy.")
                            .action("change-disk", "Change", Rc::new(|_, _| {})),
                        kit::SettingRow::with_value(
                            "backend",
                            "Sends to",
                            kit::detail_link("open-backend", "Example API", Rc::new(|_, _| {})),
                        ),
                    ],
                    cx,
                );
                group = group.child(kit::setting_card(
                    "setting-card",
                    "Storage settings",
                    vec![rows.into_any_element()],
                ));
            }
            Part::State => {
                let states = Tone::ALL.into_iter().zip([
                    "Healthy",
                    "Stopped",
                    "Starting",
                    "Almost full",
                    "Keeps stopping",
                ]);
                group = group
                    .children(states.map(|(tone, word)| kit::status(word, tone, word, cx)))
                    .child(kit::caption(
                        "project-health",
                        Tone::Danger,
                        "Mailer keeps stopping".into(),
                        Some("6 of 7 healthy".into()),
                        cx,
                    ));
                group = group
                    .child(kit::mark::mark(Tone::Danger, 8.))
                    .child(kit::health_heading(
                        Tone::Warning,
                        "One project needs attention".into(),
                        "3 of 4 projects healthy".into(),
                        cx,
                    ));
            }
            Part::Field => {
                group = group
                    .child(self.field.render(cx))
                    .child(
                        self.invalid
                            .render_with_error(false, Some("Type a project name."), cx),
                    );
            }
            Part::Choice => {
                group = group.child(kit::choice(
                    "roles",
                    "Role",
                    vec![
                        ("admin".into(), "Admin".into()),
                        ("member".into(), "Member".into()),
                    ],
                    Some(1),
                    |_, _, _| {},
                    cx,
                ));
                group = group.child(kit::choice_check(
                    "inherit",
                    "Use the cluster value".into(),
                    true,
                    None,
                    |_, _, _| {},
                    cx,
                ));
            }
            Part::Menu => {
                group = group
                    .child(kit::pick(
                        "menu",
                        "Choose a project",
                        vec![
                            kit::Pick {
                                label: "Example Website".into(),
                                refused: None,
                            },
                            kit::Pick {
                                label: "Example Shop".into(),
                                refused: Some("Only project admins can open it."),
                            },
                        ],
                        Some(0),
                        |_, _, _| {},
                    ))
                    .child(kit::menu::checklist(
                        "1 service".into(),
                        "Showing logs for web".into(),
                        "Choose services",
                        None,
                        vec![
                            kit::choice_check("web", "web".into(), true, None, |_, _, _| {}, cx)
                                .into_any_element(),
                            kit::choice_check(
                                "worker",
                                "worker".into(),
                                false,
                                None,
                                |_, _, _| {},
                                cx,
                            )
                            .into_any_element(),
                        ],
                        false,
                    ));
                group = group.child(kit::more(
                    "actions",
                    "Actions for web".into(),
                    true,
                    vec![("Remove".into(), Rc::new(|_, _| {}))],
                ));
            }
            Part::Tabs => {
                group = group.child(kit::panel_navigation::tabs(
                    "Service views",
                    ["Deployments", "Metrics", "Logs"],
                    0,
                    &self.tabs,
                    kit::TabSpace::Standard,
                    |_, _, _| {},
                    cx,
                ));
                group = group.child(kit::tabs(
                    "Project views",
                    ["Canvas", "Settings"]
                        .into_iter()
                        .zip(&self.tabs)
                        .map(|(title, focus)| kit::Place {
                            title,
                            symbol: None,
                            current: title == "Canvas",
                            focus: focus.clone(),
                            on_select: Rc::new(|_, _| {}),
                        })
                        .collect(),
                    window,
                    cx,
                ));
            }
            Part::Switch => {
                group = group.child(kit::views(
                    "view",
                    "How to show variables",
                    ["Rows", "Text"],
                    0,
                    |_, _, _| {},
                ));
            }
            Part::Meter => {
                group = group
                    .child(kit::meter(
                        "used",
                        "Storage",
                        "3.8 of 10 GB",
                        Some(0.38),
                        meter_colour,
                        cx,
                    ))
                    .child(kit::meter(
                        "unknown",
                        "Storage",
                        "No reading",
                        None,
                        meter_colour,
                        cx,
                    ));
                group = group
                    .child(kit::meter::meter(Some(0.38), meter_colour, cx))
                    .child(kit::meter::gauge_bar(
                        Some(0.38),
                        Some(0.68),
                        meter_colour,
                        cx,
                    ));
            }
            Part::Ring => {
                group = group.child(
                    kit::line("rings", Gap::Small)
                        .child(kit::ring("known", "Memory", Some(0.4), meter_colour, cx))
                        .child(kit::ring("unknown", "Memory", None, meter_colour, cx)),
                );
                group = group
                    .child(kit::ring::ring(None, 42., meter_colour, cx))
                    .child(kit::gauge::gauge(
                        "reserved-memory",
                        Some(0.4),
                        Some(0.7),
                        42.,
                        meter_colour,
                    ));
            }
            Part::Chart => {
                group = group.child(kit::chart(
                    "processor",
                    "Processor".into(),
                    "42%".into(),
                    kit::sparkline(
                        "usage",
                        "Processor",
                        vec![Some(0.3), Some(0.42), None, Some(0.3), Some(0.42)],
                        meter_colour,
                        cx,
                    ),
                    (detail("first", "An hour ago"), detail("last", "Now")),
                    None,
                    cx,
                ));
                group = group
                    .child(kit::copies(
                        "healthy-copies",
                        "2 of 3 healthy",
                        &[Tone::Active, Tone::Active, Tone::Danger],
                        Kind::Service,
                        cx,
                    ))
                    .child(kit::timeline::timeline(
                        "memory-usage",
                        "Memory in use",
                        vec![kit::timeline::Line {
                            parts: vec![vec![(0., 0.3), (0.5, 0.6), (1., 0.5)]],
                            first: true,
                        }],
                        Some(0.8),
                        meter_colour,
                        cx,
                    ));
            }
            Part::Name => {
                group = group
                    .child(kit::card_title("example/web"))
                    .child(kit::card_head(
                        Symbol::Kind(Kind::Service),
                        "web",
                        "example/web",
                        cx,
                    ));
            }
            Part::Copy => {
                group = group
                    .child(kit::copy_line(
                        kit::SelectableCode {
                            id: "output",
                            name: "Last error",
                            text: "Connection released".into(),
                        },
                        kit::copy_button("copy", "Connection released", "Copy the last error"),
                    ))
                    .child(kit::secret_box("example-join-string-".repeat(16), cx));
            }
            Part::Person => {
                group = group
                    .child(kit::person_head(
                        Some("Ada Example"),
                        "Ada Example",
                        "Admin",
                        cx,
                    ))
                    .child(kit::person_head(
                        None,
                        "Member not set up yet",
                        "Invitation sent",
                        cx,
                    ));
            }
            Part::Machine => {
                group = group.child(
                    Description::machine(
                        "Birch",
                        "8 CPUs · 16 GB",
                        (Tone::Active, "Healthy".into()),
                    )
                    .head("machine", cx),
                );
                group = group
                    .child(kit::machine::rollup(
                        kit::ring::ring(Some(0.42), 42., meter_colour, cx),
                        vec![
                            kit::machine::summary(
                                "machine",
                                canaveral_console::model::map::Shape::SmallPc,
                                Description::machine(
                                    "Birch",
                                    "8 CPUs · 16 GB",
                                    (Tone::Active, "Healthy".into()),
                                ),
                                false,
                                cx,
                            )
                            .into_any_element(),
                        ],
                    ))
                    .child(kit::machine::machine(
                        canaveral_console::model::map::Shape::Server,
                        54.,
                        meter_colour,
                    ));
            }
            Part::Address => {
                group = group.child(
                    Description::resource(Kind::Address, "app.example.com", "HTTPS", None)
                        .head("address", cx),
                );
            }
            Part::Time => {
                let now = 1_798_761_600;
                group = group
                    .child(kit::time_label("minutes", now - 12 * 60, now, cx))
                    .child(kit::time_label("yesterday", now - 86_400, now, cx))
                    .child(kit::time_label("date", now - 17 * 86_400, now, cx));
            }
            Part::DetailHeading => {
                group = group.child(kit::detail_heading(
                    Kind::Vm,
                    "Builder",
                    Some((Tone::Active, "Running".into())),
                    vec![
                        kit::button_of(
                            "edit-builder",
                            "Edit",
                            ButtonKind::Usual,
                            ButtonState::Ready,
                            |_, _, _| {},
                        )
                        .into_any_element(),
                    ],
                    cx,
                ));
            }
            Part::Heading => {
                group = group.child(kit::title("Projects")).child(kit::wide_section(
                    "section",
                    "Name",
                    detail("name", "Example Website"),
                    cx,
                ));
            }
            Part::Note => {
                group = group
                    .child(kit::page_note(
                        "note",
                        vec!["Volumes stay on their machine.".into()],
                        cx,
                    ))
                    .child(kit::card(
                        "note-card",
                        "Volume details",
                        None,
                        vec![
                            kit::note_in_card(
                                "note",
                                vec!["The files stay in the volume.".into()],
                                cx,
                            )
                            .into_any_element(),
                        ],
                    ));
                group = group
                    .child(kit::quiet_line(
                        "include",
                        "Logs include the last hour.",
                        cx,
                    ))
                    .child(kit::quiet("Changes can take a minute.".to_owned(), cx))
                    .child(kit::paragraphs(
                        "prose",
                        vec!["Reports are kept for one day.".into()],
                        cx,
                    ))
                    .child(kit::problem(
                        "failed",
                        &canaveral_console::model::errors::NOTHING_CHOSEN,
                        cx,
                    ));
            }
            Part::Reads => {
                let failure =
                    LiveState::<()>::Failed(canaveral_console::model::errors::NOTHING_CHOSEN);
                let read = |id, state| {
                    kit::live(
                        id,
                        state,
                        kit::LiveText {
                            loading: "Loading projects…",
                            empty: vec!["No projects yet.".into()],
                        },
                        |_, _, _| {},
                        |()| detail("ready", "Ready"),
                        cx,
                    )
                };
                group = group
                    .child(kit::empty(
                        "empty",
                        Symbol::Projects,
                        "No projects yet",
                        "Make your first project.",
                        None,
                        cx,
                    ))
                    .child(read("loading", &LiveState::Loading))
                    .child(kit::nothing_found(
                        "nothing",
                        "No projects match “team”.".into(),
                        Some(
                            kit::button_of(
                                "clear",
                                "Clear search",
                                ButtonKind::Usual,
                                ButtonState::Ready,
                                |_, _, _| {},
                            )
                            .into_any_element(),
                        ),
                        cx,
                    ))
                    .child(read("failed", &failure));
                group = group.child(kit::signed_out(
                    vec!["Sign in to see your projects.".into()],
                    None,
                    |_, _, _| {},
                    cx,
                ));
            }
            Part::RetainedRead => {
                let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_799_073_120);
                let failed = canaveral_console::model::errors::Wording {
                    field: None,
                    what: "The cluster did not answer.".into(),
                    then: "Try again in a moment.".into(),
                };
                group = group
                    .child(kit::retained_read("reading", at, None, |_, _, _| {}))
                    .child(kit::retained_read(
                        "failed",
                        at,
                        Some(&failed),
                        |_, _, _| {},
                    ))
                    .child(kit::button_of(
                        "edit",
                        "Change limits",
                        ButtonKind::Main,
                        ButtonState::Off(
                            canaveral_console::model::text::frame::READ_BEFORE_CHANGES,
                        ),
                        |_, _, _| {},
                    ));
            }
        }
        group.into_any_element()
    }
}

impl Render for Parts {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let examples = PARTS
            .iter()
            .map(|(part, label)| {
                kit::card(
                    *label,
                    *label,
                    None,
                    vec![
                        kit::card_title(*label).into_any_element(),
                        self.sample(*part, window, cx),
                    ],
                )
                .into_any_element()
            })
            .collect();
        kit::scrolling(
            "catalogue",
            gpui_kit::div().child(
                kit::page("catalogue-page")
                    .child(kit::title("Console parts"))
                    .child(kit::grid(
                        "examples",
                        "Examples of the shared parts",
                        examples,
                        kit::GridSize::Wide,
                    )),
            ),
        )
    }
}

struct SampleDialog;

impl Render for SampleDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        kit::column("rename", Gap::Group)
            .child(kit::paragraphs(
                "example",
                vec!["Projects keep their addresses.".into()],
                cx,
            ))
            .child(kit::button_of(
                "rename-project",
                "Rename project",
                ButtonKind::Main,
                ButtonState::Ready,
                |_, window, cx| {
                    kit::close_dialog(window, cx);
                },
            ))
    }
}
