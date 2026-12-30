pub(super) use super::context::Scope;
use super::{context::Place, permanent, Api, Failure};
use canaveral_sdk::{
    types::{
        HostnameLimits, IngressDelegationRangesItem, IngressLimits, IngressPublishBindsItem,
        SharedWebListeners,
    },
    Body, Call, CanaveralClient,
};
use clap::Subcommand;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    net::IpAddr,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

mod tunnel;

#[derive(Subcommand)]
pub(super) enum Command {
    Operator {
        #[command(subcommand)]
        command: Operator,
    },
    Project {
        #[command(flatten)]
        scope: Place,
        #[command(subcommand)]
        command: Project,
    },
}

#[derive(Subcommand)]
pub(super) enum Operator {
    #[command(subcommand)]
    Tunnel(tunnel::Operator),
    HostnameLimits,
    SetHostnameLimits {
        settings: PathBuf,
    },
    SharedWebListeners {
        node: Uuid,
    },
    SetSharedWebListeners {
        node: Uuid,
        #[arg(long = "address")]
        addresses: Vec<IpAddr>,
        #[arg(long = "port", value_parser = clap::value_parser!(u16))]
        ports: Vec<u16>,
    },
    /// Move a hostname and its HTTPS address after removing the source.
    ///
    /// Give the address to the replacement through your network and keep it
    /// out of the source's boot configuration. Wait for the old grants to expire
    /// if listener withdrawal is pending. Move all hostnames sharing the
    /// address to the same replacement before changing the source listeners.
    /// If the original reservation changed, withdraw the remaining names and
    /// claim them on the replacement.
    MoveHostnameAddress {
        #[command(flatten)]
        scope: Place,
        route: Uuid,
        #[arg(long)]
        generation: u64,
        #[arg(long = "from")]
        source: Uuid,
        #[arg(long = "to")]
        target: Uuid,
        #[arg(long)]
        address: IpAddr,
    },
    Limits,
    SetLimits {
        settings: PathBuf,
    },
    Addresses {
        node: Uuid,
    },
    SetAddresses {
        node: Uuid,
        #[arg(long = "address")]
        addresses: Vec<IpAddr>,
    },
    Delegation {
        #[command(flatten)]
        scope: Place,
    },
    SetDelegation {
        #[command(flatten)]
        scope: Place,
        #[arg(long = "range", value_parser = port_range, value_name = "FIRST-LAST")]
        ranges: Vec<IngressDelegationRangesItem>,
    },
}

#[derive(Subcommand)]
pub(super) enum Project {
    #[command(subcommand)]
    Hostname(Hostname),
    #[command(subcommand)]
    Tunnel(tunnel::Project),
    Permission {
        member: Uuid,
    },
    Grant {
        member: Uuid,
    },
    Revoke {
        member: Uuid,
    },
    Show {
        route: Uuid,
    },
    Publish {
        route: Uuid,
        /// Generation of the route resource.
        #[arg(long)]
        generation: u64,
        #[arg(long = "bind", required = true, value_parser = bind, value_name = "NODE@ADDRESS")]
        binds: Vec<(Uuid, IpAddr)>,
    },
    Withdraw {
        route: Uuid,
        /// Generation of the publication claim.
        #[arg(long)]
        generation: u64,
    },
}

#[derive(Subcommand)]
pub(super) enum Hostname {
    Claim {
        route: Uuid,
        #[arg(long)]
        generation: u64,
        #[arg(long = "node", required = true)]
        nodes: Vec<Uuid>,
    },
    Txt {
        route: Uuid,
    },
    Verify {
        route: Uuid,
        #[arg(long)]
        generation: u64,
    },
    /// Show what a hostname does or waits for, with a summary in words.
    Status {
        route: Uuid,
    },
    Withdraw {
        route: Uuid,
        #[arg(long)]
        generation: u64,
    },
}

/// `service` has every command of `permanent service`, and shows its logs in
/// a way of its own.
#[derive(Subcommand)]
pub(super) enum Service {
    #[command(flatten)]
    Common(permanent::Command),
    /// Print the recent output lines of a service, oldest first.
    Logs(super::logs::Logs),
}

/// Whether a limit fits the 16 bits that the API keeps for it.
fn fits_u16(value: u64) -> bool {
    u16::try_from(value).is_ok()
}

fn port_range(value: &str) -> Result<IngressDelegationRangesItem, String> {
    let invalid = || "expected an inclusive port range FIRST-LAST within 1-65535".to_owned();
    let (first, last) = value.split_once('-').ok_or_else(invalid)?;
    let first: u16 = first.parse().map_err(|_| invalid())?;
    let last: u16 = last.parse().map_err(|_| invalid())?;
    if first == 0 || last < first {
        return Err(invalid());
    }
    Ok(IngressDelegationRangesItem {
        first: first.into(),
        last: last.into(),
    })
}

fn bind(value: &str) -> Result<(Uuid, IpAddr), String> {
    let invalid = || "expected a bind in NODE@ADDRESS format".to_owned();
    let (node, address) = value.split_once('@').ok_or_else(invalid)?;
    Ok((
        node.parse().map_err(|_| invalid())?,
        address.parse().map_err(|_| invalid())?,
    ))
}

impl Command {
    pub(super) async fn run(self, api: &Api) -> Result<Value, Failure> {
        let txt = matches!(
            &self,
            Self::Project {
                command: Project::Hostname(Hostname::Txt { .. }),
                ..
            }
        );
        let status = matches!(
            &self,
            Self::Project {
                command: Project::Hostname(Hostname::Status { .. }),
                ..
            }
        );
        let tunnel_status = matches!(
            &self,
            Self::Project {
                command: Project::Tunnel(tunnel::Project::Status { .. }),
                ..
            }
        );
        // A command without a place does not read the scope.
        let scope = match self.place() {
            Some(place) => place.resolve(api).await?,
            None => Scope::default(),
        };
        let mut value = api.send(self.call(&api.client, scope)?).await?;
        if txt {
            return Ok(
                json!({ "name": value["txtName"], "type": "TXT", "value": value["txtValue"] }),
            );
        }
        if status {
            if let Ok(seen) = serde_json::from_value(value.clone()) {
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |now| now.as_secs());
                value["summary"] = json!(canaveral_sdk::explain_hostname(&seen, now));
            }
        }
        if tunnel_status {
            tunnel::summarize(&mut value);
        }
        Ok(value)
    }

    fn place(&self) -> Option<&Place> {
        match self {
            Self::Project { scope, .. }
            | Self::Operator {
                command:
                    Operator::Delegation { scope }
                    | Operator::SetDelegation { scope, .. }
                    | Operator::MoveHostnameAddress { scope, .. }
                    | Operator::Tunnel(tunnel::Operator::Delegate { scope, .. }),
            } => Some(scope),
            Self::Operator { .. } => None,
        }
    }

    fn call(self, client: &CanaveralClient, scope: Scope) -> Result<Call, Failure> {
        match self {
            Self::Operator { command } => command.call(client, scope),
            Self::Project { command, .. } => Ok(command.call(client, &scope)),
        }
    }
}

impl Operator {
    fn call(self, client: &CanaveralClient, scope: Scope) -> Result<Call, Failure> {
        Ok(match self {
            Self::Tunnel(command) => command.call(client, scope)?,
            Self::HostnameLimits => client.get_hostname_limits().untyped(),
            Self::SetHostnameLimits { settings } => {
                let body = permanent::read_spec(&settings)?;
                super::decode_known::<HostnameLimits>(&body)
                    .filter(|limits| {
                        [
                            limits.project_hostnames,
                            limits.hostname_connections_per_node,
                            limits.project_orders_per_day,
                            limits.installation_orders_per_day,
                        ]
                        .into_iter()
                        .all(fits_u16)
                    })
                    .ok_or_else(|| super::local("invalid hostname limits document"))?;
                client
                    .set_hostname_limits(Body::raw(body))
                    .untyped()
                    .untyped()
                    .untyped()
            }
            Self::SharedWebListeners { node } => client.get_shared_web_listeners(node).untyped(),
            Self::SetSharedWebListeners {
                node,
                addresses,
                ports,
            } => {
                let body = json!(SharedWebListeners {
                    addresses: addresses.iter().map(ToString::to_string).collect(),
                    ports: ports.into_iter().map(u64::from).collect(),
                });
                client
                    .set_shared_web_listeners(node, Body::raw(body))
                    .untyped()
                    .untyped()
            }
            Self::MoveHostnameAddress {
                route,
                generation,
                source,
                target,
                address,
                ..
            } => client
                .move_hostname_address(
                    scope.organisation,
                    scope.project,
                    route,
                    generation,
                    Body::raw(json!({
                        "sourceNodeId": source,
                        "targetNodeId": target,
                        "address": address,
                    })),
                )
                .untyped(),
            Self::Limits => client.get_ingress_limits().untyped(),
            Self::SetLimits { settings } => {
                let body = permanent::read_spec(&settings)?;
                super::decode_known::<IngressLimits>(&body)
                    .filter(|limits| {
                        [
                            limits.project_routes,
                            limits.project_connections,
                            limits.node_listeners,
                            limits.node_connections,
                            limits.node_refreshes_per_five_seconds,
                        ]
                        .into_iter()
                        .all(fits_u16)
                            && limits
                                .connection_idle_seconds
                                .is_none_or(|seconds| u32::try_from(seconds).is_ok())
                    })
                    .ok_or_else(|| super::local("invalid ingress limits document"))?;
                client.set_ingress_limits(Body::raw(body)).untyped()
            }
            Self::Addresses { node } => client.get_ingress_addresses(node).untyped(),
            Self::SetAddresses { node, addresses } => client
                .set_ingress_addresses(node, Body::raw(json!({ "addresses": addresses })))
                .untyped(),
            Self::Delegation { .. } => client
                .get_ingress_delegation(scope.organisation, scope.project)
                .untyped(),
            Self::SetDelegation { ranges, .. } => client
                .set_ingress_delegation(
                    scope.organisation,
                    scope.project,
                    Body::raw(json!({ "ranges": ranges })),
                )
                .untyped(),
        })
    }
}

impl Project {
    fn call(self, client: &CanaveralClient, scope: &Scope) -> Call {
        let (org, project) = (scope.organisation, scope.project);
        let permit = |member, allowed: bool| {
            client.set_ingress_permission(
                org,
                project,
                member,
                Body::raw(json!({ "allowed": allowed })),
            )
        };
        match self {
            Self::Tunnel(command) => command.call(client, org, project),
            Self::Hostname(command) => command
                .call(client, scope)
                .untyped()
                .untyped()
                .untyped()
                .untyped(),
            Self::Permission { member } => client
                .get_ingress_permission(org, project, member)
                .untyped()
                .untyped()
                .untyped()
                .untyped(),
            Self::Grant { member } => permit(member, true).untyped(),
            Self::Revoke { member } => permit(member, false).untyped(),
            Self::Show { route } => client
                .get_ingress_publication(org, project, route)
                .untyped(),
            Self::Publish {
                route,
                generation,
                binds,
            } => {
                let mut by_node = BTreeMap::<_, BTreeSet<_>>::new();
                for (node, address) in binds {
                    by_node.entry(node).or_default().insert(address);
                }
                let binds: Vec<_> = by_node
                    .into_iter()
                    .map(|(node_id, addresses)| IngressPublishBindsItem {
                        node_id,
                        addresses: addresses.iter().map(ToString::to_string).collect(),
                    })
                    .collect();
                let body = json!({ "routeGeneration": generation, "binds": binds });
                client
                    .publish_ingress(org, project, route, Body::raw(body))
                    .untyped()
            }
            Self::Withdraw { route, generation } => client
                .withdraw_ingress(org, project, route, generation)
                .untyped(),
        }
    }
}

impl Hostname {
    fn call(self, client: &CanaveralClient, scope: &Scope) -> Call {
        let (org, project) = (scope.organisation, scope.project);
        match self {
            Self::Claim {
                route,
                generation,
                nodes,
            } => {
                let body = json!({ "routeGeneration": generation, "nodes": nodes });
                client
                    .claim_hostname(org, project, route, Body::raw(body))
                    .untyped()
            }
            Self::Txt { route } | Self::Status { route } => {
                client.get_hostname(org, project, route).untyped()
            }
            Self::Verify { route, generation } => client
                .verify_hostname(org, project, route, generation)
                .untyped(),
            Self::Withdraw { route, generation } => client
                .withdraw_hostname(org, project, route, generation)
                .untyped(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::context::Reference;
    use super::*;
    use clap::Parser;

    struct Request {
        method: &'static str,
        path: String,
        body: Option<Value>,
        version: Option<u64>,
    }

    fn parse(arguments: &[&str]) -> Request {
        let options = super::super::Args::try_parse_from(
            std::iter::once("canaveral").chain(arguments.iter().copied()),
        )
        .unwrap();
        let super::super::Operation::Ingress { command } = options.command else {
            panic!("expected an ingress client command");
        };
        let url = "http://127.0.0.1:1".parse().unwrap();
        let client = super::super::connect(url, None, None, |_| {}).unwrap();
        let scope = match command.place() {
            Some(Place {
                organisation: Some(Reference::Id(organisation)),
                project: Some(Reference::Id(project)),
            }) => Scope {
                organisation: *organisation,
                project: *project,
            },
            _ => Scope::default(),
        };
        let call = command.call(&client, scope).unwrap();
        Request {
            method: call.route().method,
            path: call.path().to_owned(),
            body: call.json_body().cloned(),
            version: call.expected_version(),
        }
    }

    #[test]
    fn hostname_client_uses_only_public_http_resources() {
        let org = "00000000-0000-0000-0000-000000000001";
        let project = "00000000-0000-0000-0000-000000000002";
        let route = "00000000-0000-0000-0000-000000000003";
        let node = "00000000-0000-0000-0000-000000000004";
        let base = format!("/organisations/{org}/projects/{project}/routes/{route}/hostname");
        let project_command = |mut args: Vec<&str>| {
            let mut prefix = vec![
                "ingress",
                "project",
                "--organisation",
                org,
                "--project",
                project,
                "hostname",
            ];
            prefix.append(&mut args);
            parse(&prefix)
        };
        let claim = project_command(vec!["claim", route, "--generation", "7", "--node", node]);
        assert_eq!((claim.method, claim.path), ("PUT", base.clone()));
        assert_eq!(
            claim.body,
            Some(json!({"routeGeneration":7,"nodes":[node]}))
        );
        for verb in ["txt", "status"] {
            let request = project_command(vec![verb, route]);
            assert_eq!((request.method, request.path), ("GET", base.clone()));
        }
        let verify = project_command(vec!["verify", route, "--generation", "8"]);
        assert_eq!(
            (verify.method, verify.path, verify.version),
            ("POST", format!("{base}/verification"), Some(8))
        );
        let withdraw = project_command(vec!["withdraw", route, "--generation", "8"]);
        assert_eq!(
            (withdraw.method, withdraw.path, withdraw.version),
            ("DELETE", base, Some(8))
        );
        let reserve = parse(&[
            "ingress",
            "operator",
            "set-shared-web-listeners",
            node,
            "--address",
            "192.0.2.1",
            "--port",
            "443",
        ]);
        assert_eq!(
            (reserve.method, reserve.path),
            ("PUT", format!("/nodes/{node}/shared-web-listeners"))
        );
        assert_eq!(
            reserve.body,
            Some(json!({"addresses":["192.0.2.1"],"ports":[443]}))
        );
        for verb in ["hostname-limits", "shared-web-listeners"] {
            let mut command = vec!["ingress", "operator", verb];
            if verb == "shared-web-listeners" {
                command.push(node);
            }
            assert_eq!(parse(&command).method, "GET");
        }
    }

    #[test]
    fn operator_moves_a_hostname_address_through_the_public_api() {
        let org = "00000000-0000-0000-0000-000000000001";
        let project = "00000000-0000-0000-0000-000000000002";
        let route = "00000000-0000-0000-0000-000000000003";
        let source = "00000000-0000-0000-0000-000000000004";
        let target = "00000000-0000-0000-0000-000000000005";
        let move_address = parse(&[
            "ingress",
            "operator",
            "move-hostname-address",
            route,
            "--organisation",
            org,
            "--project",
            project,
            "--generation",
            "7",
            "--from",
            source,
            "--to",
            target,
            "--address",
            "192.0.2.1",
        ]);
        assert_eq!(
            (move_address.method, move_address.path, move_address.version),
            (
                "PUT",
                format!(
                    "/organisations/{org}/projects/{project}/routes/{route}/hostname/address-move"
                ),
                Some(7)
            )
        );
        assert_eq!(
            move_address.body,
            Some(json!({"sourceNodeId":source,"targetNodeId":target,"address":"192.0.2.1"}))
        );
    }

    #[test]
    fn ingress_client_uses_the_public_operator_and_project_resources() {
        let org = "00000000-0000-0000-0000-000000000001";
        let project = "00000000-0000-0000-0000-000000000002";
        let route = "00000000-0000-0000-0000-000000000003";
        let node = "00000000-0000-0000-0000-000000000004";
        let base = format!("/organisations/{org}/projects/{project}");

        let service = super::super::Args::try_parse_from([
            "canaveral",
            "service",
            "--organisation",
            org,
            "--project",
            project,
            "show",
            route,
        ])
        .unwrap();
        assert!(matches!(service.command, super::super::Operation::Service {
            command: Service::Common(permanent::Command::Show {
                id: crate::cli::reference::Reference::Id(id),
            }),
            ..
        } if id.to_string() == route));

        let limits = parse(&["ingress", "operator", "limits"]);
        assert_eq!(
            (limits.method, limits.path.as_str()),
            ("GET", "/installation/ingress-limits")
        );
        let addresses = parse(&[
            "ingress",
            "operator",
            "set-addresses",
            node,
            "--address",
            "192.0.2.1",
        ]);
        assert_eq!(
            (addresses.method, addresses.path),
            ("PUT", format!("/nodes/{node}/ingress-addresses"))
        );
        assert_eq!(addresses.body, Some(json!({"addresses":["192.0.2.1"]})));
        let delegation = parse(&[
            "ingress",
            "operator",
            "set-delegation",
            "--organisation",
            org,
            "--project",
            project,
            "--range",
            "9000-9015",
        ]);
        assert_eq!(
            (delegation.method, delegation.path),
            ("PUT", format!("{base}/ingress-delegation"))
        );
        assert_eq!(
            delegation.body,
            Some(json!({"ranges":[{"first":9000,"last":9015}]}))
        );
        assert!(port_range("9001-9000").is_err());

        let grant = parse(&[
            "ingress",
            "project",
            "--organisation",
            org,
            "--project",
            project,
            "grant",
            node,
        ]);
        assert_eq!(
            (grant.method, grant.path),
            ("PUT", format!("{base}/members/{node}/ingress-permission"))
        );
        assert_eq!(grant.body, Some(json!({"allowed":true})));
        let publication = format!("{base}/routes/{route}/publication");
        let request = parse(&[
            "ingress",
            "project",
            "--organisation",
            org,
            "--project",
            project,
            "publish",
            route,
            "--generation",
            "7",
            "--bind",
            &format!("{node}@192.0.2.1"),
            "--bind",
            &format!("{node}@2001:db8::1"),
            "--bind",
            &format!("{node}@192.0.2.1"),
            "--bind",
            &format!("{route}@192.0.2.3"),
        ]);
        assert_eq!((request.method, request.path), ("PUT", publication.clone()));
        assert_eq!(
            request.body,
            Some(
                json!({"routeGeneration":7,"binds":[{"nodeId":route,"addresses":["192.0.2.3"]},{"nodeId":node,"addresses":["192.0.2.1","2001:db8::1"]}]})
            )
        );
        assert_eq!(request.version, None);
        let withdraw = parse(&[
            "ingress",
            "project",
            "--organisation",
            org,
            "--project",
            project,
            "withdraw",
            route,
            "--generation",
            "8",
        ]);
        assert_eq!(
            (withdraw.method, withdraw.path, withdraw.version),
            ("DELETE", publication, Some(8))
        );
    }
}
