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
    use crate::{stored::SessionStore, Body, CanaveralClient, ErrorCode};
    use serde_json::json;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    use tokio::sync::OnceCell;

    #[derive(Clone)]
    pub(crate) struct LocalDevice {
        pub store: SessionStore,
        pub account: Option<Uuid>,
        bound: Arc<OnceCell<ClientDeviceCredential>>,
        newly_enrolled: Arc<AtomicBool>,
    }

    impl LocalDevice {
        pub fn new(store: SessionStore) -> Self {
            Self {
                store,
                account: None,
                bound: Arc::default(),
                newly_enrolled: Arc::default(),
            }
        }

        pub fn take_enrolled(&self) -> bool {
            self.newly_enrolled.swap(false, Ordering::Relaxed)
        }

        pub async fn bind(
            &self,
            client: &CanaveralClient,
        ) -> Result<ClientDeviceCredential, Error> {
            self.bound.get_or_try_init(|| async {
                let account = match self.account {
                    Some(account) => account,
                    None => client.get_me().await?.value()?.value.account.id,
                };
                let origin = client.origin().clone();
                let store = self.store.clone();
                let prepare_origin = origin.clone();
                let (device, pending) = tokio::task::spawn_blocking(move || {
                    store.prepare_device(&prepare_origin, account)
                }).await.map_err(|_| STORE_FAILED)?.map_err(|_| STORE_FAILED)?;
                let body = Body::raw(json!({
                    "name": label(),
                    "platform": std::env::consts::OS,
                    "token": device.token().expose(),
                    "newRegistration": pending,
                }));
                if let Err(error) = client.bind_client_device(device.id, body).await {
                    if error.code() == Some(&ErrorCode::NotFound) {
                        return Err(Error::InvalidRequest {
                            reason: "This control node does not support devices yet. Finish updating the control nodes, then connect again.",
                        });
                    }
                    if error.code() == Some(&ErrorCode::ClientDeviceRevoked) && !pending {
                        let store = self.store.clone();
                        let id = device.id;
                        let origin = origin.clone();
                        tokio::task::spawn_blocking(move || store.forget_client_device(&origin, account, id))
                            .await.map_err(|_| STORE_FAILED)?.map_err(|_| STORE_FAILED)?;
                    }
                    return Err(error);
                }
                if pending {
                    let store = self.store.clone();
                    let id = device.id;
                    tokio::task::spawn_blocking(move || {
                        store.confirm_device(&origin, account, id)
                    }).await.map_err(|_| STORE_FAILED)?.map_err(|_| STORE_FAILED)?;
                    self.newly_enrolled.store(true, Ordering::Relaxed);
                }
                Ok(device)
            }).await.cloned()
        }
    }

    fn label() -> &'static str {
        match std::env::consts::OS {
            "macos" => "Mac",
            "linux" => "Linux device",
            _ => "Client device",
        }
    }

    const STORE_FAILED: Error = Error::InvalidRequest {
        reason: "Could not read or save the client device next to this sign-in.",
    };
}
