use canaveral_domain_foundation::{ProjectScope, Timestamp};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

pub const CLIENT_HISTORY_DAYS: Timestamp = 90 * 24 * 60 * 60;
pub const CLIENT_HISTORY_CAP: usize = 10_000;
pub const CLIENT_HISTORY_BATCH: usize = 128;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum ClientHistoryPrincipal {
    Account(Uuid),
    ProjectKey(Uuid),
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientHistoryRow {
    pub id: Uuid,
    pub project: ProjectScope,
    pub principal: ClientHistoryPrincipal,
    pub device_id: Option<Uuid>,
    pub service_id: Uuid,
    pub port: String,
    pub started_at: Timestamp,
    pub ended_at: Option<Timestamp>,
    pub bytes_from_client: u64,
    pub bytes_to_client: u64,
    pub end_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempts: Option<std::num::NonZeroU64>,
}

impl ClientHistoryRow {
    pub fn position(&self) -> ClientHistoryPosition {
        ClientHistoryPosition {
            at: self.started_at,
            id: self.id,
        }
    }

    pub fn valid(&self) -> bool {
        let actor = match self.principal {
            ClientHistoryPrincipal::Account(id)
                if self.attempts.is_some() && self.device_id.is_none()
                    || self.attempts.is_none() && self.device_id.is_some_and(|id| !id.is_nil()) =>
            {
                id
            }
            ClientHistoryPrincipal::ProjectKey(id) if self.device_id.is_none() => id,
            _ => return false,
        };
        (self.attempts.is_none()
            || (self.ended_at.is_some()
                && self.started_at.is_multiple_of(60)
                && self.bytes_from_client == 0
                && self.bytes_to_client == 0))
            && !actor.is_nil()
            && !self.id.is_nil()
            && !self.service_id.is_nil()
            && !self.project.project_id.is_nil()
            && !self.project.organisation_id.is_nil()
            && self.started_at > 0
            && !self.port.is_empty()
            && self.port.len() <= 63
            && self
                .port
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
            && match (self.ended_at, &self.end_reason) {
                (Some(ended), Some(reason)) => {
                    ended >= self.started_at
                        && !reason.is_empty()
                        && reason.len() <= 64
                        && reason
                            .bytes()
                            .all(|byte| byte.is_ascii_lowercase() || byte == b'_')
                }
                (None, None) => self.bytes_from_client == 0 && self.bytes_to_client == 0,
                _ => false,
            }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
pub struct ClientHistoryPosition {
    pub at: Timestamp,
    pub id: Uuid,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ClientHistoryIndex {
    pub positions: Vec<ClientHistoryPosition>,
    pub discarded_through: Option<ClientHistoryPosition>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub omitted_people: BTreeMap<Uuid, Timestamp>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) retained_principals: BTreeMap<Uuid, ClientHistoryPrincipal>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(crate) evicted: BTreeSet<ClientHistoryPosition>,
}

impl ClientHistoryIndex {
    pub(crate) fn mark_omitted(&mut self, principal: ClientHistoryPrincipal, at: Timestamp) {
        if let ClientHistoryPrincipal::Account(id) = principal {
            self.omitted_people.insert(id, at);
        }
    }

    pub(crate) fn trim_omitted(&mut self, floor: Timestamp) {
        self.omitted_people.retain(|_, at| *at > floor);
        let excess = self.omitted_people.len().saturating_sub(CLIENT_HISTORY_CAP);
        if excess > 0 {
            let mut people: Vec<_> = self
                .omitted_people
                .iter()
                .map(|(id, at)| (*at, *id))
                .collect();
            people.sort_unstable();
            for (_, id) in people.into_iter().take(excess) {
                self.omitted_people.remove(&id);
            }
        }
    }

    pub(crate) fn trim_evicted(&mut self, floor: Timestamp) {
        self.evicted.retain(|position| position.at > floor);
        while self.evicted.len() > CLIENT_HISTORY_CAP {
            self.evicted.pop_first();
        }
    }

    pub(crate) fn valid(&self) -> bool {
        let valid = |position: &ClientHistoryPosition| position.at != 0 && !position.id.is_nil();
        self.positions.len() <= CLIENT_HISTORY_CAP
            && self.omitted_people.len() <= CLIENT_HISTORY_CAP
            && self.retained_principals.len() <= self.positions.len()
            && self.evicted.len() <= CLIENT_HISTORY_CAP
            && self
                .omitted_people
                .iter()
                .all(|(id, at)| !id.is_nil() && *at != 0)
            && self.positions.windows(2).all(|pair| pair[0] < pair[1])
            && self.positions.iter().all(valid)
            && self.discarded_through.as_ref().is_none_or(valid)
            && self
                .discarded_through
                .is_none_or(|floor| self.positions.first().is_none_or(|first| floor < *first))
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientHistoryPage {
    pub items: Vec<ClientHistoryRow>,
    pub next_before: Option<ClientHistoryPosition>,
    pub history_truncated: bool,
}
