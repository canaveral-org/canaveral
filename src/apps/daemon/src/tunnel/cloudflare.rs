//! Remote configuration for Cloudflare's named tunnels.

use super::{ConnectorToken, Error, Intent, Provider, Route};
use canaveral_domain::canonical_hostname;
use hyper::Method;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use uuid::Uuid;
use zeroize::Zeroizing;

#[cfg(test)]
mod tests;
mod transport;

pub enum KeyKind {
    User,
    Account,
}

pub struct Cloudflare {
    api: transport::Client,
    account: String,
    zone: String,
    key_kind: KeyKind,
}

#[derive(Deserialize)]
struct Tunnel {
    id: Uuid,
    name: String,
    config_src: String,
    deleted_at: Option<String>,
}

#[derive(Deserialize)]
struct Record {
    id: String,
    name: String,
    #[serde(rename = "type")]
    kind: String,
    content: String,
    proxied: Option<bool>,
    comment: Option<String>,
}

impl Cloudflare {
    pub fn new(
        account: String,
        zone: String,
        key_kind: KeyKind,
        key: Zeroizing<String>,
    ) -> Result<Self, Error> {
        if !provider_id(&account) || !provider_id(&zone) {
            return Err(Error::InvalidConfiguration);
        }
        Ok(Self {
            api: transport::Client::new(key)?,
            account,
            zone,
            key_kind,
        })
    }

    fn tunnels(&self) -> String {
        format!("/accounts/{}/cfd_tunnel", self.account)
    }

    fn records(&self) -> String {
        format!("/zones/{}/dns_records", self.zone)
    }

    async fn lookup_tunnel(&self, intent: &Intent) -> Result<Option<Tunnel>, Error> {
        let name = marker(intent)?;
        let base = self.tunnels();
        let tunnel = if let Some(id) = &intent.id {
            let id = Uuid::parse_str(id).map_err(|_| Error::InvalidConfiguration)?;
            let row = self.api.get::<Tunnel>(&format!("{base}/{id}")).await?;
            if row.as_ref().is_some_and(|row| row.id != id) {
                return Err(Error::BadReply);
            }
            row
        } else {
            let mut rows = self
                .api
                .list::<Tunnel>(&format!("{base}?name={name}&is_deleted=false"))
                .await?;
            if rows.len() > 1 {
                return Err(Error::ForeignTunnel);
            }
            rows.pop()
        };
        match tunnel {
            Some(tunnel) if tunnel.name != name || tunnel.config_src != "cloudflare" => {
                Err(Error::ForeignTunnel)
            }
            Some(tunnel) if tunnel.deleted_at.is_none() => Ok(Some(tunnel)),
            _ => Ok(None),
        }
    }

    async fn require_tunnel(&self, intent: &Intent) -> Result<Tunnel, Error> {
        self.lookup_tunnel(intent)
            .await?
            .ok_or(Error::MissingTunnel)
    }

    async fn named_records(&self, hostname: &str) -> Result<Vec<Record>, Error> {
        validate_hostname(hostname)?;
        let path = format!("{}?name.exact={hostname}", self.records());
        let records = self.api.list::<Record>(&path).await?;
        if records
            .iter()
            .any(|row| row.name != hostname || !provider_id(&row.id))
        {
            return Err(Error::BadReply);
        }
        Ok(records)
    }

    async fn connections(&self, id: Uuid) -> Result<Option<Vec<Value>>, Error> {
        self.api
            .get(&format!("{}/{id}/connections", self.tunnels()))
            .await
    }
}

impl Provider for Cloudflare {
    async fn check_key(&self) -> Result<(), Error> {
        #[derive(Deserialize)]
        struct Verification {
            status: String,
        }
        let path = match self.key_kind {
            KeyKind::User => "/user/tokens/verify".to_owned(),
            KeyKind::Account => format!("/accounts/{}/tokens/verify", self.account),
        };
        let key = self
            .api
            .get::<Verification>(&path)
            .await?
            .ok_or(Error::KeyDenied)?;
        if key.status != "active" {
            return Err(Error::KeyDenied);
        }
        self.api
            .expect::<Value>(Method::GET, &format!("/zones/{}", self.zone), None)
            .await?;
        self.api
            .expect::<Vec<Value>>(
                Method::GET,
                &format!("{}?is_deleted=false&page=1&per_page=1", self.tunnels()),
                None,
            )
            .await?;
        self.api
            .expect::<Vec<Value>>(
                Method::GET,
                &format!("{}?page=1&per_page=1", self.records()),
                None,
            )
            .await?;
        Ok(())
    }

    async fn ensure_tunnel(&self, intent: &Intent) -> Result<String, Error> {
        if let Some(tunnel) = self.lookup_tunnel(intent).await? {
            return Ok(tunnel.id.to_string());
        }
        if intent.id.is_some() {
            return Err(Error::MissingTunnel);
        }
        let name = marker(intent)?;
        #[derive(Deserialize)]
        struct Created {
            id: Uuid,
        }
        match self
            .api
            .expect::<Created>(
                Method::POST,
                &self.tunnels(),
                Some(json!({
                    "name": name, "config_src": "cloudflare"
                })),
            )
            .await
        {
            Ok(tunnel) if !tunnel.id.is_nil() => Ok(tunnel.id.to_string()),
            Ok(_) => Err(Error::BadReply),
            Err(Error::InvalidConfiguration) => self
                .lookup_tunnel(intent)
                .await?
                .map(|tunnel| tunnel.id.to_string())
                .ok_or(Error::InvalidConfiguration),
            Err(error) => Err(error),
        }
    }

    async fn token(&self, tunnel: &Intent) -> Result<ConnectorToken, Error> {
        let tunnel = self.require_tunnel(tunnel).await?;
        let value = self
            .api
            .expect(
                Method::GET,
                &format!("{}/{}/token", self.tunnels(), tunnel.id),
                None,
            )
            .await?;
        ConnectorToken::new(Zeroizing::new(value))
    }

    async fn set_routes(&self, tunnel: &Intent, routes: &[Route]) -> Result<(), Error> {
        let mut names = BTreeSet::new();
        let mut rules = Vec::new();
        for route in routes {
            validate_hostname(&route.hostname)?;
            if !names.insert(&route.hostname) {
                return Err(Error::InvalidConfiguration);
            }
            rules.push(json!({
                "hostname": route.hostname,
                "service": format!("unix:{}", route.origin.path().display()),
                "originRequest": {}
            }));
        }
        rules.push(json!({ "service": "http_status:404" }));
        let tunnel = self.require_tunnel(tunnel).await?;
        self.api
            .expect::<Value>(
                Method::PUT,
                &format!("{}/{}/configurations", self.tunnels(), tunnel.id),
                Some(json!({
                    "config": { "ingress": rules }
                })),
            )
            .await?;
        Ok(())
    }

    async fn ensure_dns(
        &self,
        tunnel: &Intent,
        record: &Intent,
        hostname: &str,
    ) -> Result<String, Error> {
        let tunnel = self.require_tunnel(tunnel).await?;
        let marker = marker(record)?;
        let target = target(tunnel.id);
        let records = self.named_records(hostname).await?;
        match records.as_slice() {
            [row] if owns(row, record, &marker, &target) => return Ok(row.id.clone()),
            [] if record.id.is_none() => {}
            _ => return Err(Error::HostnameOccupied),
        }
        let body = json!({
            "type": "CNAME", "name": hostname, "content": target, "proxied": true, "comment": marker
        });
        match self
            .api
            .expect::<Record>(Method::POST, &self.records(), Some(body))
            .await
        {
            Ok(row)
                if row.name == hostname
                    && provider_id(&row.id)
                    && owns(&row, record, &marker, &target) =>
            {
                Ok(row.id)
            }
            Ok(_) => Err(Error::BadReply),
            Err(Error::InvalidConfiguration) if !self.named_records(hostname).await?.is_empty() => {
                Err(Error::HostnameOccupied)
            }
            Err(error) => Err(error),
        }
    }

    async fn remove_dns(
        &self,
        tunnel: &Intent,
        record: &Intent,
        hostname: &str,
    ) -> Result<(), Error> {
        let marker = marker(record)?;
        // The remembered tunnel ID is needed even if the tunnel is already gone.
        let id = tunnel.id.as_deref().ok_or(Error::InvalidConfiguration)?;
        let target = target(Uuid::parse_str(id).map_err(|_| Error::InvalidConfiguration)?);
        let rows = self.named_records(hostname).await?;
        let mut candidates = rows.iter().filter(|row| {
            record.id.as_ref() == Some(&row.id) || row.comment.as_deref() == Some(&marker)
        });
        let found = candidates.next();
        if candidates.next().is_some() {
            return Err(Error::RecordChanged);
        }
        let path = if let Some(row) = found {
            if !owns(row, record, &marker, &target) {
                return Err(Error::RecordChanged);
            }
            format!("{}/{}", self.records(), row.id)
        } else if let Some(id) = &record.id {
            // A record moved to another name is still present. Never delete it
            // on the basis of an old name or silence from the list endpoint.
            if !provider_id(id) {
                return Err(Error::InvalidConfiguration);
            }
            return if self
                .api
                .get::<Record>(&format!("{}/{id}", self.records()))
                .await?
                .is_some()
            {
                Err(Error::RecordChanged)
            } else {
                Ok(())
            };
        } else {
            return Ok(());
        };
        self.api.delete(&path).await?;
        if self.api.get::<Record>(&path).await?.is_some() {
            return Err(Error::Unavailable);
        }
        Ok(())
    }

    async fn has_connections(&self, tunnel: &Intent) -> Result<bool, Error> {
        let Some(tunnel) = self.lookup_tunnel(tunnel).await? else {
            return Ok(false);
        };
        // A missing connection resource isn't evidence of an empty list.
        let rows = self
            .connections(tunnel.id)
            .await?
            .ok_or(Error::Unavailable)?;
        Ok(!rows.is_empty())
    }

    async fn disconnect(&self, tunnel: &Intent) -> Result<(), Error> {
        let Some(row) = self.lookup_tunnel(tunnel).await? else {
            return Ok(());
        };
        self.api
            .delete(&format!("{}/{}/connections", self.tunnels(), row.id))
            .await?;
        if self.has_connections(tunnel).await? {
            return Err(Error::ConnectionsRemain);
        }
        Ok(())
    }

    async fn remove_tunnel(&self, tunnel: &Intent) -> Result<(), Error> {
        let Some(row) = self.lookup_tunnel(tunnel).await? else {
            return Ok(());
        };
        let connections = self.connections(row.id).await?.ok_or(Error::Unavailable)?;
        if !connections.is_empty() {
            return Err(Error::ConnectionsRemain);
        }
        let path = format!("{}/{}", self.tunnels(), row.id);
        match self.api.delete(&path).await {
            Ok(()) => {}
            Err(Error::InvalidConfiguration) => {
                // A connector may have registered between the read and delete.
                return match self.connections(row.id).await? {
                    Some(rows) if !rows.is_empty() => Err(Error::ConnectionsRemain),
                    _ => Err(Error::InvalidConfiguration),
                };
            }
            Err(error) => return Err(error),
        }
        let known = Intent {
            nonce: tunnel.nonce,
            id: Some(row.id.to_string()),
        };
        if self.lookup_tunnel(&known).await?.is_some() {
            return Err(Error::Unavailable);
        }
        Ok(())
    }
}

fn provider_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn marker(intent: &Intent) -> Result<String, Error> {
    if intent.nonce.is_nil() {
        return Err(Error::InvalidConfiguration);
    }
    Ok(format!("canaveral-{}", intent.nonce.simple()))
}

fn target(id: Uuid) -> String {
    format!("{id}.cfargotunnel.com")
}

fn validate_hostname(name: &str) -> Result<(), Error> {
    if canonical_hostname(name).as_deref() == Ok(name) {
        Ok(())
    } else {
        Err(Error::InvalidConfiguration)
    }
}

fn owns(row: &Record, intent: &Intent, marker: &str, target: &str) -> bool {
    intent.id.as_ref().is_none_or(|id| id == &row.id)
        && row.kind == "CNAME"
        && row.proxied == Some(true)
        && row.comment.as_deref() == Some(marker)
        && row.content == target
}
