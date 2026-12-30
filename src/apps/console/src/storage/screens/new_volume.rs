//! The dialog that makes a volume for a service.

use std::{cell::RefCell, rc::Rc};

use canaveral_sdk::types::Id;
use gpui_kit::{App, Entity, Window};

use super::{
    change_dialog::{self, Change, ChangeDialog, ChoiceSpec, Form},
    permanent::field,
};
use crate::{
    api::{self, live},
    model::{
        errors,
        text::{volume_use as words, volumes},
        volume_use::{self, Offer},
        volumes::new_name,
    },
};

/// What happens with a volume once it is made.
pub type Made = Box<dyn FnOnce(Offer, &mut Window, &mut App)>;

/// The machine that a new volume goes on.
pub enum Machine {
    /// This one, which may have a name to say.
    Known(Id, Option<String>),
    /// One of these, by name.
    Choose(Vec<(Id, String)>),
}

/// Opens the dialog that makes a volume in a project, then calls `made`.
pub fn create(
    place: (Id, Id),
    machine: Machine,
    made: Made,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ChangeDialog> {
    let (organisation, project) = place;
    let sent: Rc<RefCell<Option<Offer>>> = Rc::default();
    let done = sent.clone();
    let (note, choices) = match &machine {
        Machine::Known(_, name) => (name.as_deref().map(words::goes), None),
        Machine::Choose(machines) => {
            let options = machines.iter();
            let options = options.map(|(id, name)| (id.to_string(), name.clone()));
            let choice = ChoiceSpec {
                id: "volume-machine",
                name: words::MACHINE_CHOICE,
                options: options.collect(),
                selected: None,
            };
            (Some(words::FOLLOWS.to_owned()), Some(choice))
        }
    };
    let mut change = Change::new(
        words::NEW,
        words::NEW_INTRO,
        vec![
            field("volume-name", words::NAME_FIELD, String::new()),
            field("volume-size", words::SIZE_FIELD, words::SIZE.into()),
        ],
        words::MAKE,
        Box::new(move |values, cx| {
            let name = match values.text[0].trim() {
                "" => None,
                name => Some(new_name(name).map_err(|error| error.at(0))?),
            };
            let size = volume_use::size(&values.text[1]).map_err(|error| error.at(1))?;
            let machine = match &machine {
                Machine::Known(id, _) => *id,
                Machine::Choose(machines) => {
                    let chosen = values.choices[0].and_then(|index| machines.get(index));
                    chosen.ok_or(errors::MACHINE_MISSING)?.0
                }
            };
            let reload = move |cx: &mut App| live::reload_volumes(organisation, project, cx);
            let (change, id) = api::create_volume(place, name.clone(), size, machine, reload, cx)?;
            *sent.borrow_mut() = Some(Offer {
                id,
                name: name.unwrap_or_else(|| volumes::unnamed(id)),
                size,
                machine: Some(machine),
            });
            Ok(change)
        }),
    );
    change.describe = errors::describe_new_volume;
    let form = Form {
        note: note.into_iter().collect(),
        choices: choices.into_iter().collect(),
        ..Form::default()
    };
    let done: change_dialog::Done = Box::new(move |window, cx| {
        if let Some(offer) = done.borrow_mut().take() {
            made(offer, window, cx);
        }
    });
    change_dialog::open_form(change, form, Some(done), window, cx)
}
