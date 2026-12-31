use crate::acme::WrappingKey;
use canaveral_domain::{
    ErrorCode, Fingerprint, Version,
    tunnel::{TunnelAccount, TunnelProvider},
};
use canaveral_store::SqliteStore;
use std::{future::Future, pin::Pin};
use uuid::Uuid;

pub type Seal<'a> =
    Pin<Box<dyn Future<Output = Result<(TunnelProvider, Fingerprint), ErrorCode>> + Send + 'a>>;

/// The HTTP adapter has no access to the installation's raw wrapping key.
pub trait Custody: Send + Sync {
    fn verify<'a>(
        &'a self,
        account: TunnelAccount,
        key: zeroize::Zeroizing<String>,
    ) -> Pin<Box<dyn Future<Output = Result<(), ErrorCode>> + Send + 'a>>;
    fn seal<'a>(
        &'a self,
        account: TunnelAccount,
        id: Uuid,
        revision: Version,
        secret: &'a [u8],
    ) -> Seal<'a>;
}

pub struct Installation<F> {
    pub store: std::sync::Arc<SqliteStore>,
    pub key: F,
}

impl<F> Custody for Installation<F>
where
    F: Fn() -> Result<WrappingKey, ErrorCode> + Send + Sync,
{
    fn verify<'a>(
        &'a self,
        account: TunnelAccount,
        key: zeroize::Zeroizing<String>,
    ) -> Pin<Box<dyn Future<Output = Result<(), ErrorCode>> + Send + 'a>> {
        Box::pin(async move {
            use super::{Error, reconcile};
            let client = reconcile::client(&account, key)
                .map_err(|_| ErrorCode::TunnelProviderConfigurationInvalid)?;
            client
                .check_scope(&account.zone_name)
                .await
                .map_err(|error| match error {
                    Error::KeyDenied => ErrorCode::TunnelProviderKeyDenied,
                    Error::InvalidConfiguration => ErrorCode::TunnelProviderConfigurationInvalid,
                    _ => ErrorCode::Unavailable,
                })
        })
    }

    fn seal<'a>(
        &'a self,
        account: TunnelAccount,
        id: Uuid,
        revision: Version,
        secret: &'a [u8],
    ) -> Seal<'a> {
        Box::pin(async move {
            let wrapping = (self.key)()?;
            let wrapping = wrapping
                .check(&self.store)
                .await
                .map_err(|_| ErrorCode::HostnameWrappingKeyUnavailable)?;
            let context =
                serde_json::to_vec(&(&account, revision)).map_err(|_| ErrorCode::Internal)?;
            let fingerprint = wrapping.tunnel_fingerprint(id, &context, secret);
            let key = wrapping
                .seal_tunnel_secret(id, false, secret)
                .map_err(|_| ErrorCode::InvalidRequest)?;
            Ok((
                TunnelProvider {
                    account,
                    credential: id,
                    key_revision: revision,
                    key,
                },
                fingerprint,
            ))
        })
    }
}
