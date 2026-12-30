use super::*;

#[derive(Subcommand)]
pub(in crate::cli) enum Operator {
    /// Show the provider, delegations and connector readiness.
    Status,
    /// Set or replace a token. The provider terminates visitor HTTPS and can read traffic.
    Configure {
        #[arg(long)]
        account: String,
        #[arg(long)]
        zone: String,
        #[arg(long)]
        zone_name: String,
        /// Read the token from this file, or "-" for standard input.
        #[arg(long)]
        key_file: PathBuf,
        /// Use the account-token verification endpoint.
        #[arg(long)]
        account_key: bool,
        /// Current key revision. Use zero for initial setup.
        #[arg(long, default_value_t = 0)]
        revision: u64,
    },
    Delegate {
        #[command(flatten)]
        scope: Place,
        hostname: String,
        /// Delegate the name and all subdomains.
        #[arg(long)]
        suffix: bool,
        /// Revoke this delegation and withdraw names with no remaining grant.
        #[arg(long)]
        revoke: bool,
    },
    /// Remove the provider after its last hostname and tunnel are gone.
    Remove {
        /// Current key revision, as shown by status.
        #[arg(long)]
        revision: u64,
        /// Stop publishing locally and list the records left at the provider.
        #[arg(long)]
        leave_provider_records: bool,
    },
}

#[derive(Subcommand)]
pub(in crate::cli) enum Project {
    /// Publish the exact delegated name of a public HTTPS route.
    Publish {
        route: Uuid,
        #[arg(long)]
        generation: u64,
    },
    /// Show what this hostname is waiting for, with a summary in words.
    Status { route: Uuid },
    /// Close serving access and delete the owned DNS record.
    Withdraw {
        route: Uuid,
        #[arg(long)]
        generation: u64,
    },
}

impl Operator {
    pub(super) fn call(self, client: &CanaveralClient, scope: Scope) -> Result<Call, Failure> {
        Ok(match self {
            Self::Status => client.get_tunnel().untyped(),
            Self::Remove {
                revision,
                leave_provider_records,
            } => client
                .remove_tunnel_provider(
                    revision,
                    canaveral_sdk::RemoveTunnelProviderOptions {
                        leave_provider_records: leave_provider_records.then_some(true),
                    },
                )
                .untyped(),
            Self::Delegate {
                hostname,
                suffix,
                revoke,
                ..
            } => client
                .set_tunnel_delegation(Body::raw(json!({
                    "organisationId": scope.organisation,
                    "projectId": scope.project,
                    "name": hostname,
                    "suffix": suffix,
                    "allowed": !revoke,
                })))
                .untyped(),
            Self::Configure {
                account,
                zone,
                zone_name,
                key_file,
                account_key,
                revision,
            } => {
                let key = provider_key(&key_file)?;
                client
                    .configure_tunnel(Body::raw(json!({
                        "account": {
                            "accountId": account,
                            "zoneId": zone,
                            "zoneName": zone_name,
                            "keyKind": if account_key { "account" } else { "user" },
                        },
                        "expectedRevision": revision,
                        "key": key.trim_end_matches(['\r', '\n']),
                    })))
                    .untyped()
            }
        })
    }
}

fn provider_key(path: &std::path::Path) -> Result<zeroize::Zeroizing<String>, Failure> {
    use std::io::Read;
    let mut buffer = zeroize::Zeroizing::new(String::new());
    let read = if path.as_os_str() == "-" {
        std::io::stdin().take(4098).read_to_string(&mut buffer)
    } else {
        std::fs::File::open(path).and_then(|file| file.take(4098).read_to_string(&mut buffer))
    };
    read.map_err(|_| super::super::local("could not read the tunnel provider key"))?;
    let key = buffer.trim_end_matches(['\r', '\n']);
    if key.is_empty() || key.len() > 4096 || !key.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(super::super::local(
            "the tunnel provider key is empty or invalid",
        ));
    }
    Ok(buffer)
}

impl Project {
    pub(super) fn call(self, client: &CanaveralClient, org: Uuid, project: Uuid) -> Call {
        match self {
            Self::Publish { route, generation } => client
                .publish_tunneled_hostname(
                    org,
                    project,
                    route,
                    Body::raw(json!({"routeGeneration": generation})),
                )
                .untyped(),
            Self::Status { route } => client.get_tunneled_hostname(org, project, route).untyped(),
            Self::Withdraw { route, generation } => client
                .withdraw_tunneled_hostname(org, project, route, generation)
                .untyped(),
        }
    }
}

pub(super) fn summarize(value: &mut Value) {
    let Some(names) = value.get("hostnames").and_then(Value::as_array) else {
        return;
    };
    let summary: Vec<_> = names
        .iter()
        .filter_map(|name| {
            let hostname = name.get("hostname")?.as_str()?;
            let reason = serde_json::from_value::<canaveral_sdk::types::TunnelWait>(
                name.get("reason")?.clone(),
            )
            .ok()?;
            Some(format!("Tunnel for {hostname}. {}", reason.explanation()))
        })
        .collect();
    value["summary"] = json!(summary);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tunnel_status_names_the_dns_collision_and_keeps_its_code() {
        let mut status = json!({
            "hostnames": [{ "hostname": "app.example.com", "reason": "dns_occupied" }]
        });
        summarize(&mut status);
        assert_eq!(status["hostnames"][0]["reason"], "dns_occupied");
        let explanation = status["summary"][0].as_str().unwrap();
        assert!(explanation.contains("app.example.com"));
        assert!(explanation.contains("preserves existing records"));
        assert!(explanation.contains("Remove or rename"));
    }
}
