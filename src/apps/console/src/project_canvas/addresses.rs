//! A public address can change its destination after a port has been chosen.

use std::collections::{BTreeMap, BTreeSet};

use canaveral_sdk::types::{
    Id, PermanentRouteConfigBackend as Backend, PermanentRouteConfigBackendService, RouteResource,
};
use gpui_kit::{Context, Window};

use super::{
    applying::Send,
    map::{Line, Thing},
    progress::{Confirmation, Observation},
    screen::ProjectCanvas,
    text,
};
use crate::{
    api::{self, MutationId, MutationState, Mutations},
    canvas::ConnectionId,
    model::errors::{self, Wording},
    screens::change_dialog::{self, Change, ChoiceSpec, Form},
};

#[derive(Clone, Debug)]
pub(crate) struct AddressLink {
    pub address: Id,
    before: Backend,
    to: PermanentRouteConfigBackendService,
}

impl AddressLink {
    pub(super) fn line(&self) -> Line {
        Line {
            from: Thing::Route(self.address),
            to: Thing::Service(self.to.service_id),
        }
    }

    fn wanted(&self) -> Backend {
        Backend::Service(self.to.clone())
    }

    pub(super) fn destination(&self) -> (Id, &str) {
        (self.to.service_id, &self.to.port)
    }

    pub(super) fn read(record: &str) -> Option<Self> {
        let body = record.strip_prefix("address ")?;
        let (address, before, to) = serde_json::from_str(body).ok()?;
        Some(Self {
            address,
            before,
            to,
        })
    }

    pub(super) fn written(&self) -> String {
        let body = serde_json::to_string(&(self.address, &self.before, &self.to))
            .expect("address destinations can be encoded");
        format!("address {body}\n")
    }
}

pub(super) enum State {
    Draft,
    Sent(MutationId, u64),
    Reading(Confirmation),
    Failed(String),
    Conflict(Backend),
}

pub(super) struct Draft {
    pub link: AddressLink,
    pub state: State,
}

impl Draft {
    pub(super) fn busy(&self) -> bool {
        matches!(self.state, State::Sent(..))
            || matches!(self.state, State::Reading(read) if !read.expired)
    }
}

pub(super) fn destination(backend: &Backend, service_name: impl FnOnce(Id) -> String) -> String {
    match backend {
        Backend::Service(to) => text::address_destination(&service_name(to.service_id), &to.port),
        Backend::Environment(to) => text::environment(to.port),
    }
}

impl ProjectCanvas {
    fn address(&self, id: Id) -> Option<&RouteResource> {
        self.known_things()?
            .routes
            .iter()
            .find(|route| route.id == id)
    }

    fn address_ports(&self, service: Id) -> BTreeSet<String> {
        self.service_of(service)
            .iter()
            .flat_map(|service| &service.spec.workload.config.containers)
            .flat_map(|container| &container.ports)
            .map(|port| port.name.clone())
            .collect()
    }

    /// Returns true for an address line, including when no published port can
    /// take it. Until a port is chosen the dashed line is only a preview.
    pub(super) fn choose_address_port(
        &mut self,
        connection: ConnectionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let line = self.on_blocks(cx, |blocks, canvas| blocks.address_line(connection, canvas));
        let Some(Some(
            line @ Line {
                from: Thing::Route(address),
                to: Thing::Service(service),
            },
        )) = line
        else {
            return false;
        };
        let route = self.address(address);
        let ports: Vec<_> = self.address_ports(service).into_iter().collect();
        let previous = route.map(|route| route.spec.workload.config.backend.clone());
        self.on_blocks(cx, |blocks, canvas| {
            blocks.withdraw_binding(line, false, canvas);
        });
        let Some(before) = previous.filter(|_| self.can_change(cx)) else {
            return true;
        };
        if ports.is_empty() {
            crate::kit::announce(text::SERVICE_HAS_NO_PORT, cx);
            return true;
        }
        let choices = ports
            .iter()
            .map(|name| (name.clone(), name.clone()))
            .collect();
        let selected = (ports.len() == 1).then_some(0);
        let form = Form {
            choices: vec![ChoiceSpec {
                id: "port",
                name: text::PORT,
                options: choices,
                selected,
            }],
            ..Form::default()
        };
        let change = Change::new(
            text::CHOOSE_ADDRESS_PORT,
            text::ADDRESS_WAITS,
            Vec::new(),
            text::ADD_TO_CHANGES,
            Box::new(move |values, cx| {
                let port = values
                    .choices
                    .first()
                    .copied()
                    .flatten()
                    .and_then(|index| ports.get(index))
                    .ok_or(errors::CHOICE_MISSING)?;
                let to = PermanentRouteConfigBackendService {
                    kind: "service".into(),
                    service_id: service,
                    port: port.clone(),
                };
                let link = AddressLink {
                    address,
                    before: before.clone(),
                    to,
                };
                if change_dialog::collect_canvas_address(link, cx) {
                    return Err(errors::NOTHING_CHANGED);
                }
                Err(errors::REOPEN_CHANGED)
            }),
        );
        change_dialog::open_form(change, form, None, window, cx);
        true
    }

    pub(crate) fn stage_address_link(
        &mut self,
        link: AddressLink,
        cx: &mut Context<Self>,
    ) -> Result<(), Wording> {
        let now = self.address(link.address).ok_or(errors::REOPEN_CHANGED)?;
        if !self.can_change(cx)
            || self
                .map(cx)
                .managed
                .contains_key(&Thing::Route(link.address))
            || now.spec.workload.config.backend != link.before
            || !self
                .address_ports(link.to.service_id)
                .contains(&link.to.port)
        {
            return Err(errors::REOPEN_CHANGED);
        }
        if link.wanted() == link.before {
            return Err(errors::NOTHING_CHANGED);
        }
        if let Some(earlier) = self.waiting.addresses.get(&link.address) {
            if earlier.busy() {
                return Err(errors::REOPEN_CHANGED);
            }
            let line = earlier.link.line();
            self.on_blocks(cx, |blocks, canvas| {
                blocks.withdraw_binding(line, false, canvas);
            });
        }
        let address = link.address;
        self.waiting.addresses.insert(
            address,
            Draft {
                link,
                state: State::Draft,
            },
        );
        self.draw(cx);
        self.reveal_thing(Thing::Route(address), cx);
        Ok(())
    }

    pub(super) fn take_back_address(&mut self, address: Id, cx: &mut Context<Self>) {
        let Some(draft) = self
            .waiting
            .addresses
            .get(&address)
            .filter(|draft| !matches!(draft.state, State::Sent(..)))
        else {
            return;
        };
        let line = draft.link.line();
        self.waiting.addresses.remove(&address);
        self.release_taken_back(Thing::Route(address), cx);
        self.on_blocks(cx, |blocks, canvas| {
            blocks.withdraw_binding(line, false, canvas);
        });
        self.draw(cx);
    }

    pub(super) fn keep_my_address(&mut self, address: Id, cx: &mut Context<Self>) {
        let Some(draft) = self.waiting.addresses.get_mut(&address) else {
            return;
        };
        if let State::Conflict(other) = &draft.state {
            draft.link.before = other.clone();
            draft.state = State::Draft;
            self.draw(cx);
        }
    }

    pub(super) fn follow_addresses(&mut self, cx: &mut Context<Self>) {
        let Some(things) = self.known_things() else {
            return;
        };
        if self.waiting.addresses.is_empty() || self.is_lost() {
            return;
        }
        let backends: BTreeMap<_, _> = things
            .routes
            .iter()
            .map(|route| {
                (
                    route.id,
                    (route.version, route.spec.workload.config.backend.clone()),
                )
            })
            .collect();
        let mut conflicts = Vec::new();
        self.waiting.addresses.retain(|address, draft| {
            if matches!(draft.state, State::Sent(..)) {
                return true;
            }
            let Some((version, current)) = backends.get(address) else {
                draft.state = State::Failed(text::NOTHING_TO_CHANGE.into());
                return true;
            };
            let wanted = *current == draft.link.wanted();
            if let State::Reading(read) = draft.state {
                match read.receipt.observe(Some(*version), wanted) {
                    Observation::Wait => return true,
                    Observation::Seen => return false,
                    Observation::Conflict => conflicts.push(*address),
                    Observation::Dropped => unreachable!("the address is known"),
                }
                draft.state = State::Conflict(current.clone());
                return true;
            }
            if wanted {
                return false;
            }
            if *current != draft.link.before {
                draft.state = State::Conflict(current.clone());
            }
            true
        });
        for address in conflicts {
            self.release_failed(Thing::Route(address), cx);
        }
        let lines: Vec<_> = self
            .waiting
            .addresses
            .values()
            .filter(|draft| !draft.busy())
            .map(|draft| draft.link.line())
            .collect();
        self.on_blocks(cx, |blocks, canvas| {
            for line in lines {
                let _ = blocks.stage_binding(line, false, canvas);
            }
        });
    }

    pub(super) fn deploy_addresses(&mut self, cx: &mut Context<Self>) {
        let links: Vec<_> = self
            .waiting
            .addresses
            .values()
            .filter(|draft| {
                (matches!(draft.state, State::Draft | State::Failed(_))
                    || matches!(draft.state, State::Reading(read) if read.expired))
                    && !self.removing(Thing::Route(draft.link.address))
                    && !self.removing(Thing::Service(draft.link.destination().0))
            })
            .map(|draft| draft.link.clone())
            .collect();
        for link in links {
            if !self.start_request(Send::Address(link.address), cx) {
                continue;
            }
            let before = self.address(link.address).map_or(0, |route| route.version);
            let state = match self.send_address_link(&link, cx) {
                Ok(id) => {
                    self.track_receipt(id, Thing::Route(link.address), before, false, cx);
                    State::Sent(id, before)
                }
                Err(why) => {
                    self.release_failed(Thing::Route(link.address), cx);
                    State::Failed(why.what.to_string())
                }
            };
            self.waiting.addresses.get_mut(&link.address).unwrap().state = state;
        }
    }

    fn send_address_link(
        &mut self,
        link: &AddressLink,
        cx: &mut Context<Self>,
    ) -> Result<MutationId, Wording> {
        let things = self.known_things().ok_or(errors::REOPEN_CHANGED)?;
        let route = self.address(link.address).ok_or(errors::REOPEN_CHANGED)?;
        if route.spec.workload.config.backend != link.before
            || !self
                .address_ports(link.to.service_id)
                .contains(&link.to.port)
        {
            return Err(errors::REOPEN_CHANGED);
        }
        let before = things
            .route_specs
            .get(&link.address)
            .ok_or(errors::REOPEN_CHANGED)?
            .clone();
        let version = self
            .revision_of(Thing::Route(link.address))
            .ok_or(errors::REOPEN_CHANGED)?;
        let (organisation, project) = self.project_place();
        let things = self.things().downgrade();
        let reload = move |cx: &mut gpui_kit::App| {
            let _ = things.update(cx, |things, cx| things.reload(cx));
        };
        api::link_canvas_address(
            (organisation, project, link.address),
            version,
            before,
            &link.to,
            reload,
            cx,
        )
    }

    pub(super) fn settle_addresses(&mut self, cx: &mut Context<Self>) -> bool {
        let mutations = Mutations::global(cx);
        let mut changed = false;
        let mut uncertain = false;
        let mut failed = Vec::new();
        let active = self.during_deploy();
        for draft in self.waiting.addresses.values_mut() {
            let State::Sent(id, before) = draft.state else {
                continue;
            };
            draft.state = match mutations.read(cx).state(id) {
                Some(MutationState::Sending) => continue,
                Some(MutationState::Failed(error)) if errors::answer_was_lost(error) => {
                    uncertain = true;
                    State::Failed(text::ANSWER_LOST.into())
                }
                Some(MutationState::Failed(error)) => {
                    State::Failed(errors::describe_change(error).what.to_string())
                }
                outcome => {
                    let written = match outcome {
                        Some(MutationState::Done(answer)) => answer["version"].as_u64(),
                        _ => None,
                    }
                    .unwrap_or_else(|| before.saturating_add(1));
                    self.waiting
                        .own_versions
                        .insert(Thing::Route(draft.link.address), (before, written));
                    State::Reading(Confirmation::new(written, active))
                }
            };
            if let State::Failed(why) = &draft.state {
                failed.push((draft.link.address, why.clone()));
            }
            let result = mutations.read(cx).state(id).cloned();
            super::progress::arrived(id, result.as_ref(), cx);
            mutations.update(cx, |mutations, _| mutations.forget(id));
            changed = true;
        }
        for (id, _) in failed {
            self.release_failed(Thing::Route(id), cx);
        }
        if changed {
            self.draw(cx);
        }
        uncertain
    }
}
