//! `connect`: one port of a private service on this computer. Each local
//! connection is one connection to a healthy copy, through the API.

use super::{
    completion,
    context::{describe, Place, Scope},
    read_credential, Api, Failure, Output,
};
use canaveral_sdk::{
    collect_pages, types::ServiceResource, CanaveralClient, Credentials, ListOptions, LocalPort,
    LocalPortError, LocalPortEvent, ServicePortAddress,
};
use clap::Args;
use serde_json::json;
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Args)]
pub(super) struct Connect {
    #[command(flatten)]
    place: Place,
    /// The service's name or ID. For an app that is shown to you, the ID that
    /// `canaveral app list` gives, and the name of the port after it.
    #[arg(add = completion::resources())]
    service: String,
    /// The name of the port. Leave it out when the service has one port that
    /// is open to clients.
    port: Option<String>,
    /// The port on this computer. Without it, the service's own port number,
    /// or a free one when that is taken.
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
    listen: Option<u16>,
    /// Use the project key in this file instead of your sign-in. It needs the
    /// client:connect action. Without project:read, give the service's ID and
    /// the name of the port. Without a sign-in, also give the IDs of the
    /// organisation and the project.
    #[arg(long)]
    key_file: Option<PathBuf>,
    /// A name for this computer when it first enrols.
    #[arg(long, conflicts_with = "key_file")]
    device_name: Option<String>,
}

/// The service port that a command reaches.
struct Target {
    address: ServicePortAddress,
    /// How messages call the service.
    name: String,
    /// The service's port number, if the caller may read the service.
    number: Option<u16>,
}

impl Connect {
    /// Runs until the caller may no longer use the port.
    pub(super) async fn run(self, api: &Api, output: Output) -> Result<(), Failure> {
        let credentials = match &self.key_file {
            Some(file) => Credentials::project_key(read_credential(file)?.expose().to_owned())
                .map_err(|_| crate::local("the key file does not contain a project key"))?,
            None => api.session()?,
        };
        let client = api
            .client
            .with_credentials(credentials)
            .with_client_device_store(api.store.clone());
        let client = match self.device_name.clone() {
            Some(name) => client.with_client_device_name(name),
            None => client,
        };
        let scope = self
            .place
            .resolve(api)
            .await
            .map_err(|failure| match failure {
                // The key can't look up a name, so the advice to sign in is wrong.
                Failure::Api(refusal) if refusal.status == 401 && self.key_file.is_some() => {
                    crate::local(
                        "without a sign-in, --key-file needs the IDs of the organisation and the \
                     project",
                    )
                }
                failure => failure,
            })?;
        let target = self.target(&client, scope).await?;
        let opened = self.open(client.clone(), &target).await;
        if client.take_client_device_enrolled() && !matches!(output, Output::Json) {
            eprintln!("Enrolled this device for private service connections.");
        }
        let mut local = opened?;
        let (address, name) = (local.address(), &target.name);
        match output {
            Output::Json => println!(
                "{}",
                json!({ "address": address, "url": format!("http://{address}") })
            ),
            // For a person, whatever other formats lists have.
            _ => {
                // The same name can be in another project, and nothing on the
                // command line says for certain which one this is.
                let place = match api.led().project {
                    Some(_) => format!(
                        " in {}",
                        describe(api, scope.organisation, scope.project).await
                    ),
                    None => String::new(),
                };
                println!(
                    "{address} now reaches port {} of {name}{place}. Press Ctrl+C to stop.\n\
                     For a website, open http://{address}",
                    target.address.port_name
                );
            }
        }
        while let Some(event) = local.event().await {
            match (event, output) {
                (LocalPortEvent::Ended(error), _) => return Err(error.into()),
                (LocalPortEvent::Waiting(error), Output::Json) => eprintln!(
                    "{}",
                    json!({ "event": "waiting", "problem": Failure::from(error).json() })
                ),
                (LocalPortEvent::Waiting(error), _) => eprintln!(
                    "{}. New connections to {name} keep trying.",
                    Failure::from(error)
                ),
                (LocalPortEvent::Connected, Output::Json) => {
                    eprintln!("{}", json!({ "event": "connected" }))
                }
                (LocalPortEvent::Connected, _) => eprintln!("Connected to {name} again."),
            }
        }
        Err(Failure::Network)
    }

    async fn open(&self, client: CanaveralClient, target: &Target) -> Result<LocalPort, Failure> {
        let open = |port| LocalPort::open(client.clone(), target.address.clone(), port);
        let failed = |error| match error {
            LocalPortError::Listen(_) => {
                crate::local("the local port is taken or not allowed; choose another with --listen")
            }
            LocalPortError::Refused(error) => error.into(),
        };
        if let Some(port) = self.listen {
            return open(port).await.map_err(failed);
        }
        if let Some(port) = target.number.filter(|port| *port >= 1024) {
            match open(port).await {
                Err(LocalPortError::Listen(_)) => {}
                opened => return opened.map_err(failed),
            }
        }
        open(0).await.map_err(failed)
    }

    /// Looks up the service and the port that the arguments mean.
    async fn target(&self, client: &CanaveralClient, scope: Scope) -> Result<Target, Failure> {
        let address = |service_id, port_name: &str| ServicePortAddress {
            organisation_id: scope.organisation,
            project_id: scope.project,
            service_id,
            port_name: port_name.to_owned(),
        };
        let id = self.service.parse::<Uuid>().ok();
        let found = match id {
            Some(id) => client
                .get_service(scope.organisation, scope.project, id, Default::default())
                .await
                .and_then(|response| response.decode::<ServiceResource>())
                .map_err(Failure::from),
            None => self.named(client, scope).await,
        };
        let service = match (found, id, &self.port) {
            (Ok(service), _, _) => service,
            // A key, or a member who is shown the service, may reach a port
            // without the right to read the service.
            (Err(Failure::Api(refusal)), Some(id), Some(port))
                if matches!(refusal.status, 403 | 404) =>
            {
                return Ok(Target {
                    address: address(id, port),
                    name: self.service.clone(),
                    number: None,
                });
            }
            (Err(Failure::Api(refusal)), _, _) if matches!(refusal.status, 403 | 404) => {
                return Err(crate::local(if self.key_file.is_some() {
                    "this key cannot look up the service; give the service's ID and the name \
                     of the port"
                } else {
                    "there is no such service, or you may not look it up; for an app that is \
                     shown to you, give its ID from `canaveral app list` and the name of the port"
                }));
            }
            (Err(failure), _, _) => return Err(failure),
        };
        let mut ports = service
            .spec
            .workload
            .config
            .containers
            .iter()
            .flat_map(|one| &one.ports);
        let port = match &self.port {
            Some(name) => ports
                .find(|port| port.name == *name)
                .ok_or(crate::local("the service has no port with that name"))?,
            None => {
                let mut open = ports.filter(|port| port.clients == Some(true));
                match (open.next(), open.next()) {
                    (Some(port), None) => port,
                    (None, _) => {
                        return Err(crate::local(
                            "no port of this service is open to clients; set \"clients\": true \
                             on a port in the service's spec, or list it under clients in its \
                             stack file",
                        ));
                    }
                    (Some(_), Some(_)) => {
                        return Err(crate::local(
                            "several ports of this service are open to clients; name the one \
                             you want after the service",
                        ));
                    }
                }
            }
        };
        Ok(Target {
            address: address(service.id, &port.name),
            name: service.spec.name.clone(),
            number: u16::try_from(port.port).ok(),
        })
    }

    /// The one service of the project with this name.
    async fn named(
        &self,
        client: &CanaveralClient,
        scope: Scope,
    ) -> Result<ServiceResource, Failure> {
        let Scope {
            organisation,
            project,
        } = scope;
        let lister = client.clone();
        let services = collect_pages(move |cursor| {
            let limit = None;
            lister.list_services(organisation, project, ListOptions { cursor, limit })
        })
        .await?;
        let mut matching = services
            .items
            .into_iter()
            .filter(|service| service["spec"]["name"] == self.service.as_str());
        match (matching.next(), matching.next()) {
            (Some(service), None) => serde_json::from_value(service).map_err(|_| Failure::Network),
            (None, _) => Err(crate::local("the project has no service with that name")),
            (Some(_), Some(_)) => Err(crate::local(
                "several services have that name; use the service's ID",
            )),
        }
    }
}
