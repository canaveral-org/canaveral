//! Ports of private services that are open on this computer. The application
//! keeps them, so one stays open when the person goes to another screen, and
//! closes when they close it, sign out or sign in again, also as themselves.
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
    CanaveralClient, Credentials, Error, LocalPort, LocalPortError, LocalPortEvent,
    ServicePortAddress,
};
use gpui_kit::{App, AppContext as _, Context, Entity, Global, Task};

use super::{
    Session,
    changes::{client, report},
    permanent::Place,
};
use crate::{
    bridge,
    model::{
        errors::{self, Wording},
        session as model,
    },
};

/// Whether this Console can open the port of a private service.
pub const OPENS_PORTS: bool = true;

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
    /// The dashboard app that opened this port, if any.
    app: Option<String>,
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

/// The installation and the sign-in that the ports belong to.
type Owner = (String, Credentials);

struct LocalPortsGlobal(Entity<LocalPorts>);

impl Global for LocalPortsGlobal {}

pub(super) fn init(cx: &mut App) {
    let ports = cx.new(|cx| {
        cx.observe(&Session::global(cx), LocalPorts::follow)
            .detach();
        cx.on_app_quit(|this: &mut LocalPorts, _| {
            this.entries.clear();
            std::future::ready(())
        })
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
    let client = port_client(cx)?;
    LocalPorts::global(cx).update(cx, |ports, cx| {
        ports.open(client, service, name, number, None, cx);
    });
    Ok(())
}

/// Opens the selected service port for an app and sends its loopback address
/// to the browser once the service answers.
pub(crate) fn open_app_port(service: Place, name: &str, app: String, cx: &mut App) {
    let Ok(client) = port_client(cx) else {
        return;
    };
    LocalPorts::global(cx).update(cx, |ports, cx| {
        ports.open(client, service, name, 0, Some(app), cx);
    });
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

    /// Drops dashboard connections whose tile no longer offers the port, and
    /// returns the names of their apps. `shown` tells whether an app that
    /// still offers it works. A connection that failed is forgotten when its
    /// app does not, so that the failure does not come back as a new one.
    pub(crate) fn keep_apps(
        &mut self,
        mut shown: impl FnMut(Place, &str) -> Option<bool>,
        cx: &mut Context<Self>,
    ) -> Vec<String> {
        let mut closed = Vec::new();
        let before = self.entries.len();
        self.entries.retain(|(service, name), entry| {
            let Some(app) = &entry.app else {
                return true;
            };
            let failed = matches!(entry.state, LocalPortState::Closed(_));
            let shown = shown(*service, name);
            if shown.is_none() && !failed {
                closed.push(app.clone());
            }
            shown.is_some_and(|works| works || !failed)
        });
        if self.entries.len() != before {
            cx.notify();
        }
        closed
    }

    fn open(
        &mut self,
        client: CanaveralClient,
        service: Place,
        name: &str,
        number: u16,
        app: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let key = (service, name.to_owned());
        if let Some(entry) = self.entries.get_mut(&key) {
            match entry.state {
                LocalPortState::Opening => {
                    entry.app = app.or(entry.app.take());
                    return;
                }
                LocalPortState::Open { address, .. } => {
                    if let Some(app) = app {
                        entry.app = Some(app);
                        browse(address, cx);
                    }
                    return;
                }
                LocalPortState::Closed(_) => {}
            }
        }
        let session = Session::global(cx).read(cx);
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
            let failed =
                |error: Error, waiting: Option<SocketAddr>, cx: &mut gpui_kit::AsyncApp| {
                    let keep = this.update(cx, |this, cx| {
                        let Some(entry) = this.entries.get_mut(&entry) else {
                            return false;
                        };
                        let wording = if entry.app.is_some() {
                            errors::describe_app_connection(&error)
                        } else {
                            errors::describe(&error)
                        };
                        // A dashboard app needs a successful initial probe before
                        // opening the browser. A later refusal can affect only
                        // the new connection, so keep the listener.
                        let needs_probe =
                            entry.app.is_some() && matches!(entry.state, LocalPortState::Opening);
                        let waiting = waiting.filter(|_| !needs_probe);
                        let state = match waiting {
                            Some(address) => LocalPortState::Open {
                                address,
                                waiting: Some(wording),
                            },
                            None => LocalPortState::Closed(wording),
                        };
                        if entry.state != state {
                            entry.state = state;
                            cx.notify();
                        }
                        waiting.is_some()
                    });
                    // The port closes with its sign-in, so this is about that one.
                    if waiting.is_none() {
                        cx.update(|cx| report(&error, cx));
                    }
                    keep.unwrap_or(false)
                };
            let mut port = match opening.await {
                Ok(port) => port,
                Err(LocalPortError::Refused(error)) => {
                    failed(error, None, cx);
                    return;
                }
                Err(LocalPortError::Listen(_)) => {
                    let _ = this.update(cx, |this, cx| {
                        if let Some(entry) = this.entries.get_mut(&entry) {
                            let wording = if entry.app.is_some() {
                                errors::NO_LOCAL_APP_CONNECTION
                            } else {
                                errors::NO_LOCAL_PORT
                            };
                            entry.state = LocalPortState::Closed(wording);
                            cx.notify();
                        }
                    });
                    return;
                }
            };
            let address = port.address();
            let ready = |first, cx: &mut gpui_kit::AsyncApp| {
                let _ = this.update(cx, |this, cx| {
                    if let Some(entry) = this.entries.get_mut(&entry) {
                        let state = LocalPortState::Open {
                            address,
                            waiting: None,
                        };
                        if entry.state != state {
                            entry.state = state;
                            cx.notify();
                        }
                        if first && entry.app.is_some() {
                            browse(address, cx);
                        }
                    }
                });
            };
            match port.try_event() {
                Some(LocalPortEvent::Waiting(error)) => {
                    if !failed(error, Some(address), cx) {
                        return;
                    }
                }
                Some(LocalPortEvent::Ended(error)) => {
                    failed(error, None, cx);
                    return;
                }
                Some(LocalPortEvent::Connected) | None => ready(true, cx),
            }
            while let Some(event) = port.event().await {
                match event {
                    LocalPortEvent::Waiting(error) => {
                        if !failed(error, Some(address), cx) {
                            break;
                        }
                    }
                    LocalPortEvent::Connected => ready(false, cx),
                    LocalPortEvent::Ended(error) => {
                        failed(error, None, cx);
                        break;
                    }
                }
            }
        });
        self.entries.insert(
            key,
            Entry {
                state: LocalPortState::Opening,
                app,
                _task: task,
            },
        );
        cx.notify();
    }

    /// Closes every port once its sign-in is no longer the one in use. While
    /// the Console reads the saved session again, or cannot reach the
    /// installation, the ports stay.
    fn follow(&mut self, session: Entity<Session>, cx: &mut Context<Self>) {
        let session = session.read(cx);
        let same_owner = match owner(session) {
            Some(owner) => self.owner.as_ref() == Some(&owner),
            None => *session.state() == model::Session::Connecting,
        };
        if same_owner && !session.ending_sign_in {
            return;
        }
        self.owner = None;
        if !self.entries.is_empty() {
            self.entries.clear();
            cx.notify();
        }
    }
}

fn browse(address: SocketAddr, cx: &App) {
    cx.open_url(&format!("http://{address}"));
}

fn port_client(cx: &App) -> Result<CanaveralClient, Wording> {
    let session = Session::global(cx);
    let session = session.read(cx);
    let (account, _) = session.confirmed_sign_in().ok_or(errors::NOT_SIGNED_IN)?;
    Ok(client(cx)?.with_client_device_account(account))
}

fn owner(session: &Session) -> Option<Owner> {
    let credentials = session.credentials.clone()?;
    Some((session.address().to_owned(), credentials))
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
