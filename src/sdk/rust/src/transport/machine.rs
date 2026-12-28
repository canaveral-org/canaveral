//! TLS with one machine instead of a cluster. Each side shows one Ed25519 key
//! that the other side knows, so there are no names and no authorities.

use rustls::{
    client::{
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
        AlwaysResolvesClientRawPublicKeys,
    },
    crypto::{ring as provider, verify_tls13_signature_with_raw_key, CryptoProvider},
    pki_types::{
        CertificateDer, PrivatePkcs8KeyDer, ServerName, SubjectPublicKeyInfoDer, UnixTime,
    },
    sign::CertifiedKey,
    ClientConfig, DigitallySignedStruct, Error, SignatureScheme,
};
use std::sync::Arc;
use zeroize::Zeroizing;

/// Who the machine is and who asks. The installation of a machine makes both.
#[derive(Clone)]
pub struct MachineKeys {
    /// The public key of the machine. Nobody else gets a request.
    pub machine: [u8; 32],
    /// The private key of the operator.
    pub operator: Zeroizing<[u8; 32]>,
}

impl std::fmt::Debug for MachineKeys {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("MachineKeys([redacted])")
    }
}

/// What comes before a key in the format that TLS wants.
const PUBLIC: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];
const PRIVATE: [u8; 16] = [
    0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20,
];

#[derive(Debug)]
struct Only {
    key: Vec<u8>,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for Only {
    fn verify_server_cert(
        &self,
        shown: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        if shown.as_ref() == self.key {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(Error::General("this is another machine".into()))
        }
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(Error::General("only TLS 1.3 is used".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        shown: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature_with_raw_key(
            message,
            &SubjectPublicKeyInfoDer::from(shown.as_ref()),
            signature,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }

    fn requires_raw_public_keys(&self) -> bool {
        true
    }
}

pub(super) fn tls(keys: &MachineKeys) -> Result<ClientConfig, Error> {
    let provider = Arc::new(provider::default_provider());
    let own = Zeroizing::new([&PRIVATE[..], &keys.operator[..]].concat());
    let own = provider::sign::any_eddsa_type(&PrivatePkcs8KeyDer::from(&own[..]))?;
    let shown = own.public_key().ok_or(Error::HandshakeNotComplete)?;
    let shown = CertificateDer::from(shown.to_vec());
    let own = Arc::new(CertifiedKey::new(vec![shown], own));
    let machine = Arc::new(Only {
        key: [&PUBLIC[..], &keys.machine].concat(),
        provider: provider.clone(),
    });
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(machine)
        .with_client_cert_resolver(Arc::new(AlwaysResolvesClientRawPublicKeys::new(own)));
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    config.enable_sni = false;
    Ok(config)
}
