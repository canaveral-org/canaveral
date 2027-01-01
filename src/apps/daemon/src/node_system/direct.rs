//! Reaches one machine without its cluster: when that is down, or when the
//! machine has not joined. Canaveral OS starts this process when somebody
//! connects, and gives it an account without rights.
//!
//! TLS 1.3 in which each side shows one Ed25519 key that the other side knows.
//! There are no names, certificates or authorities. Behind it is the API of
//! the system of this machine, and nothing else.

use axum::Router;
use base64::{Engine, engine::general_purpose::STANDARD};
use hyper_util::{rt::TokioIo, service::TowerToHyperService};
use rustls::{
    DigitallySignedStruct, DistinguishedName, Error, ServerConfig, SignatureScheme,
    crypto::{CryptoProvider, ring as provider, verify_tls13_signature_with_raw_key},
    pki_types::{CertificateDer, PrivatePkcs8KeyDer, SubjectPublicKeyInfoDer, UnixTime},
    server::{
        AlwaysResolvesServerRawPublicKeys,
        danger::{ClientCertVerified, ClientCertVerifier},
    },
    sign::CertifiedKey,
};
use std::{
    collections::VecDeque,
    io,
    net::{IpAddr, Ipv6Addr},
    path::Path,
    sync::Arc,
    time::Duration,
};
use tokio::{
    net::{TcpListener, TcpStream},
    task::{AbortHandle, JoinSet},
};
use tokio_rustls::{TlsAcceptor, server::TlsStream};
use uuid::Uuid;

/// For the whole handshake, so that nobody stays by sending a byte at a time.
const HANDSHAKE: Duration = Duration::from_secs(5);
/// For everything that an operator does with one connection.
const CONNECTION: Duration = Duration::from_secs(60);
/// The process ends after this long without a connection. The system keeps the
/// socket and starts it again.
const IDLE: Duration = Duration::from_secs(30);
/// The process takes nobody new after this long, also when it is never idle.
/// The next one reads the keys again, so a removed key stops working.
const LIFE: Duration = Duration::from_mins(5);
/// Connections that have not shown a key. When there are more, the network with
/// the most of them loses its oldest one. Refusing new ones, or dropping the
/// oldest of all, would let one stranger lock an operator out.
const STRANGERS: usize = 32;
const OPERATORS: usize = 8;
const MOST_KEYS: usize = 16;

/// What comes before a key in the format that TLS wants.
const PUBLIC: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];
const PRIVATE: [u8; 16] = [
    0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20,
];

/// Which key an operator showed: the label that it got at the installation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Operator(pub String);

#[derive(Debug)]
struct Known {
    keys: Vec<(Vec<u8>, Operator)>,
    provider: Arc<CryptoProvider>,
}

impl Known {
    fn find(&self, shown: &CertificateDer<'_>) -> Option<&Operator> {
        let mut keys = self.keys.iter();
        keys.find(|(key, _)| key == shown.as_ref())
            .map(|(_, operator)| operator)
    }
}

impl ClientCertVerifier for Known {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        shown: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        self.find(shown)
            .map(|_| ClientCertVerified::assertion())
            .ok_or_else(|| Error::General("this machine does not know the key".into()))
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, Error> {
        Err(Error::General("only TLS 1.3 is used".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        shown: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, Error> {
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

/// The identity of this machine and who may reach it.
pub struct Door {
    pub machine: Uuid,
    tls: Arc<ServerConfig>,
    known: Arc<Known>,
}

impl Door {
    /// From the three files of the installation, which the system hands over in
    /// `folder`.
    pub fn read(folder: &Path) -> io::Result<Self> {
        let text = |name: &str| std::fs::read_to_string(folder.join(name));
        Self::new(
            &text("machine-id")?,
            &text("machine-key")?,
            &text("operator-keys")?,
        )
        .ok_or_else(|| io::Error::other("the keys for direct access are damaged"))
    }

    fn new(machine: &str, key: &str, operators: &str) -> Option<Self> {
        let machine = machine.trim_end();
        if machine.len() != 32 {
            return None;
        }
        let provider = Arc::new(provider::default_provider());
        let own = [&PRIVATE[..], &from_hex(key.trim_end())?].concat();
        let own = provider::sign::any_eddsa_type(&PrivatePkcs8KeyDer::from(own)).ok()?;
        let shown = own.public_key()?.to_vec();
        let own = Arc::new(CertifiedKey::new(vec![CertificateDer::from(shown)], own));
        let known = Arc::new(Known {
            keys: operators
                .lines()
                .map(operator)
                .collect::<Option<Vec<_>>>()
                .filter(|keys| (1..=MOST_KEYS).contains(&keys.len()))?,
            provider: provider.clone(),
        });
        let mut tls = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .ok()?
            .with_client_cert_verifier(known.clone())
            .with_cert_resolver(Arc::new(AlwaysResolvesServerRawPublicKeys::new(own)));
        tls.alpn_protocols = vec![b"http/1.1".to_vec()];
        Some(Self {
            machine: Uuid::try_parse(machine).ok()?,
            tls: Arc::new(tls),
            known,
        })
    }

    /// Serves everybody who shows a known key, until nobody came for a while or
    /// its time is over.
    pub async fn serve(self, listener: TcpListener, router: Router) {
        self.serve_until(listener, router, IDLE, LIFE).await;
    }

    async fn serve_until(
        self,
        listener: TcpListener,
        router: Router,
        idle: Duration,
        life: Duration,
    ) {
        let mut handshakes = JoinSet::new();
        let mut waiting = VecDeque::<(IpAddr, AbortHandle)>::new();
        let mut connections = JoinSet::new();
        let end = tokio::time::sleep(life);
        tokio::pin!(end);
        loop {
            let alone = handshakes.is_empty() && connections.is_empty();
            // Who comes now waits in the socket for the next process.
            let over = end.is_elapsed();
            if over && alone {
                return;
            }
            tokio::select! {
                () = &mut end, if !over => {}
                accepted = listener.accept(), if !over => {
                    let Ok((stream, from)) = accepted else {
                        // For example too many open files.
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    };
                    waiting.retain(|(_, one)| !one.is_finished());
                    if waiting.len() >= STRANGERS {
                        let networks: Vec<_> = waiting.iter().map(|(from, _)| *from).collect();
                        if let Some((_, one)) = waiting.remove(first_to_go(&networks)) {
                            one.abort();
                        }
                    }
                    let tls = TlsAcceptor::from(self.tls.clone());
                    let one = handshakes.spawn(handshake(tls, stream));
                    waiting.push_back((network(from.ip()), one));
                }
                Some(done) = handshakes.join_next() => {
                    let Ok(Some(stream)) = done else { continue };
                    let shown = stream.get_ref().1.peer_certificates();
                    let operator = shown.and_then(|shown| self.known.find(shown.first()?)).cloned();
                    let Some(operator) = operator else { continue };
                    if connections.len() >= OPERATORS {
                        tracing::warn!(operator = operator.0, "too many operators at once");
                        continue;
                    }
                    connections.spawn(connection(stream, operator, router.clone()));
                }
                Some(_) = connections.join_next() => {}
                () = tokio::time::sleep(idle), if alone => return,
            }
        }
    }
}

/// Who can have many addresses counts as one: a whole network in IPv6.
fn network(address: IpAddr) -> IpAddr {
    match address.to_canonical() {
        IpAddr::V6(address) => {
            Ipv6Addr::from_bits(address.to_bits() & !u128::from(u64::MAX)).into()
        }
        address @ IpAddr::V4(_) => address,
    }
}

/// The place of the oldest one from the network that has the most.
fn first_to_go(waiting: &[IpAddr]) -> usize {
    let count = |from: &IpAddr| waiting.iter().filter(|other| *other == from).count();
    let most = waiting.iter().map(count).max();
    let mut places = waiting.iter();
    places
        .position(|from| Some(count(from)) == most)
        .unwrap_or_default()
}

async fn handshake(tls: TlsAcceptor, stream: TcpStream) -> Option<TlsStream<TcpStream>> {
    tokio::time::timeout(HANDSHAKE, tls.accept(stream))
        .await
        .ok()?
        .ok()
}

async fn connection(stream: TlsStream<TcpStream>, operator: Operator, router: Router) {
    let router = router.layer(axum::Extension(operator));
    let service = TowerToHyperService::new(router);
    let served =
        hyper::server::conn::http1::Builder::new().serve_connection(TokioIo::new(stream), service);
    let _ = tokio::time::timeout(CONNECTION, served).await;
}

/// One line of `operator-keys`: the kind, the key and its label.
fn operator(line: &str) -> Option<(Vec<u8>, Operator)> {
    let mut parts = line.split(' ');
    let (kind, key, label) = (parts.next()?, parts.next()?, parts.next()?);
    let key = STANDARD.decode(key).ok().filter(|key| key.len() == 32)?;
    (kind == "ed25519" && parts.next().is_none() && !label.is_empty() && super::fits(label, 64))
        .then(|| ([&PUBLIC[..], &key].concat(), Operator(label.into())))
}

fn from_hex(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut bytes = [0; 32];
    for (byte, digits) in bytes.iter_mut().zip(text.as_bytes().chunks(2)) {
        *byte = u8::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()?;
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node_system::{Answer, Order, Request, tests::system};
    use rustls::{
        ClientConfig,
        client::{
            AlwaysResolvesClientRawPublicKeys,
            danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
        },
        pki_types::ServerName,
    };
    use std::{net::SocketAddr, path::PathBuf};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    const MACHINE: &str = "0123456789abcdef0123456789abcdef";

    fn seed(byte: u8) -> String {
        format!("{byte:02x}").repeat(32)
    }

    fn public(byte: u8) -> Vec<u8> {
        let key = ed25519_dalek::SigningKey::from_bytes(&[byte; 32]);
        key.verifying_key().as_bytes().to_vec()
    }

    fn line(byte: u8, label: &str) -> String {
        format!("ed25519 {} {label}\n", STANDARD.encode(public(byte)))
    }

    #[derive(Debug)]
    struct Machine(Vec<u8>, Arc<CryptoProvider>);

    impl ServerCertVerifier for Machine {
        fn verify_server_cert(
            &self,
            shown: &CertificateDer<'_>,
            _: &[CertificateDer<'_>],
            _: &ServerName<'_>,
            _: &[u8],
            _: UnixTime,
        ) -> Result<ServerCertVerified, Error> {
            assert_eq!(shown.as_ref(), self.0);
            Ok(ServerCertVerified::assertion())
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
                &self.1.signature_verification_algorithms,
            )
        }
        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            vec![SignatureScheme::ED25519]
        }
        fn requires_raw_public_keys(&self) -> bool {
            true
        }
    }

    /// One request of an operator with this key. `None` when the machine does
    /// not let them in.
    async fn ask(address: SocketAddr, key: u8, request: &str) -> Option<String> {
        let provider = Arc::new(provider::default_provider());
        let own = [&PRIVATE[..], &[key; 32]].concat();
        let own = provider::sign::any_eddsa_type(&PrivatePkcs8KeyDer::from(own)).unwrap();
        let shown = own.public_key().unwrap().to_vec();
        let own = Arc::new(CertifiedKey::new(vec![CertificateDer::from(shown)], own));
        let machine = Machine([&PUBLIC[..], &public(1)].concat(), provider.clone());
        let config = ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(machine))
            .with_client_cert_resolver(Arc::new(AlwaysResolvesClientRawPublicKeys::new(own)));
        let stream = TcpStream::connect(address).await.unwrap();
        let name = ServerName::try_from("machine").unwrap();
        let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
        let mut stream = connector.connect(name, stream).await.ok()?;
        stream.write_all(request.as_bytes()).await.ok()?;
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await.ok()?;
        (!answer.is_empty()).then_some(answer)
    }

    fn get(path: &str) -> String {
        format!("GET {path} HTTP/1.1\r\nHost: machine\r\nConnection: close\r\n\r\n")
    }

    /// Stands in for the system of the machine: tells its state, accepts a
    /// restart, and does nothing else.
    fn boundary(folder: &Path) -> PathBuf {
        let socket = folder.join("control.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let mut stream = BufReader::new(stream);
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                let answer = match serde_json::from_str(&line).unwrap() {
                    Request::Status {} => Answer::Status(Box::new(system(7))),
                    Request::Restart(Order { boot_id, .. }) if boot_id.as_u128() == 7 => {
                        Answer::Accepted
                    }
                    _ => Answer::Unsupported,
                };
                let answer = serde_json::to_vec(&answer).unwrap();
                stream.get_mut().write_all(&answer).await.unwrap();
            }
        });
        socket
    }

    #[tokio::test]
    async fn only_a_known_key_reaches_this_one_machine() {
        let folder = tempfile::tempdir().unwrap();
        for (name, content) in [
            ("machine-id", format!("{MACHINE}\n")),
            ("machine-key", format!("{}\n", seed(1))),
            ("operator-keys", line(2, "first") + &line(3, "second")),
        ] {
            std::fs::write(folder.path().join(name), content).unwrap();
        }
        let door = Door::read(folder.path()).unwrap();
        let id = door.machine;
        let router = crate::machine_router(id, &boundary(folder.path()));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let served = tokio::spawn(door.serve_until(listener, router, Duration::from_secs(1), LIFE));

        // Whoever says nothing keeps nobody out.
        let mut strangers = Vec::new();
        for _ in 0..STRANGERS + 4 {
            strangers.push(TcpStream::connect(address).await.unwrap());
        }
        let own = format!("/api/v1/nodes/{id}/system");
        for key in [2, 3] {
            let answer = ask(address, key, &get(&own)).await.unwrap();
            assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
            assert!(answer.contains(r#""state":"current""#), "{answer}");
            assert!(answer.contains(r#""version":"7""#), "{answer}");
        }
        assert_eq!(ask(address, 4, &get(&own)).await, None);

        let restart = |boot: u128| {
            let body = format!(r#"{{"bootId":"{}"}}"#, Uuid::from_u128(boot));
            format!(
                "POST {own}/restart HTTP/1.1\r\nHost: machine\r\nConnection: close\r\n\
                 Operation-Id: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                Uuid::from_u128(9),
                body.len(),
            )
        };
        let answer = ask(address, 2, &restart(7)).await.unwrap();
        assert!(answer.contains(r#""outcome":"accepted""#), "{answer}");
        let answer = ask(address, 2, &restart(8)).await.unwrap();
        assert!(answer.contains(r#""outcome":"unsupported""#), "{answer}");
        let answer = ask(address, 2, &get(&format!("{own}/network"))).await;
        let answer = answer.unwrap();
        assert!(answer.contains(r#""outcome":"unsupported""#), "{answer}");

        // Only the cluster knows what still needs the one for containers.
        for (replaces, outcome) in [
            (r#"["containers"]"#, "in_use"),
            (r#"["marker"]"#, "unsupported"),
        ] {
            let body = format!(
                r#"{{"bootId":"{}","replaces":{replaces},"runtimes":[]}}"#,
                Uuid::from_u128(7)
            );
            let choose = format!(
                "PUT {own}/runtimes HTTP/1.1\r\nHost: machine\r\nConnection: close\r\n\
                 Operation-Id: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                Uuid::from_u128(9),
                body.len(),
            );
            let answer = ask(address, 2, &choose).await.unwrap();
            assert!(
                answer.contains(&format!(r#""outcome":"{outcome}""#)),
                "{answer}"
            );
        }

        let other = Uuid::from_u128(1);
        for path in [
            format!("/api/v1/nodes/{other}/system"),
            format!("/api/v1/nodes/{id}"),
            "/api/v1/nodes".into(),
        ] {
            let answer = ask(address, 2, &get(&path)).await.unwrap();
            assert!(answer.starts_with("HTTP/1.1 404"), "{path}: {answer}");
        }
        drop(strangers);
        // The system starts it again when somebody comes.
        let ended = tokio::time::timeout(Duration::from_secs(10), served).await;
        ended.expect("it ends when nobody comes").unwrap();
    }

    #[tokio::test]
    async fn a_stranger_keeps_no_process_with_old_keys_alive() {
        let door = Door::new(MACHINE, &seed(1), &line(2, "me")).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (idle, life) = (Duration::from_secs(1), Duration::from_secs(2));
        let served = tokio::spawn(door.serve_until(listener, Router::new(), idle, life));
        let stranger = tokio::spawn(async move {
            while let Ok(_stream) = TcpStream::connect(address).await {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        });
        let ended = tokio::time::timeout(Duration::from_secs(20), served).await;
        ended.expect("it ends although somebody comes").unwrap();
        stranger.await.unwrap();
    }

    #[test]
    fn a_flood_drops_its_own_connections_first() {
        let from = |text: &str| network(text.parse().unwrap());
        let (operator, flood) = (from("192.0.2.7"), from("198.51.100.9"));
        assert_eq!(first_to_go(&[operator, flood, flood]), 1);
        assert_eq!(first_to_go(&[flood, operator, flood]), 0);
        // One each: the oldest.
        assert_eq!(first_to_go(&[operator, flood]), 0);
        assert_eq!(from("::ffff:192.0.2.7"), operator);
        assert_eq!(from("2001:db8::1"), from("2001:db8::ffff:0:0:1"));
        assert_ne!(from("2001:db8::1"), from("2001:db8:0:1::1"));
    }

    #[test]
    fn damaged_keys_open_nothing() {
        let good = line(2, "me");
        assert!(Door::new(MACHINE, &seed(1), &good).is_some());
        for (machine, key, operators) in [
            ("0123", seed(1), good.clone()),
            (MACHINE, "00".into(), good.clone()),
            (MACHINE, seed(1), String::new()),
            (MACHINE, seed(1), good.clone() + "ed25519 AAAA other\n"),
            (MACHINE, seed(1), good.replace("ed25519", "rsa")),
            (MACHINE, seed(1), good.replace(" me", "")),
            (MACHINE, seed(1), good.repeat(MOST_KEYS + 1)),
        ] {
            assert!(Door::new(machine, &key, &operators).is_none());
        }
    }
}
