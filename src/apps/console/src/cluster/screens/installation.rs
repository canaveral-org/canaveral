//! The installation: its settings, which an operator can rename, and the
//! diagnostics of the control node that answers. The API lets only an
//! operator read either, so the screen reads nothing for anyone else.

use canaveral_sdk::types::{Installation, InstallationDiagnostics};
use gpui_kit::{
    Context, Entity, IntoElement, ParentElement as _, Render, Subscription, WeakEntity, Window,
    prelude::FluentBuilder as _,
};

use crate::{
    api::{self, Live, Session, live},
    kit::{self, ButtonKind, ButtonState, Gap},
    model::{format, text},
};

use super::change_dialog::{self, Change, ChangeDialog, FieldSpec};

/// The two reads, made once an operator is signed in.
struct Reads {
    installation: Entity<Live<Installation>>,
    diagnostics: Entity<Live<InstallationDiagnostics>>,
    _observing: [Subscription; 2],
}

pub struct InstallationScreen {
    session: Entity<Session>,
    reads: Option<Reads>,
    dialog: Option<WeakEntity<ChangeDialog>>,
    _session: Subscription,
}

impl InstallationScreen {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let observing = cx.observe(&session, |this, _, cx| {
            this.start(cx);
            cx.notify();
        });
        let mut this = Self {
            session,
            reads: None,
            dialog: None,
            _session: observing,
        };
        this.start(cx);
        this
    }

    /// Starts reading once an operator is signed in. The reads then follow
    /// the session by themselves: they clear when it ends. A sign-in of
    /// someone who is not an operator drops them, before they read, so that
    /// sign-in reads nothing and no operator's data stays behind.
    fn start(&mut self, cx: &mut Context<Self>) {
        let operator = match self.session.read(cx).state().me() {
            Some(me) => me.account.operator,
            None => return,
        };
        if !operator {
            self.reads = None;
            return;
        }
        if self.reads.is_some() {
            return;
        }
        let installation = live::installation(cx);
        let diagnostics = live::diagnostics(cx);
        self.reads = Some(Reads {
            _observing: [
                cx.observe(&installation, |_, _, cx| cx.notify()),
                cx.observe(&diagnostics, |_, _, cx| cx.notify()),
            ],
            installation,
            diagnostics,
        });
    }

    pub fn installation(&self) -> Option<&Entity<Live<Installation>>> {
        self.reads.as_ref().map(|reads| &reads.installation)
    }

    pub fn diagnostics(&self) -> Option<&Entity<Live<InstallationDiagnostics>>> {
        self.reads.as_ref().map(|reads| &reads.diagnostics)
    }

    /// The rename dialog, while it is open.
    pub fn dialog(&self) -> Option<Entity<ChangeDialog>> {
        self.dialog.as_ref()?.upgrade()
    }

    /// Opens the dialog that renames the installation.
    pub fn rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(installation) = self.installation().cloned() else {
            return;
        };
        let Some(current) = installation.read(cx).state().loaded() else {
            return;
        };
        let version = current.version;
        let change = Change {
            title: text::installation::RENAME_TITLE,
            intro: text::installation::RENAME_INTRO,
            fields: vec![FieldSpec {
                id: "installation-name",
                label: text::installation::NEW_NAME,
                kind: Default::default(),
                secret: false,
                value: current.name.clone(),
            }],
            submit: text::account::SAVE,
            send: Box::new(move |values, cx| {
                api::rename_installation(&installation, version, &values[0], cx)
            }),
            describe: change_dialog::describe,
            clear_on_refusal: false,
            outcome: None,
        };
        self.dialog =
            Some(change_dialog::open_versioned(change, Default::default(), window, cx).downgrade());
    }
}

impl Render for InstallationScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(me) = self.session.read(cx).state().me() else {
            return super::signed_out(&self.session, cx);
        };
        let Some(reads) = self.reads.as_ref().filter(|_| me.account.operator) else {
            return kit::paragraphs("operator-only", text::installation::operator_only(), cx)
                .into_any_element();
        };
        let mut technical = Vec::new();
        if let Some(installation) = reads.installation.read(cx).state().loaded() {
            technical.extend([
                (
                    text::installation::INSTALLATION_ID,
                    installation.id.to_string(),
                ),
                (
                    text::installation::REVISION,
                    installation.version.to_string(),
                ),
            ]);
        }
        if let Some(diagnostics) = reads.diagnostics.read(cx).state().loaded() {
            technical.extend(text::installation::technical(diagnostics));
        }
        let rows = |values: Vec<(&'static str, String)>| -> Vec<_> {
            values
                .into_iter()
                .map(|(name, value)| kit::SettingRow::new(name, name, value))
                .collect()
        };
        let installation = reads.installation.clone();
        let settings = kit::live(
            "settings-data",
            reads.installation.read(cx).state(),
            kit::LiveText {
                loading: text::LOADING,
                empty: Vec::new(),
            },
            move |_, _, cx| installation.update(cx, |live, cx| live.try_again(cx)),
            |installation| {
                kit::column("installation-settings", Gap::Group)
                    .child(kit::setting_rows(
                        "settings-fields",
                        text::installation::SETTINGS_SECTION,
                        rows(vec![
                            (text::NAME, installation.name.clone()),
                            (text::CREATED, format::date(installation.created_at)),
                        ]),
                        cx,
                    ))
                    .child(kit::button_of(
                        "rename",
                        text::installation::RENAME,
                        ButtonKind::Usual,
                        ButtonState::Ready,
                        cx.listener(|this, _, window, cx| this.rename(window, cx)),
                    ))
                    .into_any_element()
            },
            cx,
        );
        let diagnostics = reads.diagnostics.clone();
        let diagnostics = kit::live(
            "diagnostics-data",
            reads.diagnostics.read(cx).state(),
            kit::LiveText {
                loading: text::LOADING,
                empty: Vec::new(),
            },
            move |_, _, cx| diagnostics.update(cx, |live, cx| live.try_again(cx)),
            |diagnostics| {
                kit::setting_rows(
                    "diagnostics-fields",
                    text::installation::DIAGNOSTICS_SECTION,
                    rows(text::installation::status(diagnostics)),
                    cx,
                )
                .into_any_element()
            },
            cx,
        );
        kit::page("installation")
            .child(kit::section(
                "settings",
                text::installation::SETTINGS_SECTION,
                settings,
                cx,
            ))
            .child(kit::section(
                "diagnostics",
                text::installation::DIAGNOSTICS_SECTION,
                kit::column("installation-diagnostics", Gap::Group)
                    .child(kit::paragraphs(
                        "diagnostics-intro",
                        vec![text::installation::DIAGNOSTICS_INTRO.into()],
                        cx,
                    ))
                    .child(diagnostics),
                cx,
            ))
            .when(!technical.is_empty(), |screen| {
                let fields = kit::fields("technical-fields", technical, cx);
                screen.child(kit::technical("technical", fields, window, cx))
            })
            .into_any_element()
    }
}
