//! What every place that shows one volume has of it: how full it is, what to
//! do when it fills up, and the dialog that makes it larger.

use std::rc::Rc;

use canaveral_sdk::types::{VolumeCondition, VolumeResource};
use gpui_kit::{div, AnyElement, App, IntoElement, ParentElement as _, Styled as _, Window};

use super::{
    change_dialog::{self, Change, Form},
    permanent::{field, Reload},
};
use crate::{
    api, kit,
    model::{
        errors,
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
    let little = space.and_then(|space| words::little_room(space.room));
    advice.extend(little.map(str::to_owned));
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
    let content = div()
        .flex()
        .flex_col()
        .gap_2()
        .children(meter)
        .children((!advice.is_empty()).then(|| kit::paragraphs("advice", advice, cx)));
    Some(content.into_any_element())
}

/// Opens the dialog that makes `volume`, called `name`, larger. It is sent on
/// the version that `newest` has by then: each report of its machine is a new
/// version, and no reason to refuse. Another size or manager is one.
pub fn grow(
    volume: &VolumeResource,
    name: &str,
    newest: Newest,
    reload: Reload,
    window: &mut Window,
    cx: &mut App,
) {
    let read = volume.clone();
    let place = (
        read.project.organisation_id,
        read.project.project_id,
        read.id,
    );
    let note = words::growing(name, volume);
    let size = volumes::larger(volume).to_string();
    let mut change = Change::new(
        words::GROW_TITLE,
        words::GROW_INTRO,
        vec![field("volume-size", words::GROW_FIELD, size)],
        words::GROW,
        Box::new(move |values, cx| {
            let bytes = volumes::growth(&values.text[0], &read)?;
            let now = newest(cx).ok_or(errors::REOPEN_CHANGED)?;
            if now.spec != read.spec || now.managed_by != read.managed_by || !volumes::grows(&now) {
                return Err(errors::REOPEN_CHANGED);
            }
            let reload = reload.clone();
            api::grow_volume(place, now.version, bytes, move |cx| reload(cx), cx)
        }),
    );
    change.describe = errors::describe_volume_growth;
    let form = Form {
        note,
        ..Form::default()
    };
    change_dialog::open_form(change, form, None, window, cx);
}
