//! A page can't open a port on the computer it is shown on. This stands in
//! for the ports of the desktop app, and never has one.

use gpui_kit::{App, AppContext as _, Context, Entity, Global};

use super::Place;
use crate::model::errors::Wording;

/// Whether this Console can open the port of a private service.
pub const OPENS_PORTS: bool = false;

#[derive(Clone, Debug, PartialEq)]
pub enum LocalPortState {
    Opening,
    Open { waiting: Option<Wording> },
    Closed(Wording),
}

pub struct LocalPorts;

struct LocalPortsGlobal(Entity<LocalPorts>);

impl Global for LocalPortsGlobal {}

pub(super) fn init(cx: &mut App) {
    let ports = cx.new(|_| LocalPorts);
    cx.set_global(LocalPortsGlobal(ports));
}

pub(crate) fn open_app_port(_: Place, _: &str, _: String, _: &mut App) {}

pub fn close_local_port(_: Place, _: &str, _: &mut App) {}

impl LocalPorts {
    pub fn global(cx: &App) -> Entity<Self> {
        cx.global::<LocalPortsGlobal>().0.clone()
    }

    pub fn state(&self, _: Place, _: &str) -> Option<&LocalPortState> {
        None
    }

    pub(crate) fn keep_apps(
        &mut self,
        _: impl Fn(Place, &str) -> Option<bool>,
        _: &mut Context<Self>,
    ) -> Vec<String> {
        Vec::new()
    }
}
