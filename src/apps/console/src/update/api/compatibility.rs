//! Finds out why an installation answers in a way the Console does not expect:
//! whether it is older or newer. It reads the contract that the installation
//! publishes, `getOpenApi`, only after such an answer. While there is a
//! difference it looks again, because either side can be updated meanwhile.

use std::{collections::BTreeSet, time::Duration};

use canaveral_sdk::{CanaveralClient, Error, ErrorCode};
use gpui_kit::Context;
use serde_json::Value;

use super::Session;
use crate::{
    bridge,
    model::{compatibility::Compatibility, route::Route},
};

/// How long a new difference is believed before the contract is read again. The
/// contract is large, so the wait doubles while nothing changes, up to
/// [`LONGEST`].
const AGAIN: Duration = Duration::from_secs(60);
const LONGEST: Duration = Duration::from_secs(15 * 60);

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

/// The operation without which a screen, or the list it belongs to, has
/// nothing to show.
fn reads(route: Route) -> Option<&'static str> {
    let operation = match route {
        Route::ProjectCharts(..) => return Some(CanaveralClient::GET_SERVICE_METRICS.operation_id),
        Route::ProjectLogs(..) => return Some(CanaveralClient::GET_SERVICE_LOGS.operation_id),
        _ => route.parent(),
    };
    let operation = match operation {
        Route::Installation => CanaveralClient::GET_INSTALLATION,
        Route::Organisations => CanaveralClient::LIST_ORGANISATIONS,
        Route::Nodes | Route::ClusterSummary => CanaveralClient::LIST_NODES,
        Route::Placement => CanaveralClient::EXPLAIN_PLACEMENT,
        Route::Settings => CanaveralClient::LIST_SETTINGS,
        Route::Projects => CanaveralClient::LIST_PROJECTS,
        Route::Services => CanaveralClient::LIST_SERVICES,
        Route::VirtualMachines => CanaveralClient::LIST_VMS,
        Route::Queue => CanaveralClient::LIST_EPHEMERAL,
        Route::Limits => CanaveralClient::GET_PROJECT_EPHEMERAL_POLICY,
        Route::Routes => CanaveralClient::LIST_ROUTES,
        Route::Databases => CanaveralClient::LIST_DATABASES,
        Route::Dashboard => CanaveralClient::LIST_SHOWN_APPS,
        // The Console's own, and what signing in reads.
        _ => return None,
    };
    Some(operation.operation_id)
}

/// What the installation offers, or `None` when that is not known.
fn offered(contract: Result<Value, Error>) -> Option<BTreeSet<String>> {
    let offered = match contract {
        Ok(contract) => operations(&contract),
        // Older than the contract itself: only that much is certain.
        Err(error) if error.status() == Some(404) => canaveral_sdk::routes()
            .map(|route| route.operation_id.to_owned())
            .filter(|id| id != CanaveralClient::GET_OPEN_API.operation_id)
            .collect(),
        Err(_) => return None,
    };
    (!offered.is_empty()).then_some(offered)
}

impl Session {
    /// How the installation differs from this Console, once an answer gave a
    /// reason to look.
    pub fn compatibility(&self) -> Option<&Compatibility> {
        self.compatibility.as_ref()
    }

    /// How often a difference went away or became another one. A read that
    /// failed because of a difference is worth another try after that.
    pub(super) fn changes(&self) -> u64 {
        self.changes
    }

    pub(super) fn forget_comparison(&mut self) {
        self.compatibility = None;
        self.compared = false;
        self.comparing = None;
    }

    /// Looks at the installation's contract when `error` could come from
    /// another version of it, and then returns [`Self::changes`].
    pub(super) fn suspect(
        &mut self,
        error: &Error,
        listed: bool,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        if !suspicious(error, listed) || self.state.me().is_none() {
            return None;
        }
        if let Some(client) = self.client.clone().filter(|_| !self.compared) {
            self.compared = true;
            self.comparing = Some(cx.spawn(async move |this, cx| {
                let mut wait = AGAIN;
                loop {
                    let client = client.clone();
                    let contract = this.update(cx, |_, cx| {
                        bridge::run(cx, async move {
                            Ok::<_, Error>(client.get_open_api().await?.data)
                        })
                    });
                    let Ok(contract) = contract else { return };
                    wait = match offered(contract.await) {
                        Some(offered) => {
                            match this.update(cx, |this, cx| this.compare(&offered, cx)) {
                                Ok(Some(true)) => (wait * 2).min(LONGEST),
                                Ok(Some(false)) => AGAIN,
                                Ok(None) | Err(_) => return,
                            }
                        }
                        // It may be restarting, perhaps for an update.
                        None => AGAIN,
                    };
                    cx.background_executor().timer(wait).await;
                }
            }));
        }
        Some(self.changes)
    }

    /// Whether the installation still differs in the same way, or `None` when it
    /// does not differ and need not be looked at again.
    fn compare(&mut self, offered: &BTreeSet<String>, cx: &mut Context<Self>) -> Option<bool> {
        let known = canaveral_sdk::routes().map(|route| route.operation_id);
        let found =
            Some(Compatibility::compare(known, offered, reads)).filter(Compatibility::differs);
        let differs = found.is_some();
        let same = self.compatibility == found;
        if !same {
            if self.compatibility.is_some() {
                self.changes += 1;
                self.compared = differs;
            }
            self.compatibility = found;
            cx.notify();
        }
        differs.then_some(same)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_screen_reads_an_operation_that_the_sdk_has() {
        for operation in Route::all().filter_map(reads) {
            assert!(
                canaveral_sdk::routes().any(|route| route.operation_id == operation),
                "{operation}"
            );
        }
    }

    #[test]
    fn every_screen_but_the_consoles_own_names_what_it_reads() {
        for route in Route::all() {
            let own = matches!(
                route,
                Route::Connection | Route::Account | Route::Appearance | Route::Invitations
            );
            assert_eq!(reads(route).is_none(), own, "{route:?}");
        }
    }
}
