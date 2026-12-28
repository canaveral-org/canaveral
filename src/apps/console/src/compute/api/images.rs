//! Looks up an image by the name that people type, before a service is made
//! of it.

use canaveral_sdk::{
    types::{Id, ImageLookup},
    LookupImageOptions,
};
use gpui_kit::{App, Task};

use super::{
    changes::{client, report},
    live,
};
use crate::{
    bridge,
    model::errors::{self, Wording},
};

/// The image that `name` means now, and the machines it is for:
/// `lookupImage`. Dropping the task gives the answer up.
pub fn lookup_image(
    (organisation, project): (Id, Id),
    name: &str,
    cx: &mut App,
) -> Task<Result<ImageLookup, Wording>> {
    let client = match client(cx) {
        Ok(client) => client,
        Err(wording) => return Task::ready(Err(wording)),
    };
    let image = name.to_owned();
    let call = client.lookup_image(organisation, project, LookupImageOptions { image });
    let answer = bridge::run(cx, call.send());
    cx.spawn(async move |cx| {
        let answer = answer.await.and_then(|response| {
            serde_json::from_value(response.data).map_err(|_| live::invalid(response.status))
        });
        answer.map_err(|error| {
            cx.update(|cx| report(&error, cx));
            errors::describe_service_change(&error)
        })
    })
}
