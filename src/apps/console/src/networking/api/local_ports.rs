//! Ports of private services that are open on this computer. The application
//! keeps them, so one stays open when the person goes to another screen, and
//! closes when they close it, sign out or change to another account.
//!
//! A screen opens a port, observes [`LocalPorts`] and shows the state:
//!
//! ```no_run
//! use canaveral_console::api::{open_local_port, LocalPortState, LocalPorts, Place};
//! use canaveral_console::model::errors::Wording;
//! use gpui_kit::App;
//!
//! /// What a button on the service does.
//! fn connect(service: Place, cx: &mut App) -> Result<(), Wording> {
//!     open_local_port(service, "http", 8080, cx)
//! }
//!
//! /// The line under that button.
//! fn line(service: Place, cx: &App) -> String {
//!     match LocalPorts::global(cx).read(cx).state(service, "http") {
//!         None => "Not open on this computer".into(),
//!         Some(LocalPortState::Opening) => "Opening…".into(),
//!         Some(LocalPortState::Open { address, waiting: None }) => {
//!             format!("Open http://{address} in your browser")
//!         }
//!         Some(LocalPortState::Open { waiting: Some(why), .. }) => why.what.to_string(),
//!         Some(LocalPortState::Closed(why)) => format!("{} {}", why.what, why.then),
//!     }
//! }
//! ```

use std::{collections::HashMap, net::SocketAddr};

use canaveral_sdk::{
    types::Id, CanaveralClient, Error, LocalPort, LocalPortError, LocalPortEvent,
    ServicePortAddress,
};
use gpui_kit::{App, AppContext as _, Context, Entity, Global, Task};

use super::{
    changes::{client, report},
    permanent::Place,
    Session,
};
use crate::{
    bridge,
    model::{
        errors::{self, Wording},
        session as model,
    },
};

/// Where a port stands.
#[derive(Clone, Debug, PartialEq)]
pub enum LocalPortState {
    Opening,
    /// Programs on this computer reach the service at `address`.
    Open {
        address: SocketAddr,
        /// Why no copy can be reached now. New connections keep trying.
        waiting: Option<Wording>,
    },
    /// The port did not open, or the person may no longer use it. Opening it
    /// again tries again.
    Closed(Wording),
}

struct Entry {
    state: LocalPortState,
    /// Owns the port. Dropping it closes the port and its connections.
    _task: Task<()>,
}

/// Every service port that this run of the application opened, until it is
/// closed.
#[derive(Default)]
pub struct LocalPorts {
    /// By service and name of the port.
    entries: HashMap<(Place, String), Entry>,
    owner: Option<Owner>,
}

/// The installation and the account that the ports belong to.
type Owner = (String, Id);

struct LocalPortsGlobal(Entity<LocalPorts>);

impl Global for LocalPortsGlobal {}

pub(super) fn init(cx: &mut App) {
    let ports = cx.new(|cx| {
        cx.observe(&Session::global(cx), LocalPorts::follow)
            .detach();
        LocalPorts::default()
    });
    cx.set_global(LocalPortsGlobal(ports));
}

/// Opens the port `name` of a service on this computer: `connectService` for
/// each connection. It gets the service's own port `number`, or a free one
/// when that is taken or needs special rights. A port that is open stays as
/// it is.
pub fn open_local_port(
    service: Place,
    name: &str,
    number: u16,
    cx: &mut App,
) -> Result<(), Wording> {
    let client = client(cx)?;
    LocalPorts::global(cx).update(cx, |ports, cx| {
        ports.open(client, service, name, number, cx);
    });
    Ok(())
}

/// Closes the port and its connections.
pub fn close_local_port(service: Place, name: &str, cx: &mut App) {
    LocalPorts::global(cx).update(cx, |ports, cx| {
        if ports.entries.remove(&(service, name.to_owned())).is_some() {
            cx.notify();
        }
    });
}

impl LocalPorts {
    pub fn global(cx: &App) -> Entity<Self> {
        cx.global::<LocalPortsGlobal>().0.clone()
    }

    /// Where the port `name` of a service stands. `None` when nobody opened
    /// it.
    pub fn state(&self, service: Place, name: &str) -> Option<&LocalPortState> {
        self.entries
            .get(&(service, name.to_owned()))
            .map(|entry| &entry.state)
    }

    fn open(
        &mut self,
        client: CanaveralClient,
        service: Place,
        name: &str,
        number: u16,
        cx: &mut Context<Self>,
    ) {
        let key = (service, name.to_owned());
        if matches!(
            self.state(service, name),
            Some(LocalPortState::Opening | LocalPortState::Open { .. })
        ) {
            return;
        }
        let session = Session::global(cx).read(cx);
        let epoch = session.epoch();
        self.owner = owner(session);
        let address = ServicePortAddress {
            organisation_id: service.0,
            project_id: service.1,
            service_id: service.2,
            port_name: name.to_owned(),
        };
        let opening = bridge::run(cx, open(client, address, number));
        let entry = key.clone();
        let task = cx.spawn(async move |this, cx| {
            let set = |state, cx: &mut gpui_kit::AsyncApp| {
                let _ = this.update(cx, |this, cx| {
                    if let Some(entry) = this.entries.get_mut(&entry) {
                        entry.state = state;
                        cx.notify();
                    }
                });
            };
            let refused = |error: Error, cx: &mut gpui_kit::AsyncApp| {
                set(LocalPortState::Closed(errors::describe(&error)), cx);
                cx.update(|cx| {
                    // What ended may be an earlier sign-in of this person.
                    if Session::global(cx).read(cx).epoch() == epoch {
                        report(&error, cx);
                    }
                });
            };
            let mut port = match opening.await {
                Ok(port) => port,
                Err(LocalPortError::Refused(error)) => return refused(error, cx),
                Err(LocalPortError::Listen(_)) => {
                    return set(LocalPortState::Closed(errors::NO_LOCAL_PORT), cx)
                }
            };
            let address = port.address();
            let open = |waiting| LocalPortState::Open { address, waiting };
            set(open(None), cx);
            while let Some(event) = port.event().await {
                match event {
                    LocalPortEvent::Waiting(error) => set(open(Some(errors::describe(&error))), cx),
                    LocalPortEvent::Connected => set(open(None), cx),
                    LocalPortEvent::Ended(error) => return refused(error, cx),
                }
            }
        });
        self.entries.insert(
            key,
            Entry {
                state: LocalPortState::Opening,
                _task: task,
            },
        );
        cx.notify();
    }

    /// Closes every port once somebody else, or nobody, is signed in. While
    /// the Console reads the session again, or cannot reach the installation,
    /// the ports stay.
    fn follow(&mut self, session: Entity<Session>, cx: &mut Context<Self>) {
        let session = session.read(cx);
        let stay = match session.state() {
            model::Session::Connecting => true,
            model::Session::SignedIn(_) => owner(session) == self.owner,
            _ => {
                session.is_reconnecting()
                    && self
                        .owner
                        .as_ref()
                        .is_some_and(|(address, _)| address == session.address())
            }
        };
        if !stay && !self.entries.is_empty() {
            self.entries.clear();
            cx.notify();
        }
    }
}

fn owner(session: &Session) -> Option<Owner> {
    let me = session.state().me()?;
    Some((session.address().to_owned(), me.account.id))
}

/// Opens the port on the service's own number, or on a free one.
async fn open(
    client: CanaveralClient,
    address: ServicePortAddress,
    number: u16,
) -> Result<LocalPort, LocalPortError> {
    if number >= 1024 {
        match LocalPort::open(client.clone(), address.clone(), number).await {
            Err(LocalPortError::Listen(_)) => {}
            opened => return opened,
        }
    }
    LocalPort::open(client, address, 0).await
}
