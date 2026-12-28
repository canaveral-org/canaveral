//! Finds out why an installation answers in a way the Console does not expect:
//! whether it is older or newer. It reads the contract that the installation
//! publishes, `getOpenApi`, only after such an answer, and once per sign-in.

use std::collections::BTreeSet;

use canaveral_sdk::{Error, ErrorCode};
use gpui_kit::Context;
use serde_json::Value;

use super::Session;
use crate::{bridge, model::compatibility::Compatibility};

/// Whether another version could be the reason. `listed` is a read that every
/// installation of this version answers, so it cannot be about a missing thing.
pub(super) fn suspicious(error: &Error, listed: bool) -> bool {
    match (error, error.code()) {
        (Error::InvalidResponse(error), _) => (200..300).contains(&error.status),
        (_, Some(ErrorCode::NotFound)) => listed,
        (_, Some(ErrorCode::MethodNotAllowed)) => true,
        (_, Some(code)) => !ErrorCode::KNOWN.contains(code),
        _ => false,
    }
}

/// The operations that a contract lists.
fn operations(contract: &Value) -> BTreeSet<String> {
    let paths = contract["paths"].as_object().into_iter().flatten();
    paths
        .filter_map(|(_, path)| path.as_object())
        .flat_map(|path| path.values())
        .filter_map(|operation| operation["operationId"].as_str())
        .map(str::to_owned)
        .collect()
}

impl Session {
    /// How the installation differs from this Console, once an answer gave a
    /// reason to look.
    pub fn compatibility(&self) -> Option<&Compatibility> {
        self.compatibility.as_ref()
    }

    /// Looks at the installation's contract when `error` could come from
    /// another version of it.
    pub(super) fn suspect(&mut self, error: &Error, listed: bool, cx: &mut Context<Self>) {
        if self.compared == Some(self.epoch) || !suspicious(error, listed) {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        self.compared = Some(self.epoch);
        let epoch = self.epoch;
        let contract = bridge::run(cx, async move {
            Ok::<_, Error>(client.get_open_api().await?.data)
        });
        self.comparing = Some(cx.spawn(async move |this, cx| {
            let offered = match contract.await {
                Ok(contract) => operations(&contract),
                // Older than the contract itself: only that much is certain.
                Err(error) if error.status() == Some(404) => canaveral_sdk::routes()
                    .map(|route| route.operation_id.to_owned())
                    .filter(|operation| operation != "getOpenApi")
                    .collect(),
                Err(_) => return,
            };
            let _ = this.update(cx, |this, cx| {
                if this.epoch != epoch || offered.is_empty() {
                    return;
                }
                let known = canaveral_sdk::routes().map(|route| route.operation_id);
                this.compatibility = Some(Compatibility::compare(known, &offered));
                cx.notify();
            });
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{compatibility::reads, route::Route};

    #[test]
    fn every_screen_reads_an_operation_that_the_sdk_has() {
        for operation in Route::all().filter_map(reads) {
            assert!(
                canaveral_sdk::routes().any(|route| route.operation_id == operation),
                "{operation}"
            );
        }
    }
}
