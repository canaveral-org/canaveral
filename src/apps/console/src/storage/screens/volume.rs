//! What every place that shows one volume has of it: how full it is, what to
//! do when it fills up, and the dialogs that make it larger, rename it and
//! remove it.

use std::rc::Rc;

use canaveral_sdk::types::{VolumeCondition, VolumeEdit, VolumeResource};
use gpui_kit::{AnyElement, App, IntoElement, ParentElement as _, Window};

use super::{
    change_dialog::{self, Change, Form},
    permanent::{field, Reload},
};
use crate::{
    api::{self, MutationId},
    kit,
    model::{
        errors::{self, Wording},
        look::Kind,
        text::volumes as words,
        volumes::{self, Space},
    },
};

/// The volume as it was read last.
pub type Newest = Rc<dyn Fn(&App) -> Option<VolumeResource>>;

/// How full it is, and what that means once there is little room. Nothing
/// while its space is not known and its machine has room for it.
pub fn space(volume: &VolumeResource, cx: &App) -> Option<AnyElement> {
    let space = Space::of(volume);
    let attached = volume.observed.as_ref().is_some_and(|seen| seen.attached);
    let mut advice = Vec::new();
    if volume.conditions.contains(&VolumeCondition::NodeFull) {
        advice.push(words::MACHINE_FULL_THEN.to_owned());
    }
    advice.extend(words::little_room(volume));
    if space.is_none() && advice.is_empty() {
        return None;
    }
    let meter = space.map(|space| {
        kit::meter(
            "space",
            words::SPACE,
            words::space(&space, attached),
            space.share,
            kit::kind_color(Kind::Volume, cx),
            cx,
        )
    });
    let content = kit::column("volume-space", kit::Gap::Small)
        .children(meter)
        .children((!advice.is_empty()).then(|| kit::paragraphs("advice", advice, cx)));
    Some(content.into_any_element())
}

/// The volume that a dialog changes. Another size or name is sent on the
/// version that `newest` has by then: each report of its machine is a new
/// version, and no reason to refuse. Another size, name or manager is one.
#[derive(Clone)]
pub struct Subject {
    pub volume: VolumeResource,
    pub name: String,
    pub newest: Newest,
    pub reload: Reload,
}

impl Subject {
    fn place(&self) -> api::Place {
        let volume = &self.volume;
        let project = &volume.project;
        (project.organisation_id, project.project_id, volume.id)
    }

    /// The version to change, when it is still what the person has read.
    fn version(&self, cx: &App) -> Result<u64, Wording> {
        let now = (self.newest)(cx).ok_or(errors::REOPEN_CHANGED)?;
        let same = now.spec == self.volume.spec && now.managed_by == self.volume.managed_by;
        match same && volumes::changes(&now) {
            true => Ok(now.version),
            false => Err(errors::REOPEN_CHANGED),
        }
    }

    fn edit(&self, edit: VolumeEdit, cx: &mut App) -> Result<MutationId, Wording> {
        let version = api::Revision::of(self.version(cx)?, serde_json::json!(self.volume), None);
        let reload = self.reload.clone();
        api::edit_volume(self.place(), version, edit, move |cx| reload(cx), cx)
    }
}

fn open(change: Change, note: Vec<String>, window: &mut Window, cx: &mut App) {
    let form = Form {
        note,
        ..Form::default()
    };
    change_dialog::open_form(change, form, None, window, cx);
}

/// Opens the dialog that makes a volume larger.
pub fn grow(of: Subject, window: &mut Window, cx: &mut App) {
    let note = words::growing(&of.name, &of.volume);
    let size = volumes::larger(&of.volume).to_string();
    let mut change = Change::new(
        words::GROW_TITLE,
        words::GROW_INTRO,
        vec![field("volume-size", words::GROW_FIELD, size)],
        words::GROW,
        Box::new(move |values, cx| {
            let edit = VolumeEdit {
                manager: None,
                name: None,
                size_bytes: Some(
                    volumes::growth(&values.text[0], &of.volume).map_err(|error| error.at(0))?,
                ),
            };
            of.edit(edit, cx)
        }),
    );
    change.describe = errors::describe_volume_change;
    open(change, note, window, cx);
}

/// Opens the dialog that gives a volume another name.
pub fn rename(of: Subject, window: &mut Window, cx: &mut App) {
    let now = volumes::given_name(&of.volume).unwrap_or_default();
    let mut change = Change::new(
        words::RENAME_TITLE,
        words::RENAME_INTRO,
        vec![field("volume-name", words::NAME_FIELD, now.into())],
        words::RENAME,
        Box::new(move |values, cx| {
            let edit = VolumeEdit {
                manager: None,
                name: Some(volumes::new_name(&values.text[0]).map_err(|error| error.at(0))?),
                size_bytes: None,
            };
            of.edit(edit, cx)
        }),
    );
    change.describe = errors::describe_volume_change;
    open(change, Vec::new(), window, cx);
}

/// Opens the dialog that removes a volume with everything in it. It removes
/// only the version that was read: with any other, something may have used the
/// volume and saved more in it than the dialog says. `newest` has to give none
/// for a volume that something uses by now.
pub fn remove(of: Subject, window: &mut Window, cx: &mut App) {
    let removal = kit::Removal {
        name: of.name.clone(),
        lost: words::removing(&of.volume),
        kept: Some(words::SNAPSHOTS_STAY),
    };
    let mut form = Form {
        note: vec![words::size(&of.volume)],
        ..Form::default()
    };
    let mut change = Change::new(
        words::REMOVE_TITLE,
        words::REMOVE_INTRO,
        Vec::new(),
        words::REMOVE,
        Box::new(move |_, cx| {
            let (version, reload) = (of.version(cx)?, of.reload.clone());
            if version != of.volume.version {
                return Err(errors::REOPEN_CHANGED);
            }
            api::delete_volume(of.place(), version, move |cx| reload(cx), cx)
        }),
    )
    .losing_data(removal, &mut form);
    change.describe = errors::describe_volume_removal;
    change_dialog::open_versioned(change, form, window, cx);
}
