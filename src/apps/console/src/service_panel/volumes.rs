//! The buttons that give a service a volume.

use canaveral_sdk::types::{PermanentState, ServiceResource};
use gpui_kit::{AnyElement, App, Context, IntoElement, Styled as _};

use super::{
    look::{colors, said},
    view::answered,
    ServicePanel,
};
use crate::{
    kit,
    model::{errors, errors::Wording, text::volume_use as words, volume_use},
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
        let quiet = |id: &'static str, text: String| {
            said(id, text)
                .text_size(kit::points(12.))
                .text_color(colors(cx).quiet)
                .into_any_element()
        };
        if service.state == PermanentState::Deleting {
            return Vec::new();
        }
        if !volume_use::takes(service) {
            return vec![quiet("one-copy", words::ONE_COPY.into())];
        }
        let volumes = self.volumes.as_ref();
        let Some(volumes) = volumes.and_then(|live| answered(live.read(cx).state())) else {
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
        let enabled = self.service.read(cx).signed_in(cx);
        let mut actions = Vec::new();
        match self.machine(service, volumes, cx) {
            Ok(_) => {
                // Chosen again when it is pressed: the machines go on changing.
                let create = cx.listener(|this, _, window, cx| this.new_volume(window, cx));
                let create = kit::action("new-volume", words::NEW, None, enabled, create);
                actions.push(create.into_any_element());
            }
            Err(why) => parts.push(quiet("no-machine", format!("{} {}", why.what, why.then))),
        }
        // Without the services it is not known which volumes are free.
        let services = answered(self.services.read(cx).state());
        let offers = services.map(|services| volume_use::offers(service, volumes, services));
        if let Some(offers) = offers.filter(|offers| !offers.is_empty()) {
            let give = cx.listener(move |this, _, window, cx| {
                let offers = offers.clone();
                this.service
                    .update(cx, |service, cx| service.give_volume(offers, window, cx));
            });
            let give = kit::action("use-volume", words::USE, None, enabled, give);
            actions.push(give.into_any_element());
        }
        if !actions.is_empty() {
            parts.push(kit::row("add-volume", actions).into_any_element());
        }
        parts
    }

    /// The machine for a new volume, or those to choose from.
    fn machine(
        &self,
        service: &ServiceResource,
        volumes: &[canaveral_sdk::types::VolumeResource],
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
        let nodes = nodes.iter().filter(|node| volume_use::holds(node));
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
        let Some(volumes) = volumes.and_then(|live| answered(live.read(cx).state())) else {
            return;
        };
        let Ok(machine) = self.machine(&service, volumes, cx) else {
            return;
        };
        let (organisation, project, _) = self.place;
        let service = self.service.downgrade();
        let made: new_volume::Made = Box::new(move |offer, window, cx| {
            let _ = service.update(cx, |service, cx| {
                service.give_volume(vec![offer], window, cx);
            });
        });
        new_volume::create((organisation, project), machine, made, window, cx);
    }
}
