use std::{net::IpAddr, sync::Arc, time::SystemTime};

use canaveral_sdk::{ApiOrigin, ConnectionLink, Uuid};
use hyper::{
    body::Incoming,
    client::conn::http1,
    header::{HeaderValue, HOST},
    service::service_fn,
    upgrade, Request, Response, StatusCode,
};
use hyper_util::rt::TokioIo;
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use rustls::{pki_types::PrivatePkcs8KeyDer, ServerConfig};
use tokio::{
    io::copy_bidirectional,
    net::{TcpListener, TcpStream},
};
use tokio_rustls::TlsAcceptor;

pub(super) async fn fixture(
    daemon: std::net::SocketAddr,
    ip: IpAddr,
) -> (String, ConnectionLink, tokio::task::JoinHandle<()>) {
    let mut authority = CertificateParams::default();
    authority.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = CertifiedIssuer::self_signed(authority, KeyPair::generate().unwrap()).unwrap();
    let mut params = CertificateParams::new(vec![ip.to_string()]).unwrap();
    params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
    let key = KeyPair::generate().unwrap();
    let server = params.signed_by(&key, &ca).unwrap();
    let config =
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![server.der().clone(), ca.der().clone()],
                PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
            )
            .unwrap();
    let accept = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind((ip, 0)).await.unwrap();
    let address = format!("https://{}", listener.local_addr().unwrap());
    let link = ConnectionLink::new(
        Uuid::new_v4(),
        "TLS fixture",
        vec![ApiOrigin::new(address.parse().unwrap()).unwrap()],
        Some(ca.pem().as_bytes()),
        ConnectionLink::DEFAULT_VALIDITY,
        SystemTime::now(),
    )
    .unwrap();
    let proxy = tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let accept = accept.clone();
            tokio::spawn(async move {
                if let Ok(tls) = accept.accept(socket).await {
                    let service = service_fn(move |request| relay(request, daemon));
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(tls), service)
                        .with_upgrades()
                        .await;
                }
            });
        }
    });
    (address, link, proxy)
}

async fn relay(
    mut request: Request<Incoming>,
    daemon: std::net::SocketAddr,
) -> Result<Response<Incoming>, Box<dyn std::error::Error + Send + Sync>> {
    let remote_upgrade = upgrade::on(&mut request);
    // The test terminates TLS in front of a daemon whose origin is loopback.
    // The daemon checks the original Host before agreeing to any upgrade.
    request
        .headers_mut()
        .insert(HOST, HeaderValue::from_str(&daemon.to_string())?);
    let socket = TcpStream::connect(daemon).await?;
    let (mut client, connection) = http1::handshake(TokioIo::new(socket)).await?;
    tokio::spawn(connection.with_upgrades());
    let mut response = client.send_request(request).await?;
    if response.status() == StatusCode::SWITCHING_PROTOCOLS {
        let local_upgrade = upgrade::on(&mut response);
        tokio::spawn(async move {
            if let (Ok(remote), Ok(local)) = tokio::join!(remote_upgrade, local_upgrade) {
                let _ =
                    copy_bidirectional(&mut TokioIo::new(remote), &mut TokioIo::new(local)).await;
            }
        });
    }
    Ok(response)
}
