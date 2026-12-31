//! What the screens of permanent virtual machines, services and routes
//! share: the
//! dialogs that create or edit one as JSON, change who manages it and delete
//! it, and the reads they make again afterwards.

use std::rc::Rc;

use canaveral_sdk::types::Id;
use gpui_kit::App;

use super::{
    Navigate,
    change_dialog::{Change, ChoiceSpec, Done, FieldSpec, Form},
};
use crate::{
    api::{self, Kind, Place, Revision, live},
    model::{errors::Wording, route::Route, specs, text::permanent as words},
};

/// What a change of one resource reads again.
pub type Reload = Rc<dyn Fn(&mut App)>;

/// The version that a change is sent on, asked for when it is sent.
pub type Version = Rc<dyn Fn(&App) -> Result<Revision, Wording>>;

/// The version that was read when the dialog opened.
pub fn fixed(version: Revision) -> Version {
    Rc::new(move |_| Ok(version.clone()))
}

/// A field of a form, with what it holds when the dialog opens.
pub fn field(id: &'static str, label: &'static str, value: String) -> FieldSpec {
    FieldSpec {
        id,
        label,
        kind: Default::default(),
        secret: false,
        value,
    }
}

fn json_field(value: String) -> FieldSpec {
    FieldSpec {
        kind: crate::screens::change_dialog::FieldKind::Multiline,
        ..field("spec-json", words::SPEC_JSON, value)
    }
}

/// Reads the list of `kind` of a project again.
pub fn reload_list(kind: Kind, organisation: Id, project: Id) -> Reload {
    Rc::new(move |cx| match kind {
        Kind::Vm => live::reload_vms(organisation, project, cx),
        Kind::Service => live::reload_services(organisation, project, cx),
        Kind::Route => live::reload_routes(organisation, project, cx),
    })
}

/// The dialog that creates a resource of `kind` from a spec typed as JSON.
pub fn create_from_json(
    kind: Kind,
    title: &'static str,
    (organisation, project): (Id, Id),
) -> Change {
    let reload = reload_list(kind, organisation, project);
    Change::new(
        title,
        words::NEW_JSON_INTRO,
        vec![json_field(String::new())],
        words::CREATE,
        Box::new(move |values, cx| {
            let reload = reload.clone();
            api::create_from_json(
                kind,
                organisation,
                project,
                &values.text[0],
                move |cx| reload(cx),
                cx,
            )
        }),
    )
}

/// The dialog that edits a resource of `kind` as JSON, starting with `spec`
/// as it was read, on `version`.
pub fn edit_as_json(
    kind: Kind,
    title: &'static str,
    place: Place,
    version: Version,
    spec: String,
    reload: Reload,
) -> Change {
    Change::new(
        title,
        words::EDIT_JSON_INTRO,
        vec![json_field(spec.clone())],
        words::SAVE,
        Box::new(move |values, cx| {
            let reload = reload.clone();
            let version = version(cx)?;
            api::edit_from_json(
                kind,
                place,
                version,
                (&spec, &values.text[0]),
                move |cx| reload(cx),
                cx,
            )
        }),
    )
}

/// The dialog that changes who manages a resource of `kind`, on `version`:
/// direct changes, or a stack whose ID it asks for.
pub fn manage(kind: Kind, place: Place, version: Version, reload: Reload) -> (Change, Form) {
    let change = Change::new(
        words::MANAGE_TITLE,
        words::MANAGE_INTRO,
        vec![field("stack-id", words::STACK_ID, String::new())],
        words::MANAGE_SUBMIT,
        Box::new(move |values, cx| {
            let manager = specs::manager(values.choices[0], &values.text[0])?;
            let (version, reload) = (version(cx)?, reload.clone());
            api::manage(kind, place, version, manager, move |cx| reload(cx), cx)
        }),
    );
    let form = Form {
        choices: vec![ChoiceSpec {
            id: "manager",
            name: words::MANAGED_BY_CHOICE,
            options: vec![
                ("manager-direct".into(), words::DIRECT.into()),
                ("manager-stack".into(), words::STACK.into()),
            ],
            selected: Some(0),
        }],
        ..Form::default()
    };
    (change, form)
}

/// The same management write, with the direct choice fixed for confirmation.
pub(crate) fn take_over(
    target: ManagementTarget,
    place: Place,
    version: Version,
    reload: Reload,
) -> Change {
    use crate::{model::specs::Manager, project_canvas::text};

    Change::new(
        text::TAKE_OVER,
        text::TAKE_OVER_INTRO,
        Vec::new(),
        text::TAKE_OVER,
        Box::new(move |_, cx| {
            let (version, reload) = (version(cx)?, reload.clone());
            match target {
                ManagementTarget::Workload(kind) => api::manage(
                    kind,
                    place,
                    version,
                    Manager::Direct,
                    move |cx| reload(cx),
                    cx,
                ),
                ManagementTarget::Volume => {
                    api::manage_volume(place, version, Manager::Direct, move |cx| reload(cx), cx)
                }
            }
        }),
    )
}

#[derive(Clone, Copy)]
pub(crate) enum ManagementTarget {
    Workload(Kind),
    Volume,
}

/// The dialog that deletes a resource of `kind`, on `version`. Once it is
/// done, the Console goes back to `back`.
pub fn delete(
    kind: Kind,
    (title, intro): (&'static str, &'static str),
    place: Place,
    version: Version,
    reload: Reload,
    back: (Navigate, Route),
) -> (Change, Done) {
    let change = Change::new(
        title,
        intro,
        Vec::new(),
        words::DELETE_SUBMIT,
        Box::new(move |_, cx| {
            let (version, reload) = (version(cx)?, reload.clone());
            api::delete(kind, place, version, move |cx| reload(cx), cx)
        }),
    );
    let (navigate, route) = back;
    let done: Done = Box::new(move |window, cx| navigate(route, window, cx));
    (change, done)
}
