use crate::{CredentialKind, Error, Secret, Uuid};

/// A service-stream credential. Keep this with the person's sign-in.
#[derive(Clone, Debug)]
pub struct ClientDeviceCredential {
    pub id: Uuid,
    token: Secret,
}

impl ClientDeviceCredential {
    pub fn new(id: Uuid, token: Secret) -> Result<Self, Error> {
        if id.is_nil() || CredentialKind::ClientDevice.check(token.expose()).is_err() {
            return Err(Error::InvalidRequest {
                reason: "Invalid client device credential.",
            });
        }
        Ok(Self { id, token })
    }

    pub(crate) fn header(&self) -> zeroize::Zeroizing<String> {
        zeroize::Zeroizing::new(format!("{} {}", self.id, self.token.expose()))
    }

    #[cfg(all(unix, feature = "stored-credentials"))]
    pub(crate) fn token(&self) -> &Secret {
        &self.token
    }
}

#[cfg(all(unix, feature = "stored-credentials"))]
pub(crate) mod local {
    use super::*;
    use crate::{Body, CanaveralClient, ErrorCode, stored::SessionStore};
    use serde_json::json;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use tokio::sync::OnceCell;

    #[derive(Clone)]
    pub(crate) struct LocalDevice {
        pub store: SessionStore,
        pub account: Option<Uuid>,
        pub name: Option<String>,
        bound: Arc<OnceCell<ClientDeviceCredential>>,
        newly_enrolled: Arc<AtomicBool>,
    }

    impl LocalDevice {
        pub(crate) fn new(store: SessionStore) -> Self {
            Self {
                store,
                account: None,
                name: None,
                bound: Arc::default(),
                newly_enrolled: Arc::default(),
            }
        }

        pub(crate) fn take_enrolled(&self) -> bool {
            self.newly_enrolled.swap(false, Ordering::Relaxed)
        }

        pub(crate) async fn bind(
            &self,
            client: &CanaveralClient,
        ) -> Result<ClientDeviceCredential, Error> {
            self.bound.get_or_try_init(|| async {
                let account = match self.account {
                    Some(account) => account,
                    None => client.get_me().await?.value()?.value.account.id,
                };
                let origin = client.origin().clone();
                let mut can_retry = true;
                loop {
                    let store = self.store.clone();
                    let prepare_origin = origin.clone();
                    let (device, pending) = tokio::task::spawn_blocking(move || {
                        store.prepare_device(&prepare_origin, account)
                    }).await.map_err(|_| STORE_FAILED)?.map_err(|_| STORE_FAILED)?;
                    let body = Body::raw(json!({
                        "name": self.name.clone().unwrap_or_else(label),
                        "platform": std::env::consts::OS,
                        "token": device.token().expose(),
                        "newRegistration": pending,
                    }));
                    if let Err(error) = client.bind_client_device(device.id, body).await {
                        match error.code() {
                            Some(ErrorCode::NotFound) => {
                                return Err(Error::InvalidRequest {
                                    reason: "This control node does not support devices yet. Finish updating the control nodes, then connect again.",
                                });
                            }
                            Some(ErrorCode::ClientDeviceRevoked) if can_retry => {
                                let store = self.store.clone();
                                let id = device.id;
                                let origin = origin.clone();
                                tokio::task::spawn_blocking(move || {
                                    store.forget_client_device(&origin, account, id)
                                }).await.map_err(|_| STORE_FAILED)?.map_err(|_| STORE_FAILED)?;
                                can_retry = false;
                                continue;
                            }
                            _ => return Err(error),
                        }
                    }
                    if pending {
                        let store = self.store.clone();
                        let id = device.id;
                        let origin = origin.clone();
                        tokio::task::spawn_blocking(move || {
                            store.confirm_device(&origin, account, id)
                        }).await.map_err(|_| STORE_FAILED)?.map_err(|_| STORE_FAILED)?;
                        self.newly_enrolled.store(true, Ordering::Relaxed);
                    }
                    return Ok(device);
                }
            }).await.cloned()
        }
    }

    fn label() -> String {
        let computer = rustix::system::uname();
        let name = computer.nodename().to_string_lossy();
        let name = name.trim();
        if !name.is_empty() && name.len() <= 64 && !name.chars().any(char::is_control) {
            name.to_owned()
        } else {
            "Client device".to_owned()
        }
    }

    const STORE_FAILED: Error = Error::InvalidRequest {
        reason: "Could not read or save the client device next to this sign-in.",
    };
}
