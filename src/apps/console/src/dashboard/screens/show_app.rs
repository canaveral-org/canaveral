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

use super::change_dialog::{self, Change, ChangeDialog, ChoiceSpec, FieldSpec, Form, Values};
use crate::{
    api::{self, live, Live, WithSpec},
    kit::{self, AppTile},
    model::{
        apps::{self, Target},
        errors,
        look::Tone,
        text::apps as words,
    },
};

/// The organisation, the project and the service.
type Place = (Id, Id, Id);

/// Reads what the service can open, then opens the dialog. It is kept while
/// the dialog is open.
pub struct TileEditor {
    place: Place,
    service: Entity<Live<WithSpec<ServiceResource>>>,
    routes: Entity<Live<Vec<RouteResource>>>,
    apps: Entity<Live<ShownApps>>,
    /// Whether the dialog has opened, which it does once.
    opened: bool,
    dialog: Option<WeakEntity<ChangeDialog>>,
    _observing: [Subscription; 3],
}

impl TileEditor {
    pub fn open(place: Place, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (organisation, project, id) = place;
        let service = live::service(organisation, project, id, cx);
        let routes = live::routes(organisation, project, cx);
        let shown = api::project_apps(organisation, project, cx);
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
            opened: false,
            dialog: None,
        };
        this.ready(window, cx);
        this
    }

    pub fn dialog(&self) -> Option<Entity<ChangeDialog>> {
        self.dialog.as_ref()?.upgrade()
    }

    fn ready(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.opened {
            return;
        }
        let shown = self.apps.read(cx).state();
        let routes = self.routes.read(cx).state();
        let (Some(service), true, true) = (
            self.service.read(cx).state().loaded(),
            shown.has_answered(),
            routes.has_answered(),
        ) else {
            return;
        };
        let routes = routes.loaded().map_or(&[][..], Vec::as_slice);
        let targets = apps::targets(&service.resource, routes);
        let app = tile(shown.loaded(), self.place).cloned();
        let name = service.resource.spec.name.clone();
        self.opened = true;
        let dialog = open(self.place, name, app, targets, window, cx);
        self.dialog = Some(dialog.downgrade());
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
            if name.is_empty() || description.is_empty() {
                return Err(errors::TILE_INCOMPLETE);
            }
            let opens = chosen(values, &sent).ok_or(errors::NOTHING_TO_OPEN)?;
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
    };
    let said = |text: &str| kit::note("opens-note", vec![text.into()], cx).into_any_element();
    let note = match chosen(values, targets) {
        Some(Target::Address { .. }) => said(words::PUBLIC_WARNING),
        Some(Target::Port(_)) => said(words::PORT_NOTE),
        None => kit::problem("opens-note", &errors::NOTHING_TO_OPEN, cx).into_any_element(),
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

/// What the panel of a service says about its tile, to someone who chooses
/// what the project shows.
pub struct ServiceTile {
    place: Place,
    apps: Entity<Live<ShownApps>>,
    editor: Option<Entity<TileEditor>>,
    /// The dialog that asks before the tile goes, while it is open.
    hiding: Option<WeakEntity<ChangeDialog>>,
    _observing: Subscription,
}

impl ServiceTile {
    pub fn new(organisation: Id, project: Id, id: Id, cx: &mut Context<Self>) -> Self {
        let shown = api::project_apps(organisation, project, cx);
        Self {
            _observing: cx.observe(&shown, |_, _, cx| cx.notify()),
            place: (organisation, project, id),
            apps: shown,
            editor: None,
            hiding: None,
        }
    }

    /// Whether the person chooses what the project shows, so that there is
    /// something to say.
    pub fn is_offered(&self, cx: &App) -> bool {
        let shown = self.apps.read(cx).state().loaded();
        shown.is_some_and(|shown| shown.manages)
    }

    /// The dialog about the tile, while it is open.
    pub fn dialog(&self, cx: &App) -> Option<Entity<ChangeDialog>> {
        let hiding = self.hiding.as_ref().and_then(WeakEntity::upgrade);
        hiding.or_else(|| self.editor.as_ref()?.read(cx).dialog())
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
        let edit = kit::action(
            "show-app",
            if app.is_some() {
                words::CHANGE
            } else {
                words::SHOW
            },
            app.map(|app| words::on(words::CHANGE, &app.name)),
            true,
            cx.listener(move |this, _, window, cx| {
                this.editor = Some(cx.new(|cx| TileEditor::open(place, window, cx)));
            }),
        );
        let hide = app.map(|app| {
            kit::action(
                "hide-app",
                words::HIDE,
                Some(words::on(words::HIDE, &app.name)),
                true,
                cx.listener(move |this, _, window, cx| {
                    this.hiding = Some(open_hiding(place, window, cx).downgrade());
                }),
            )
        });
        let mut buttons = vec![edit.into_any_element()];
        buttons.extend(hide.map(IntoElement::into_any_element));
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(kit::paragraphs("app-tile", vec![text], cx))
            .child(kit::row("app-actions", buttons))
    }
}
