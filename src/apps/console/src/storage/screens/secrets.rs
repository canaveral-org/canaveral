//! The dialogs that make a secret and give it a new value. A value goes from
//! the field to the API and is nowhere shown again.

use std::{cell::RefCell, rc::Rc};

use canaveral_sdk::types::Id;
use gpui_kit::{App, Window};

use super::{
    change_dialog::{self, Change, FieldSpec, Form},
    permanent::field,
};
use crate::{
    api::{self, live},
    model::{
        errors,
        secrets::{self, Used},
        text::secrets as words,
    },
};

/// What happens with a secret once it is made.
pub type Made = Box<dyn FnOnce(Id, String, &mut Window, &mut App)>;

fn value_field() -> FieldSpec {
    FieldSpec {
        id: "secret-value",
        label: words::VALUE_FIELD,
        secret: true,
        value: String::new(),
    }
}

/// Opens the dialog that makes a secret in a project, then calls `made`.
pub fn create((organisation, project): (Id, Id), made: Made, window: &mut Window, cx: &mut App) {
    let sent: Rc<RefCell<Option<(Id, String)>>> = Rc::default();
    let done = sent.clone();
    let mut change = Change::new(
        words::NEW,
        words::NEW_INTRO,
        vec![
            field("secret-name", words::NAME_FIELD, String::new()),
            value_field(),
        ],
        words::SAVE,
        Box::new(move |values, cx| {
            let (name, value) = secrets::entry(&values.text[0], &values.text[1])?;
            let reload = move |cx: &mut App| live::reload_secrets(organisation, project, cx);
            let place = (organisation, project);
            let (change, id) = api::create_secret(place, name.clone(), &value, reload, cx)?;
            *sent.borrow_mut() = Some((id, name));
            Ok(change)
        }),
    );
    change.describe = errors::describe_secret_change;
    let form = Form {
        note: vec![words::NOT_SHOWN.into()],
        ..Form::default()
    };
    let done: change_dialog::Done = Box::new(move |window, cx| {
        if let Some((id, name)) = done.borrow_mut().take() {
            made(id, name, window, cx);
        }
    });
    change_dialog::open_form(change, form, Some(done), window, cx);
}

/// Opens the dialog that replaces the value of a secret, on the version that
/// was read.
pub fn replace(
    (organisation, project): (Id, Id),
    secret: &Used,
    window: &mut Window,
    cx: &mut App,
) {
    let Some((_, version)) = secret.known else {
        return;
    };
    let place = (organisation, project, secret.id);
    let mut change = Change::new(
        words::REPLACE_TITLE,
        words::REPLACE_INTRO,
        vec![value_field()],
        words::SAVE,
        Box::new(move |values, cx| {
            let value = secrets::value(&values.text[0])?;
            let reload = move |cx: &mut App| live::reload_secrets(organisation, project, cx);
            api::replace_secret(place, version, &value, reload, cx)
        }),
    );
    change.describe = errors::describe_secret_change;
    let form = Form {
        note: words::replacing(secret),
        ..Form::default()
    };
    change_dialog::open_versioned(change, form, window, cx);
}
