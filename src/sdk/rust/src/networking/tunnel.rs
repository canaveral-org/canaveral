use crate::types::TunnelWait;

impl TunnelWait {
    /// What this hostname is waiting for and what the operator can do.
    pub fn explanation(&self) -> &'static str {
        match self {
            Self::TunnelPending => {
                "Canaveral is creating the tunnel at the provider. Check status again shortly."
            }
            Self::TokenPending => {
                "Canaveral is getting the connector token from the provider. Check status again shortly."
            }
            Self::ConnectorPending => {
                "No connector is ready. Check that the tunnel connector is installed and running on an eligible Linux ingress node."
            }
            Self::OnlyOneConnector => {
                "One connector is serving this hostname. For failover, install the connector on a second eligible Linux ingress node."
            }
            Self::OriginPending => {
                "Canaveral is waiting for the private ingress origin. Check the service's replicas and the node's project network."
            }
            Self::RoutesPending => {
                "Canaveral is configuring this hostname at the provider. Check status again shortly."
            }
            Self::DnsPending => {
                "Canaveral is waiting for the provider to confirm the DNS record. Check status again shortly."
            }
            Self::DnsOccupied => {
                "A DNS record already exists at this name. Canaveral preserves existing records. Remove or rename the record before publishing can continue."
            }
            Self::ProviderUnavailable => {
                "The tunnel provider did not respond successfully. Canaveral retries automatically. Check provider status and the control node's network if this persists."
            }
            Self::ProviderRateLimited => {
                "The provider is limiting requests. Wait for Canaveral to retry."
            }
            Self::ProviderKeyDenied => {
                "The provider rejected the key or its permissions. Ask an installation operator to configure a key with tunnel and DNS access."
            }
            Self::ProviderOwnershipChanged => {
                "A provider record no longer matches Canaveral's recorded ownership. Ask an installation operator to check the tunnel and its DNS records before retrying."
            }
            Self::ProviderConfigurationInvalid => {
                "The provider account or zone could not be used. Ask an installation operator to verify the account, zone and key."
            }
            Self::SecretUnavailable => {
                "Control could not open the provider key or connector token. Ask an installation operator to check the wrapping key on the control nodes."
            }
            Self::Withdrawing => {
                "This hostname is being withdrawn. Wait for local closure and provider cleanup."
            }
            Self::Active => "This hostname is serving through two ready connectors.",
            Self::Unknown(_) => {
                "This version cannot explain the tunnel status. Update Canaveral and check status again."
            }
        }
    }
}
