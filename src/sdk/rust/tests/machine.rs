//! One machine instead of a cluster: each side shows a key that the other one
//! knows.

use canaveral_sdk::{ApiOrigin, CanaveralClient, ClientOptions, Credentials, MachineKeys, Uuid};
use std::{net::SocketAddr, sync::Arc};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        DigitallySignedStruct, DistinguishedName, Error, ServerConfig, SignatureScheme,
        client::danger::HandshakeSignatureValid,
        crypto::{ring, verify_tls13_signature_with_raw_key},
        pki_types::{CertificateDer, PrivatePkcs8KeyDer, SubjectPublicKeyInfoDer, UnixTime},
        server::{
            AlwaysResolvesServerRawPublicKeys,
            danger::{ClientCertVerified, ClientCertVerifier},
        },
        sign::{CertifiedKey, SigningKey},
        version::TLS13,
    },
};

fn signing(seed: u8) -> Arc<dyn SigningKey> {
    let der = [
        &[
            0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22,
            0x04, 0x20,
        ][..],
        &[seed; 32],
    ]
    .concat();
    ring::sign::any_eddsa_type(&PrivatePkcs8KeyDer::from(der)).unwrap()
}

/// In the format that TLS shows it in.
fn public(seed: u8) -> Vec<u8> {
    signing(seed).public_key().unwrap().to_vec()
}

#[derive(Debug)]
struct Operator(Vec<u8>);

impl ClientCertVerifier for Operator {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }
    fn verify_client_cert(
        &self,
        shown: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        match shown.as_ref() == self.0 {
            true => Ok(ClientCertVerified::assertion()),
            false => Err(Error::General("unknown".into())),
        }
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        unreachable!("only TLS 1.3 is used")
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
            &ring::default_provider().signature_verification_algorithms,
        )
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }
    fn requires_raw_public_keys(&self) -> bool {
        true
    }
}

/// A machine with key 1 that knows the operator with key 2, and says so to
/// every request.
async fn machine() -> SocketAddr {
    let own = CertifiedKey::new(vec![CertificateDer::from(public(1))], signing(1));
    let config = ServerConfig::builder_with_protocol_versions(&[&TLS13])
        .with_client_cert_verifier(Arc::new(Operator(public(2))))
        .with_cert_resolver(Arc::new(AlwaysResolvesServerRawPublicKeys::new(Arc::new(
            own,
        ))));
    let tls = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let Ok(mut stream) = tls.accept(stream).await else {
                continue;
            };
            let mut request = [0; 4096];
            let length = stream.read(&mut request).await.unwrap();
            let request = String::from_utf8_lossy(&request[..length]);
            assert!(!request.to_ascii_lowercase().contains("authorization"));
            let answer = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                          content-length: 12\r\nconnection: close\r\n\r\n{\"own\":true}";
            stream.write_all(answer.as_bytes()).await.unwrap();
            let _ = stream.shutdown().await;
        }
    });
    address
}

#[tokio::test]
async fn only_the_two_known_keys_meet() {
    let address = machine().await;
    let ask = async |machine: u8, operator: u8| {
        let origin = ApiOrigin::new(format!("https://{address}").parse().unwrap()).unwrap();
        let mut options = ClientOptions::new(origin, Credentials::anonymous());
        options.read_retries = 0;
        options.machine = Some(MachineKeys {
            machine: public(machine)[12..].try_into().unwrap(),
            operator: [operator; 32].into(),
        });
        assert!(format!("{options:?}").contains("MachineKeys([redacted])"));
        let client = CanaveralClient::new(options).unwrap();
        client.get_node_system(Uuid::nil()).untyped().await
    };
    assert_eq!(ask(1, 2).await.unwrap().data["own"], true);
    // Another machine at this address, and an operator that it does not know.
    assert!(ask(3, 2).await.is_err());
    assert!(ask(1, 3).await.is_err());
}
