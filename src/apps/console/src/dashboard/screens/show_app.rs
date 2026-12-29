//! Showing a service to the members of its project: what the screen of the
//! service says about its tile, and the dialog with a preview that makes or
//! changes the tile.

use canaveral_sdk::types::{
    AppIcon, AppTile as Tile, Id, RouteResource, ServiceResource, ShownApp, ShownApps,
};
use gpui_kit::{
    div, px, AnyElement, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _,
    Render, Styled as _, Subscription, WeakEntity, Window,
};

use super::{
    change_dialog::{self, Change, ChangeDialog, ChoiceSpec, FieldSpec, Form, Values},
    sending::Sending,
};
use crate::{
    api::{self, live, Live, Mutations, Session, WithSpec},
    kit::{self, AppTile},
    model::{
        apps::{self, Target},
        errors::{self, Wording},
        live::LiveState,
        look::Tone,
        text::apps as words,
    },
};

/// The organisation, the project and the service.
type Place = (Id, Id, Id);

/// How far the dialog is.
enum Stage {
    /// What the service can open is being read.
    Reading,
    /// That failed. It does not go on by itself: the dialog would then open
    /// over something else.
    Failed(Wording),
    /// The dialog has opened, or there is nobody any more to open it for.
    Over(Option<WeakEntity<ChangeDialog>>),
}

/// Reads what the service can open, then opens the dialog. It is kept while
/// the dialog is open, and dropped when the person leaves before that.
pub struct TileEditor {
    place: Place,
    service: Entity<Live<WithSpec<ServiceResource>>>,
    routes: Entity<Live<Vec<RouteResource>>>,
    apps: Entity<Live<ShownApps>>,
    stage: Stage,
    _observing: [Subscription; 3],
}

impl TileEditor {
    pub fn open(place: Place, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (organisation, project, id) = place;
        let service = live::service(organisation, project, id, cx);
        let routes = live::routes(organisation, project, cx);
        let shown = api::project_apps(organisation, project, cx);
        // What another screen reads too may have failed before.
        if matches!(routes.read(cx).state(), LiveState::Failed(_)) {
            routes.update(cx, |live, cx| live.reload(cx));
        }
        if matches!(shown.read(cx).state(), LiveState::Failed(_)) {
            shown.update(cx, |live, cx| live.reload(cx));
        }
        let mut this = Self {
            _observing: [
                cx.observe_in(&service, window, |this, _, window, cx| {
                    this.ready(window, cx);
                }),
                cx.observe_in(&routes, window, |this, _, window, cx| {
                    this.ready(window, cx);
                }),
                cx.observe_in(&shown, window, |this, _, window, cx| {
                    this.ready(window, cx);
                }),
            ],
            place,
            service,
            routes,
            apps: shown,
            stage: Stage::Reading,
        };
        this.ready(window, cx);
        this
    }

    pub fn dialog(&self) -> Option<Entity<ChangeDialog>> {
        match &self.stage {
            Stage::Over(dialog) => dialog.as_ref()?.upgrade(),
            Stage::Reading | Stage::Failed(_) => None,
        }
    }

    /// Whether the dialog still waits for what the service can open.
    pub fn is_reading(&self) -> bool {
        matches!(self.stage, Stage::Reading)
    }

    /// Why the dialog did not open.
    pub fn problem(&self) -> Option<&Wording> {
        match &self.stage {
            Stage::Failed(wording) => Some(wording),
            Stage::Reading | Stage::Over(_) => None,
        }
    }

    fn ready(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_reading() {
            return;
        }
        let service = self.service.read(cx).state();
        let shown = self.apps.read(cx).state();
        let routes = self.routes.read(cx).state();
        let failed = [failed(service), failed(shown), failed(routes)];
        let failed = failed.into_iter().flatten().next().cloned();
        let over = match failed {
            Some(wording) => Some(Stage::Failed(wording)),
            None => matches!(service, LiveState::SignedOut).then_some(Stage::Over(None)),
        };
        if let Some(stage) = over {
            self.stage = stage;
            cx.notify();
            return;
        }
        let (Some(service), true, true) = (
            service.loaded(),
            shown.has_answered(),
            routes.has_answered(),
        ) else {
            return;
        };
        let routes = routes.loaded().map_or(&[][..], Vec::as_slice);
        let targets = apps::targets(&service.resource, routes);
        let app = tile(shown.loaded(), self.place).cloned();
        let name = service.resource.spec.name.clone();
        self.stage = Stage::Over(None);
        let dialog = open(self.place, name, app, targets, window, cx);
        self.stage = Stage::Over(Some(dialog.downgrade()));
        cx.notify();
    }
}

fn failed<T>(state: &LiveState<T>) -> Option<&Wording> {
    match state {
        LiveState::Failed(wording) => Some(wording),
        _ => None,
    }
}

/// The tile of a service, if it has one.
fn tile(apps: Option<&ShownApps>, (_, _, service): Place) -> Option<&ShownApp> {
    apps?.items.iter().find(|app| app.id == service)
}

fn open(
    place: Place,
    service: String,
    app: Option<ShownApp>,
    targets: Vec<Target>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ChangeDialog> {
    // What the tile opens now, or the first choice for a new one.
    let opens = app.as_ref().and_then(|app| app.opens.as_ref());
    let selected = match opens {
        Some(opens) => targets.iter().position(|target| target.opens() == *opens),
        None => (!targets.is_empty()).then_some(0),
    };
    let icon = app
        .as_ref()
        .map_or(apps::PLAIN_ICON, |app| app.icon.clone());
    let icons = &apps::ICONS;
    let choices = vec![
        ChoiceSpec {
            id: "app-icon",
            name: words::ICON,
            options: icons
                .iter()
                .map(|icon| (format!("icon-{}", icon.as_str()), words::icon(icon).into()))
                .collect(),
            selected: icons.iter().position(|offered| *offered == icon),
        },
        ChoiceSpec {
            id: "app-opens",
            name: words::OPENS,
            options: targets
                .iter()
                .enumerate()
                .map(|(index, target)| (format!("opens-{index}"), words::target(target)))
                .collect(),
            selected,
        },
    ];
    let (title, intro, submit) = match app {
        Some(_) => (words::CHANGE_TITLE, words::CHANGE_INTRO, words::SAVE_CHANGE),
        None => (words::SHOW_TITLE, words::SHOW_INTRO, words::SAVE),
    };
    let field = |id, label, value| FieldSpec {
        id,
        label,
        kind: Default::default(),
        secret: false,
        value,
    };
    let (name, description) =
        app.map_or((service, String::new()), |app| (app.name, app.description));
    let sent = targets.clone();
    let change = Change::new(
        title,
        intro,
        vec![
            field("app-name", words::TILE_NAME, name),
            field("app-description", words::DESCRIPTION, description),
        ],
        submit,
        Box::new(move |values, cx| {
            let [name, description] = [0, 1].map(|field| values[field].trim().to_owned());
            if let Some(empty) = [&name, &description].iter().position(|it| it.is_empty()) {
                return Err(errors::TILE_INCOMPLETE.at(empty));
            }
            let opens = chosen(values, &sent).ok_or(nothing_chosen(&sent))?;
            let tile = Tile {
                name,
                description,
                icon: chosen_icon(values),
                opens: opens.opens(),
            };
            api::show_app(place, tile, cx)
        }),
    );
    let form = Form {
        choices,
        preview: Some(Box::new(move |values, cx| preview(values, &targets, cx))),
        ..Form::default()
    };
    change_dialog::open_form(change, form, None, window, cx)
}

/// Asks before the tile goes, because everyone's favourite goes with it.
fn open_hiding(place: Place, window: &mut Window, cx: &mut App) -> Entity<ChangeDialog> {
    let change = Change::new(
        words::HIDE_TITLE,
        words::HIDE_INTRO,
        Vec::new(),
        words::HIDE,
        Box::new(move |_, cx| api::hide_app(place, cx)),
    );
    change_dialog::open(change, window, cx)
}

fn chosen_icon(values: &Values) -> AppIcon {
    let chosen = values.choices.first().copied().flatten();
    chosen
        .and_then(|index| apps::ICONS.get(index).cloned())
        .unwrap_or(apps::PLAIN_ICON)
}

/// The tile as members will see it, and what to know about what it opens.
fn preview(values: &Values, targets: &[Target], cx: &App) -> AnyElement {
    let or = |text: &str, otherwise: &str| {
        let text = text.trim();
        if text.is_empty() { otherwise } else { text }.to_owned()
    };
    let preview = AppTile {
        icon: chosen_icon(values),
        name: or(&values[0], words::TILE_NAME),
        description: or(&values[1], words::DESCRIPTION),
        tone: Tone::Active,
        state: words::WORKS.into(),
        project: None,
        notes: Vec::new(),
        problem: None,
    };
    let said = |text: &str| kit::note("opens-note", vec![text.into()], cx).into_any_element();
    let note = match chosen(values, targets) {
        Some(Target::Address { .. }) => said(words::PUBLIC_WARNING),
        Some(Target::Port(_)) => said(words::PORT_NOTE),
        None => kit::problem("opens-note", &nothing_chosen(targets), cx).into_any_element(),
    };
    // As wide as a tile on the dashboard.
    let tile = div()
        .max_w(px(320.))
        .child(preview.with("preview-tile", Vec::new(), None, cx))
        .into_any_element();
    div()
        .flex()
        .flex_col()
        .gap_4()
        .child(note)
        .child(kit::group("preview", words::PREVIEW, vec![tile], cx))
        .into_any_element()
}

fn chosen<'a>(values: &Values, targets: &'a [Target]) -> Option<&'a Target> {
    targets.get((*values.choices.get(1)?)?)
}

/// Why the tile opens nothing: the service has nothing, or what the tile
/// opened is gone and nobody chose something else.
fn nothing_chosen(targets: &[Target]) -> Wording {
    if targets.is_empty() {
        errors::NOTHING_TO_OPEN
    } else {
        errors::NOTHING_CHOSEN
    }
}

/// What the panel of a service says about its tile, to someone who chooses
/// what the project shows.
pub struct ServiceTile {
    place: Place,
    session: Entity<Session>,
    apps: Entity<Live<ShownApps>>,
    editor: Option<(Entity<TileEditor>, Subscription)>,
    /// The dialog that asks before the tile goes, while it is open.
    hiding: Option<WeakEntity<ChangeDialog>>,
    /// Marking what a member reported as solved.
    sending: Sending,
    change_unavailable: Option<&'static str>,
    _observing: [Subscription; 2],
}

impl ServiceTile {
    pub fn new(organisation: Id, project: Id, id: Id, cx: &mut Context<Self>) -> Self {
        let shown = api::project_apps(organisation, project, cx);
        let mutations = Mutations::global(cx);
        Self {
            _observing: [
                cx.observe(&shown, |_, _, cx| cx.notify()),
                cx.observe(&mutations, |this, _, cx| {
                    if this.sending.settled(cx) {
                        cx.notify();
                    }
                }),
            ],
            place: (organisation, project, id),
            session: Session::global(cx),
            apps: shown,
            editor: None,
            hiding: None,
            sending: Sending::default(),
            change_unavailable: None,
        }
    }

    pub(crate) fn set_change_unavailable(
        &mut self,
        why: Option<&'static str>,
        cx: &mut Context<Self>,
    ) {
        if self.change_unavailable != why {
            self.change_unavailable = why;
            cx.notify();
        }
    }

    /// Someone goes to another screen: a dialog that still waits does not open
    /// there.
    pub fn leave(&mut self, cx: &App) {
        let editor = self.editor.as_ref();
        if editor.is_some_and(|(editor, _)| editor.read(cx).dialog().is_none()) {
            self.editor = None;
        }
    }

    /// Whether the person chooses what the project shows, so that there is
    /// something to say.
    pub fn is_offered(&self, cx: &App) -> bool {
        let shown = self.apps.read(cx).state().loaded();
        shown.is_some_and(|shown| shown.manages)
    }

    /// Whether a member said that the app does not work.
    pub fn is_reported(&self, cx: &App) -> bool {
        let shown = self.apps.read(cx).state().loaded();
        tile(shown, self.place).is_some_and(|app| app.reported_at.is_some())
    }

    /// The dialog about the tile, while it is open.
    pub fn dialog(&self, cx: &App) -> Option<Entity<ChangeDialog>> {
        let hiding = self.hiding.as_ref().and_then(WeakEntity::upgrade);
        hiding.or_else(|| self.editor.as_ref()?.0.read(cx).dialog())
    }
}

impl Render for ServiceTile {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = self.apps.read(cx).state().loaded();
        let app = tile(shown, self.place);
        let text = match app {
            Some(app) => words::shown_as(&app.name),
            None => words::NOT_SHOWN.into(),
        };
        let place = self.place;
        let editor = self.editor.as_ref().map(|(editor, _)| editor.read(cx));
        let reading = editor.is_some_and(TileEditor::is_reading);
        let problem = editor.and_then(TileEditor::problem).cloned();
        let problem = problem.or_else(|| self.sending.problem().cloned());
        let report = app.and_then(|app| Some((app, words::reported(app, shown?.clock)?)));
        let enabled = self.change_unavailable.is_none();
        let name = |label, app: Option<&ShownApp>| {
            let named = app.map(|app| words::on(label, &app.name));
            match self.change_unavailable {
                Some(why) => Some(format!("{}. {why}", named.as_deref().unwrap_or(label))),
                None => named,
            }
        };
        let edit_label = if app.is_some() {
            words::CHANGE
        } else {
            words::SHOW
        };
        let edit = kit::action(
            "show-app",
            edit_label,
            name(edit_label, app),
            enabled,
            cx.listener(move |this, _, window, cx| {
                if this.change_unavailable.is_none()
                    && this.session.read(cx).state().me().is_some()
                    && !reading
                {
                    let editor = cx.new(|cx| TileEditor::open(place, window, cx));
                    let observing = cx.observe(&editor, |_, _, cx| cx.notify());
                    this.editor = Some((editor, observing));
                    cx.notify();
                }
            }),
        );
        let hide = app.map(|app| {
            kit::action(
                "hide-app",
                words::HIDE,
                name(words::HIDE, Some(app)),
                enabled,
                cx.listener(move |this, _, window, cx| {
                    if this.change_unavailable.is_none() {
                        this.hiding = Some(open_hiding(place, window, cx).downgrade());
                    }
                }),
            )
        });
        let mut buttons = vec![edit.into_any_element()];
        buttons.extend(hide.map(IntoElement::into_any_element));
        let report = report.map(|(app, report)| {
            let clear = kit::action(
                "clear-report",
                words::CLEAR,
                name(words::CLEAR, Some(app)),
                enabled,
                cx.listener(move |this, _, _, cx| {
                    if this.change_unavailable.is_none() {
                        this.sending.send(|cx| api::clear_app_report(place, cx), cx);
                        cx.notify();
                    }
                }),
            );
            div()
                .flex()
                .flex_col()
                .gap_3()
                .child(kit::paragraphs("app-report", vec![report], cx))
                .child(clear)
        });
        let waiting = reading
            .then(|| kit::paragraphs("app-reading", vec![words::READING_TARGETS.into()], cx));
        div()
            .flex()
            .flex_col()
            .gap_3()
            .children(report)
            .child(kit::paragraphs("app-tile", vec![text], cx))
            .child(kit::row("app-actions", buttons))
            .children(waiting)
            .children(problem.map(|wording| kit::problem("app-problem", &wording, cx)))
    }
}
