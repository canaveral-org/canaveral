use std::{iter, sync::Arc};

use rustls::{
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{verify_tls12_signature, verify_tls13_signature, WebPkiSupportedAlgorithms},
    pki_types::{CertificateDer, ServerName, UnixTime},
    CertificateError, ClientConfig, DigitallySignedStruct, Error, SignatureScheme,
};
use security_framework::{
    certificate::SecCertificate, policy::SecPolicy, secure_transport::SslProtocolSide,
    trust::SecTrust,
};
use security_framework_sys::base::{errSecHostNameMismatch, errSecNotTrusted};

use crate::ConfigError;

pub(super) fn config() -> Result<ClientConfig, ConfigError> {
    let provider = rustls::crypto::ring::default_provider();
    let verifier = SystemTrust(provider.signature_verification_algorithms);
    Ok(ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .map_err(|_| ConfigError::Unavailable)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth())
}

#[derive(Debug)]
struct SystemTrust(WebPkiSupportedAlgorithms);

impl ServerCertVerifier for SystemTrust {
    fn verify_server_cert(
        &self,
        end: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        let certs = iter::once(end)
            .chain(intermediates)
            .map(|cert| SecCertificate::from_der(cert.as_ref()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| Error::InvalidCertificate(CertificateError::BadEncoding))?;
        let policy = SecPolicy::create_ssl(SslProtocolSide::SERVER, Some(&server.to_str()));
        let mut trust = SecTrust::create_with_certificates(&certs, &[policy])
            .map_err(|_| Error::InvalidCertificate(CertificateError::BadEncoding))?;
        // Do not block a Tokio worker on fetching a missing intermediate.
        trust.set_network_fetch_allowed(false).map_err(|_| {
            Error::InvalidCertificate(CertificateError::ApplicationVerificationFailure)
        })?;
        trust.evaluate_with_error().map_err(|error| {
            let reason = match error.code() {
                code if code == errSecHostNameMismatch as isize => {
                    CertificateError::NotValidForName
                }
                code if code == errSecNotTrusted as isize => CertificateError::UnknownIssuer,
                _ => CertificateError::ApplicationVerificationFailure,
            };
            Error::InvalidCertificate(reason)
        })?;
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls12_signature(message, cert, signature, &self.0)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature(message, cert, signature, &self.0)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_schemes()
    }
}
