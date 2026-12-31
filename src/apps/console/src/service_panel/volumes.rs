//! The buttons that give a service a volume.

use canaveral_sdk::types::{PermanentState, ServiceResource, VmResource, VolumeResource};
use gpui_kit::{AnyElement, App, Context, IntoElement};

use super::ServicePanel;
use crate::{
    kit,
    model::{
        errors,
        errors::Wording,
        text::volume_use as words,
        volume_use::{self, Around, Offer},
    },
    screens::new_volume::{self, Machine},
};

impl ServicePanel {
    /// What a volume is for while the service has none, then the buttons that
    /// give it one, or why there are none. Nothing before the volumes are read.
    pub(super) fn add_volume(
        &self,
        service: &ServiceResource,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let quiet =
            |id: &'static str, text: String| kit::quiet_line(id, text, cx).into_any_element();
        if service.state == PermanentState::Deleting {
            return Vec::new();
        }
        if !volume_use::takes(service) {
            return vec![quiet("one-copy", words::ONE_COPY.into())];
        }
        let volumes = self.volumes.as_ref();
        let Some(volumes) = volumes.and_then(|live| live.read(cx).state().items()) else {
            return Vec::new();
        };
        let containers = &service.spec.workload.config.containers;
        let mut parts = Vec::new();
        if containers.iter().all(|one| one.volumes.is_empty()) {
            parts.push(quiet("none", words::NONE.into()));
        }
        if volume_use::writers(service).is_empty() {
            parts.push(quiet("full", words::full(containers.len() > 1)));
            return parts;
        }
        let unavailable = self.edit_refusal(service, cx);
        let enabled = unavailable.is_none();
        let name = |label| {
            unavailable
                .as_ref()
                .map(|why| super::model::text::disabled(label, why))
        };
        let mut actions = Vec::new();
        match self.machine(service, volumes, cx) {
            Ok(_) => {
                // Chosen again when it is pressed: the machines go on changing.
                let create = cx.listener(|this, _, window, cx| this.new_volume(window, cx));
                let create =
                    kit::action("new-volume", words::NEW, name(words::NEW), enabled, create);
                actions.push(create.into_any_element());
            }
            Err(why) => parts.push(quiet("no-machine", format!("{} {}", why.what, why.then))),
        }
        // Without the virtual machines it is not known which volumes are free.
        let vms = self.vms.as_ref();
        let vms = vms.and_then(|live| live.read(cx).state().items());
        let offers = vms.map_or_else(Vec::new, |vms| self.offers(service, vms, cx));
        if !offers.is_empty() {
            let give = cx.listener(move |this, _, window, cx| {
                let offers = offers.clone();
                this.service
                    .update(cx, |service, cx| service.give_volume(offers, window, cx));
            });
            let give = kit::action("use-volume", words::USE, name(words::USE), enabled, give);
            actions.push(give.into_any_element());
        }
        if !actions.is_empty() {
            parts.push(kit::row("add-volume", actions).into_any_element());
        }
        parts
    }

    /// The volumes that the service can have, when `vms` are the virtual
    /// machines of the project. None while something of it is not known.
    pub(super) fn offers(
        &self,
        service: &ServiceResource,
        vms: &[VmResource],
        cx: &App,
    ) -> Vec<Offer> {
        let volumes = self.volumes.as_ref();
        let volumes = volumes.and_then(|live| live.read(cx).state().items());
        let services = self.services.read(cx).state().items();
        let (Some(volumes), Some(services)) = (volumes, services) else {
            return Vec::new();
        };
        let around = Around {
            volumes,
            services,
            vms,
            nodes: self.service.read(cx).nodes(cx),
        };
        let mut offers = around.offers(service);
        match &self.database_volumes {
            Some(Some(database_volumes)) => {
                offers.retain(|offer| !database_volumes.contains(&offer.id));
            }
            Some(None) => offers.clear(),
            None => (),
        }
        offers
    }

    /// The machine for a new volume, or those to choose from.
    fn machine(
        &self,
        service: &ServiceResource,
        volumes: &[VolumeResource],
        cx: &App,
    ) -> Result<Machine, Wording> {
        let nodes = self.service.read(cx).nodes(cx);
        if let Some(id) = volume_use::place(service, volumes, nodes)? {
            let node = nodes.iter().find(|node| node.id == id);
            return Ok(Machine::Known(id, node.map(|node| node.name.clone())));
        }
        if nodes.is_empty() {
            return Err(errors::VOLUME_NEEDS_MACHINE);
        }
        let nodes = nodes.iter();
        let nodes =
            nodes.filter(|node| volume_use::holds(node) && volume_use::suits(node, service));
        let machines: Vec<_> = nodes.map(|node| (node.id, node.name.clone())).collect();
        if machines.is_empty() {
            return Err(errors::NO_MACHINE_HOLDS);
        }
        Ok(Machine::Choose(machines))
    }

    fn new_volume(&mut self, window: &mut gpui_kit::Window, cx: &mut Context<Self>) {
        let Some((service, _)) = self.service.read(cx).known(cx) else {
            return;
        };
        let volumes = self.volumes.as_ref();
        let Some(volumes) = volumes.and_then(|live| live.read(cx).state().items()) else {
            return;
        };
        let Ok(machine) = self.machine(&service, volumes, cx) else {
            return;
        };
        let (organisation, project, _) = self.place;
        let reading = self.service.read(cx).service().clone();
        let service = self.service.downgrade();
        let made: new_volume::Made = Box::new(move |offer, window, cx| {
            let _ = service.update(cx, |service, cx| {
                service.give_new_volume(offer, window, cx);
            });
        });
        let dialog = new_volume::create((organisation, project), machine, made, window, cx);
        let panel = cx.weak_entity();
        dialog.update(cx, |dialog, cx| {
            dialog.follow_empty_choice(
                &reading,
                "volume-machine",
                move |read, cx| {
                    let panel = panel.upgrade()?;
                    let panel = panel.read(cx);
                    let service = &read.state().loaded()?.resource;
                    let volumes = panel.volumes.as_ref()?.read(cx).state().items()?;
                    match panel.machine(service, volumes, cx).ok()? {
                        Machine::Known(id, _) => Some(id.to_string()),
                        Machine::Choose(_) => None,
                    }
                },
                cx,
            );
        });
    }
}
