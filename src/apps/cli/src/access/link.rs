//! Connection links: making one for someone else, and connecting with one.

use super::{local, Api, Failure, Signing};
use canaveral_sdk::{
    stored::{Connected, ProfileStore},
    ApiOrigin, CanaveralClient, CertificateProblem, ClientOptions, ConfigError, ConnectionLink,
    LinkError, Url,
};
use clap::{Args, Subcommand};
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::time::{Duration, SystemTime};
use uuid::Uuid;

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Subcommand)]
pub(super) enum Cluster {
    /// Save a cluster from a link that its admin made. You still sign in.
    Connect(Connect),
    /// Make a link that lets someone find this cluster and recognise it. It
    /// holds no password or key: they need an account to sign in.
    Link(Link),
}

#[derive(Args)]
pub(super) struct Connect {
    /// The link, which starts with canaveral://connect.
    link: String,
    /// Your own name for the cluster [default: the cluster's name].
    #[arg(long)]
    name: Option<String>,
    /// Accept another address or certificate for a cluster that is already
    /// saved. It signs you out of that cluster on this computer.
    #[arg(long)]
    replace: bool,
}

#[derive(Args)]
pub(super) struct Link {
    /// Another HTTPS address of the cluster, for example of a second control
    /// node. Repeat it for more.
    #[arg(long = "address")]
    addresses: Vec<Url>,
    /// How many days the link works.
    #[arg(long, default_value_t = 7, value_parser = clap::value_parser!(u8).range(1..=30))]
    days: u8,
}

impl Connect {
    pub(super) async fn run(self) -> Result<Value, Failure> {
        self.save_in(ProfileStore::shared()?, CanaveralClient::new)
            .await
    }

    async fn save_in(
        self,
        profiles: ProfileStore,
        clients: impl Fn(ClientOptions) -> Result<CanaveralClient, ConfigError>,
    ) -> Result<Value, Failure> {
        let link = ConnectionLink::parse(&self.link, SystemTime::now())?;
        let known = profiles.known(&link)?;
        let origin = link
            .reach(known.first().map(|profile| &profile.origin), clients)
            .await?;
        let connected = profiles.connect(&link, &origin, self.name.as_deref(), self.replace)?;
        let name = connected.name();
        let profile = profiles.get(name)?.ok_or(Failure::Network)?;
        let signed_in = profiles.session(name).load(&profile.origin).is_ok();
        let mut result = json!({
            "profile": name.as_str(),
            "name": profile.title(),
            "address": profile.origin.to_string(),
            "signedIn": signed_in,
            "result": match connected {
                Connected::Added(_) => "added",
                Connected::Unchanged(_) => "unchanged",
                Connected::Updated(_) => "updated",
            },
        });
        if !signed_in {
            result["next"] = json!(format!("canaveral --profile {name} login ACCOUNT_ID"));
        }
        Ok(result)
    }
}

impl Link {
    pub(super) async fn run(
        self,
        api: &Api,
        ca_certificate: Option<Vec<u8>>,
        signing: Option<&Signing>,
        clients: impl Fn(ClientOptions) -> Result<CanaveralClient, ConfigError>,
    ) -> Result<Value, Failure> {
        let own = api.client.origin();
        let (id, name) = match api.send(api.client.get_installation()).await {
            Ok(installation) => identity(&installation).ok_or(Failure::Network)?,
            // Only an operator may read it, but a link told this computer.
            Err(Failure::Api(refusal)) if matches!(refusal.status, 403 | 404) => signing
                .and_then(|signing| signing.profiles.get(&signing.name).ok()?)
                .filter(|profile| profile.origin == *own)
                .and_then(|profile| Some((profile.installation?, profile.title().to_owned())))
                .ok_or(local(
                    "only an operator can make the first link to a cluster; ask one for a link",
                ))?,
            Err(error) => return Err(error),
        };
        let mut addresses = Vec::new();
        if own.is_https() && !own.is_this_computer() {
            addresses.push(own.clone());
        }
        for address in self.addresses {
            let address = ApiOrigin::new(address)?;
            if !addresses.contains(&address) {
                addresses.push(address);
            }
        }
        if addresses.is_empty() {
            return Err(local(
                "you are connected to an address that works only on this computer; add the \
                 cluster's HTTPS address with --address",
            ));
        }
        let link = ConnectionLink::new(
            id,
            &name,
            addresses,
            ca_certificate.as_deref(),
            DAY * u32::from(self.days),
            SystemTime::now(),
        )?;
        let mut works = false;
        let mut answers = std::pin::pin!(link.check(clients));
        while let Some((address, answer)) = answers.next().await {
            match answer {
                Ok(()) => works = true,
                Err(LinkError::Unreachable) => {
                    eprintln!(
                        "{address} does not answer from here; the link holds it all the same"
                    );
                }
                Err(LinkError::Certificate(CertificateProblem::Untrusted)) => {
                    return Err(local(
                        "an address has a certificate of another authority; name the PEM file of \
                         that authority with --ca-cert",
                    ))
                }
                Err(error) => return Err(error.into()),
            }
        }
        if !works {
            return Err(LinkError::Unreachable.into());
        }
        Ok(json!({
            "link": link.to_string(),
            "name": link.name(),
            "addresses": link.addresses().iter().map(ApiOrigin::to_string).collect::<Vec<_>>(),
            "days": self.days,
        }))
    }
}

fn identity(installation: &Value) -> Option<(Uuid, String)> {
    let id = installation["id"].as_str()?.parse().ok()?;
    Some((id, installation["name"].as_str()?.to_owned()))
}

impl From<LinkError> for Failure {
    fn from(error: LinkError) -> Self {
        local(match error {
            LinkError::NotALink => {
                "this is not a connection link; one starts with canaveral://connect"
            }
            LinkError::NewerVersion => {
                "a newer version of Canaveral made this link; update this program first"
            }
            LinkError::Damaged => {
                "part of this link is missing or damaged; copy it again, or ask for a new one"
            }
            LinkError::Expired => {
                "this link no longer works; ask for a new one, and check this computer's clock if \
                 the link is recent"
            }
            LinkError::UnusableAddress => {
                "a link needs HTTPS addresses that other computers can reach"
            }
            LinkError::InvalidValidity => "a link works for 1 to 30 days",
            LinkError::Certificate(problem) => return Self::Certificate(problem),
            LinkError::NotCanaveral => {
                "something answers at this address, but it is not a Canaveral cluster"
            }
            LinkError::Unreachable => {
                "no address of the cluster answers; check that this computer is on a network that \
                 can reach it"
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_sdk::{
        generate_credential,
        stored::{Profile, ProfileName},
        testing::{FakeApi, FakeResponse},
        CredentialKind, Credentials,
    };

    const HOME: &str = "https://192.0.2.1:8443";
    const CA: &str = "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n";

    struct Computer {
        _directory: tempfile::TempDir,
        profiles: ProfileStore,
        cluster: FakeApi,
    }

    impl Computer {
        fn new() -> Self {
            let directory = tempfile::tempdir().unwrap();
            Self {
                profiles: ProfileStore::new(directory.path().join("profiles")),
                _directory: directory,
                cluster: FakeApi::new(),
            }
        }

        /// Lets one address of a link answer the question who is there.
        fn answer(&self) {
            let refusal = FakeResponse::problem(401, "unauthenticated");
            self.cluster.reply("getMe", refusal);
        }

        async fn connect(&self, link: &str, replace: bool) -> Result<Value, Failure> {
            self.answer();
            let connect = Connect {
                link: link.to_owned(),
                name: None,
                replace,
            };
            let clients = |options| Ok(self.cluster.client_with(options));
            connect.save_in(self.profiles.clone(), clients).await
        }

        /// Signs in to the profile `lab` at `address`.
        fn sign_in(&self, address: &str) -> (Api, Signing) {
            let name = ProfileName::new("lab").unwrap();
            let origin = ApiOrigin::new(address.parse().unwrap()).unwrap();
            let store = self.profiles.session(&name);
            let token = generate_credential(CredentialKind::Session).unwrap();
            store.save(&origin, token.expose()).unwrap();
            let options = ClientOptions::new(origin, Credentials::anonymous());
            let api = Api {
                client: self.cluster.client_with(options),
                store,
                operation_id: None,
                context: None,
                led: std::sync::Arc::default(),
                person: false,
                direct: false,
            };
            let signing = Signing {
                profiles: self.profiles.clone(),
                name,
                ca_certificate: Some(CA.into()),
            };
            (api, signing)
        }

        async fn link(&self, address: &str, more: &[&str]) -> Result<Value, Failure> {
            let (api, signing) = self.sign_in(address);
            let link = Link {
                addresses: more
                    .iter()
                    .map(|address| address.parse().unwrap())
                    .collect(),
                days: 7,
            };
            let clients = |options| Ok(self.cluster.client_with(options));
            let ca = signing.ca_certificate.clone();
            link.run(&api, ca, Some(&signing), clients).await
        }
    }

    fn installation() -> FakeResponse {
        let id = Uuid::from_u128(1);
        FakeResponse::new(200, json!({"id": id, "name": "Home lab"}))
    }

    #[tokio::test]
    async fn a_link_from_one_computer_connects_another() {
        let admin = Computer::new();
        admin.cluster.reply("getInstallation", installation());
        admin.answer();
        admin.cluster.disconnect("getMe");
        let made = admin.link(HOME, &["https://192.0.2.2:8443"]).await.unwrap();
        let link = made["link"].as_str().unwrap();

        let other = Computer::new();
        other.answer();
        let connected = other.connect(link, false).await.unwrap();
        assert_eq!(connected["profile"], "home-lab");
        assert_eq!(connected["address"], HOME);
        assert_eq!(connected["signedIn"], false);
        assert_eq!(
            connected["next"],
            "canaveral --profile home-lab login ACCOUNT_ID"
        );
        let saved = other.profiles.list().unwrap();
        assert_eq!(saved[0].ca_certificate, Some(CA.into()));
        // Only the question who is there was sent, and no sign-in.
        let sent = other.cluster.requests();
        assert!(sent.iter().all(|request| request.operation == "getMe"));
    }

    #[tokio::test]
    async fn a_link_that_moves_a_cluster_needs_the_persons_word() {
        let computer = Computer::new();
        let link = |address: &str| {
            let address = ApiOrigin::new(address.parse().unwrap()).unwrap();
            ConnectionLink::new(
                Uuid::from_u128(1),
                "Home lab",
                vec![address],
                Some(CA.as_bytes()),
                DAY,
                SystemTime::now(),
            )
            .unwrap()
            .to_string()
        };
        computer.connect(&link(HOME), false).await.unwrap();
        let moved = link("https://192.0.2.9");
        let refused = computer.connect(&moved, false).await.unwrap_err();
        assert_eq!(refused.exit_code(), 2);
        assert!(refused.to_string().contains("--replace"));
        let connected = computer.connect(&moved, true).await.unwrap();
        assert_eq!(connected["result"], "updated");
        assert_eq!(connected["address"], "https://192.0.2.9");
    }

    #[tokio::test]
    async fn a_link_needs_an_address_and_an_id_that_are_known() {
        let computer = Computer::new();
        computer.cluster.reply("getInstallation", installation());
        let local = computer.link("http://127.0.0.1:8080", &[]).await;
        assert!(local.unwrap_err().to_string().contains("--address"));

        // Someone who is no operator can pass on what a link told them.
        let refusal = || FakeResponse::problem(403, "permission_denied");
        computer.cluster.reply("getInstallation", refusal());
        let refused = computer.link(HOME, &[]).await.unwrap_err();
        assert!(refused.to_string().contains("operator"));
        let mut profile = Profile::new(
            ProfileName::new("lab").unwrap(),
            ApiOrigin::new(HOME.parse().unwrap()).unwrap(),
        );
        profile.installation = Some(Uuid::from_u128(1));
        computer.profiles.save(&profile).unwrap();
        computer.cluster.reply("getInstallation", refusal());
        computer.answer();
        assert_eq!(computer.link(HOME, &[]).await.unwrap()["name"], "lab");
    }
}
