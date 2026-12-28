//! restartService: replaces every copy of a service with its settings as they
//! are.
//!
//! A restart is the stop and the start that a person could ask for one after
//! the other, as two ordinary edits. A start that follows a stop makes new
//! copies, and a slot is not used again before its old copy has ended.
//!
//! Every machine report raises the version of a service. An edit that meets
//! such a change is tried again under the next operation ID of a row that
//! follows from the caller's ID. So a caller that repeats its request walks
//! the same row, gets the edits that were already made as they were, and makes
//! only what is missing. This also finishes a restart that ended between its
//! two edits.

use super::output::control;
use crate::api::*;
use canaveral_api::OperationId;
use std::time::Duration;

/// How often an edit is tried while the service changes underneath it.
const ATTEMPTS: u8 = 16;
/// The receipts a caller needs room for before a service is stopped: one for
/// this stop and one for each attempt to start it. A caller has a limited number
/// in a day, and without one for the start the service would stay stopped.
const ROOM: u16 = 1 + ATTEMPTS as u16;
/// How often an edit is tried again while this node cannot reach the store. By
/// then the service may be stopped, also when the stop got no answer.
const UNREACHABLE: u8 = 20;
const PAUSE: Duration = Duration::from_millis(500);

pub(in crate::api) async fn post<S: Store + 'static>(
    state: &Arc<State<S>>,
    actor: Actor,
    object: Object,
    id: Uuid,
) -> ApiResult<Response> {
    let state = Arc::clone(state);
    // A caller that gives up while others restart leaves the row.
    let alone = Arc::clone(&state.restarts).lock_owned().await;
    // One that hangs up later must not leave the service stopped.
    let version = tokio::spawn(async move {
        let _alone = alone;
        let restart = Restart {
            state: &state,
            actor,
            object,
            id,
        };
        restart.settle(true).await?;
        restart.settle(false).await
    })
    .await
    .map_err(|_| ErrorCode::Internal)??;
    let mut response = Json(json!({ "version": version })).into_response();
    set_etag(&mut response, version);
    Ok(response)
}

struct Restart<'a, S: Store> {
    state: &'a Arc<State<S>>,
    actor: Actor,
    object: Object,
    id: Uuid,
}

impl<S: Store + 'static> Restart<'_, S> {
    /// As [`Self::edit`], also while the store is out of reach for a moment.
    async fn settle(&self, stopped: bool) -> ApiResult<Version> {
        let mut unreachable = 0;
        loop {
            match self.edit(stopped).await {
                Err(crate::ApiError(ErrorCode::Unavailable, _)) if unreachable < UNREACHABLE => {
                    unreachable += 1;
                    tokio::time::sleep(PAUSE).await;
                }
                version => return version,
            }
        }
    }

    /// Stops or starts the service. Returns its version after that.
    async fn edit(&self, stopped: bool) -> ApiResult<Version> {
        for attempt in 0..ATTEMPTS {
            let mut command = self.command(stopped, attempt)?;
            let made = if stopped {
                self.state.replay_with_room(command.clone(), ROOM).await?
            } else {
                self.state.replay(command.clone()).await?
            };
            let applied = if let Some(applied) = made {
                applied
            } else {
                let service = self.service().await?;
                if service.state != PermanentState::Desired {
                    return Err(ErrorCode::PermanentBusy.into());
                }
                if service.spec.stopped() != stopped {
                    command.if_match = Some(service.version);
                    // The settings stay as their manager wrote them, so this
                    // is no drift.
                    command.mutation =
                        self.mutation(stopped, service.drift.unwrap_or(service.managed_by));
                    self.state.propose(command).await?
                } else if stopped {
                    // This very stop may have been made since the lookup, by an
                    // earlier try whose answer was late or by the same request
                    // sent twice. Otherwise nothing runs that a restart could
                    // replace.
                    self.state
                        .replay(command)
                        .await?
                        .ok_or(ErrorCode::PermanentBusy)?
                } else {
                    // Someone else started the service in between.
                    return Ok(service.version);
                }
            };
            match applied {
                Applied::PermanentVersionConflict { .. } => continue,
                Applied::PermanentReceipt { version } => return Ok(version),
                Applied::Resource(resource) => return Ok(resource.version()),
                _ => return Err(ErrorCode::Internal.into()),
            }
        }
        Err(ErrorCode::VersionConflict.into())
    }

    /// The operation of one attempt. Its ID and fingerprint are the same each
    /// time the caller repeats the request, whatever the version is by then.
    fn command(&self, stopped: bool, attempt: u8) -> ApiResult<CommandV2> {
        let restart = OperationId::RestartService.as_str();
        let step = (restart, self.object, self.id, stopped, attempt);
        let fingerprint =
            Fingerprint::of(&serde_json::to_vec(&step).map_err(|_| ErrorCode::Internal)?);
        let id = uuid::Builder::from_custom_bytes(
            fingerprint.bytes()[..16].try_into().expect("fixed length"),
        )
        .into_uuid();
        Ok(CommandV2 {
            actor: self.actor,
            at: now(),
            operation: Some(Operation { id, fingerprint }),
            if_match: None,
            mutation: self.mutation(stopped, PermanentManager::Direct),
        })
    }

    fn mutation(&self, stopped: bool, manager: PermanentManager) -> Mutation {
        Mutation::EditPermanent {
            object: self.object,
            patch: json!({"workload": {"config": {"stopped": stopped}}}),
            manager,
        }
    }

    /// The service as control knows it. A key may write a service without
    /// reading it, so this is not read as the caller. [`State::replay`] has
    /// checked by now that the caller may change it, and the caller only
    /// learns the version.
    async fn service(&self) -> ApiResult<PermanentResource> {
        let control = control(self.state).await.ok_or(ErrorCode::Unavailable)?;
        let kind = QueryKind::PermanentExecution {
            object: self.object,
            replica: 0,
        };
        match self.state.read(control, kind).await?.value {
            View::PermanentExecution(view) => Ok(view.resource),
            _ => Err(ErrorCode::Internal.into()),
        }
    }
}
