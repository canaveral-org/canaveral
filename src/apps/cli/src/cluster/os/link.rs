//! The encrypted link to a machine that started from an install medium of this
//! user: TLS 1.3 in which each side shows one Ed25519 key that the other side
//! already knows. The installer in Canaveral OS has the other half.
//!
//! Each message is one line of JSON.

use super::medium::Record;
use rustls::{
    ClientConfig, ClientConnection, DigitallySignedStruct, Error, SignatureScheme, StreamOwned,
    client::{
        AlwaysResolvesClientRawPublicKeys,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    crypto::{CryptoProvider, ring as provider, verify_tls13_signature_with_raw_key},
    pki_types::{
        CertificateDer, PrivatePkcs8KeyDer, ServerName, SubjectPublicKeyInfoDer, UnixTime,
    },
    sign::CertifiedKey,
};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    io::{self, BufRead, BufReader, ErrorKind, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream, UdpSocket},
    sync::Arc,
    time::{Duration, Instant},
};

pub(super) const PORT: u16 = 7391;
const PROTOCOL: &str = "canaveral-setup/1";
const LONGEST_MESSAGE: u64 = 512 * 1024;
/// How long somebody has to show that they are the right machine.
const PATIENCE: Duration = Duration::from_secs(5);
/// A machine that installs says at least every five seconds that it is there.
pub(super) const SILENCE: Duration = Duration::from_secs(60);
/// Each one costs a few seconds at most, and a real network has far fewer.
const MOST_ANSWERS: usize = 1024;

/// What comes before a key in the format that TLS wants.
const PUBLIC: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];
const PRIVATE: [u8; 16] = [
    0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20,
];

#[derive(Debug)]
struct OnlyKey {
    key: Vec<u8>,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for OnlyKey {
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
            Err(Error::General("this is not the expected key".into()))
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

fn config(record: &Record) -> Option<Arc<ClientConfig>> {
    // Deprecated because a recording could be read by a later quantum computer.
    // A join code works once and expires, so it is worthless by then. A recovery
    // key is not, for somebody who then also has the disk.
    #[allow(
        deprecated,
        reason = "a join code expires long before a recording could be read"
    )]
    let provider = Arc::new(provider::default_provider());
    let own = [&PRIVATE[..], &from_hex(&record.operator)?].concat();
    let own = provider::sign::any_eddsa_type(&PrivatePkcs8KeyDer::from(own)).ok()?;
    let shown = own.public_key()?.to_vec();
    let own = Arc::new(CertifiedKey::new(vec![CertificateDer::from(shown)], own));
    let other = Arc::new(OnlyKey {
        key: [&PUBLIC[..], &from_hex(&record.medium)?].concat(),
        provider: provider.clone(),
    });
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .ok()?
        .dangerous()
        .with_custom_certificate_verifier(other)
        .with_client_cert_resolver(Arc::new(AlwaysResolvesClientRawPublicKeys::new(own)));
    config.alpn_protocols = vec![PROTOCOL.as_bytes().to_vec()];
    config.enable_sni = false;
    Some(Arc::new(config))
}

pub(super) fn from_hex(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut bytes = [0; 32];
    for (byte, digits) in bytes.iter_mut().zip(text.as_bytes().chunks(2)) {
        *byte = u8::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()?;
    }
    Some(bytes)
}

/// A connection for something that has to be over at a certain moment, also
/// when the other side sends one byte at a time.
struct Until {
    stream: TcpStream,
    end: Instant,
}

impl Until {
    fn left(&self) -> io::Result<Option<Duration>> {
        match self.end.saturating_duration_since(Instant::now()) {
            Duration::ZERO => Err(too_slow()),
            left => Ok(Some(left)),
        }
    }
}

fn too_slow() -> io::Error {
    io::Error::new(ErrorKind::TimedOut, "it took too long to answer")
}

/// The systems have two names for a time that is over.
fn in_time<T>(result: io::Result<T>) -> io::Result<T> {
    result.map_err(|error| match error.kind() {
        ErrorKind::WouldBlock | ErrorKind::TimedOut => too_slow(),
        _ => error,
    })
}

impl Read for Until {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.stream.set_read_timeout(self.left()?)?;
        in_time(self.stream.read(buffer))
    }
}

impl Write for Until {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.stream.set_write_timeout(self.left()?)?;
        in_time(self.stream.write(buffer))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

pub(super) struct Link(BufReader<StreamOwned<ClientConnection, Until>>);

impl Link {
    /// Fails unless the machine at `address` started from this medium.
    pub(super) fn open(record: &Record, address: SocketAddr) -> io::Result<Self> {
        let config = config(record).ok_or_else(|| {
            io::Error::other("the key of this medium on this computer is damaged")
        })?;
        let end = Instant::now() + PATIENCE;
        let stream = in_time(TcpStream::connect_timeout(&address, PATIENCE))?;
        let mut stream = Until { stream, end };
        let name = ServerName::try_from("canaveral-setup").expect("a valid name");
        let mut connection = ClientConnection::new(config, name).map_err(io::Error::other)?;
        while connection.is_handshaking() {
            connection
                .complete_io(&mut stream)
                .map_err(|error| match error.kind() {
                    ErrorKind::InvalidData => {
                        io::Error::other("it did not start from this medium of yours")
                    }
                    _ => error,
                })?;
        }
        if connection.alpn_protocol() != Some(PROTOCOL.as_bytes()) {
            return Err(io::Error::other("the machine speaks another protocol"));
        }
        Ok(Self(BufReader::new(StreamOwned::new(connection, stream))))
    }

    /// The next message, if all of it comes within this time.
    pub(super) fn receive<T: DeserializeOwned>(&mut self, limit: Duration) -> io::Result<T> {
        self.0.get_mut().sock.end = Instant::now() + limit;
        let mut line = Vec::new();
        (&mut self.0)
            .take(LONGEST_MESSAGE)
            .read_until(b'\n', &mut line)?;
        if line.pop() != Some(b'\n') {
            return Err(io::Error::other("the machine hung up"));
        }
        serde_json::from_slice(&line).map_err(|_| {
            io::Error::other("the machine sent something that this version does not know")
        })
    }

    pub(super) fn send(&mut self, message: &impl Serialize) -> io::Result<()> {
        let mut line = serde_json::to_vec(message)?;
        line.push(b'\n');
        self.0.get_mut().sock.end = Instant::now() + SILENCE;
        self.0.get_mut().write_all(&line)?;
        self.0.get_mut().flush()
    }
}

/// The address for everybody on the network of this address. The system knows one
/// too, but not when somebody gave it only an address and a netmask.
fn everybody(address: Ipv4Addr, netmask: Ipv4Addr) -> Ipv4Addr {
    Ipv4Addr::from(u32::from(address) | !u32::from(netmask))
}

/// The address for everybody on each network that this computer is part of. A
/// question to 255.255.255.255 reaches only one of them.
pub(super) fn networks() -> Vec<Ipv4Addr> {
    #[cfg(unix)]
    {
        use nix::{ifaddrs::getifaddrs, net::if_::InterfaceFlags};
        let mut networks: Vec<_> = getifaddrs()
            .into_iter()
            .flatten()
            .filter(|interface| {
                interface
                    .flags
                    .contains(InterfaceFlags::IFF_UP | InterfaceFlags::IFF_BROADCAST)
            })
            .filter_map(|interface| {
                let address = interface.address?.as_sockaddr_in()?.ip();
                let netmask = interface.netmask?.as_sockaddr_in()?.ip();
                Some(everybody(address, netmask))
            })
            .collect();
        networks.sort();
        networks.dedup();
        if !networks.is_empty() {
            return networks;
        }
    }
    vec![Ipv4Addr::BROADCAST]
}

/// Asks these networks who started from one of these media. An answer only says
/// where to look: [`Link::open`] finds out whether it is true.
pub(super) fn find(
    records: &[Record],
    networks: &[Ipv4Addr],
    port: u16,
) -> io::Result<Vec<(usize, SocketAddr)>> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    socket.set_broadcast(true)?;
    let mut found = Vec::new();
    // The network may lose a question or an answer.
    for _ in 0..3 {
        for record in records {
            let question = format!("{PROTOCOL} find {}\n", record.id);
            // One network that is down does not hide the others.
            let mut sent = Err(ErrorKind::NetworkUnreachable.into());
            for &network in networks {
                sent = sent.or(socket.send_to(question.as_bytes(), (network, port)));
            }
            sent?;
        }
        let end = Instant::now() + Duration::from_millis(700);
        while let Some(left) = end
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero())
        {
            socket.set_read_timeout(Some(left))?;
            let mut said = [0; 128];
            let Ok((length, from)) = socket.recv_from(&mut said) else {
                break;
            };
            let which = records.iter().position(|record| {
                said[..length] == *format!("{PROTOCOL} here {}\n", record.id).as_bytes()
            });
            // A machine answers from the port that it was asked on. So nobody
            // can fill the list from many ports of one computer.
            if let Some(which) = which.filter(|_| from.port() == port) {
                if !found.contains(&(which, from)) && found.len() < MOST_ANSWERS {
                    found.push((which, from));
                }
            }
        }
    }
    Ok(found)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::cli::os::hex;
    use ed25519_dalek::SigningKey;
    use rustls::{
        DistinguishedName, ServerConfig, ServerConnection,
        server::{
            AlwaysResolvesServerRawPublicKeys,
            danger::{ClientCertVerified, ClientCertVerifier},
        },
    };
    use serde_json::Value;
    use std::{net::TcpListener, thread::JoinHandle};

    impl ClientCertVerifier for OnlyKey {
        fn root_hint_subjects(&self) -> &[DistinguishedName] {
            &[]
        }

        fn verify_client_cert(
            &self,
            shown: &CertificateDer<'_>,
            _: &[CertificateDer<'_>],
            _: UnixTime,
        ) -> Result<ClientCertVerified, Error> {
            if shown.as_ref() == self.key {
                Ok(ClientCertVerified::assertion())
            } else {
                Err(Error::General("this is not the expected key".into()))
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
            ServerCertVerifier::verify_tls13_signature(self, message, shown, signature)
        }

        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            vec![SignatureScheme::ED25519]
        }

        fn requires_raw_public_keys(&self) -> bool {
            true
        }
    }

    fn key() -> SigningKey {
        let mut seed = [0; 32];
        getrandom::fill(&mut seed).unwrap();
        SigningKey::from_bytes(&seed)
    }

    /// A medium with this id, and its private key.
    pub(crate) fn record(id: &str) -> (Record, String) {
        let (operator, medium) = (key(), key());
        let record = Record {
            version: 1,
            id: id.to_owned(),
            release: "7".to_owned(),
            medium: hex(medium.verifying_key().as_bytes()),
            operator: hex(operator.as_bytes()),
        };
        (record, hex(medium.as_bytes()))
    }

    /// A machine that gives one answer per request, and the later ones without
    /// being asked. Returns what it was asked.
    pub(crate) fn answer(
        listener: TcpListener,
        record: &Record,
        medium: &str,
        answers: Vec<Value>,
    ) -> JoinHandle<Vec<Value>> {
        #[allow(
            deprecated,
            reason = "a join code expires long before a recording could be read"
        )]
        let provider = Arc::new(provider::default_provider());
        let own = [&PRIVATE[..], &from_hex(medium).unwrap()].concat();
        let own = provider::sign::any_eddsa_type(&PrivatePkcs8KeyDer::from(own)).unwrap();
        let shown = own.public_key().unwrap().to_vec();
        let own = Arc::new(CertifiedKey::new(vec![CertificateDer::from(shown)], own));
        let operator = SigningKey::from_bytes(&from_hex(&record.operator).unwrap());
        let other = Arc::new(OnlyKey {
            key: [&PUBLIC[..], operator.verifying_key().as_bytes()].concat(),
            provider: provider.clone(),
        });
        let mut config = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_client_cert_verifier(other)
            .with_cert_resolver(Arc::new(AlwaysResolvesServerRawPublicKeys::new(own)));
        config.alpn_protocols = vec![PROTOCOL.as_bytes().to_vec()];
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let connection = ServerConnection::new(Arc::new(config)).unwrap();
            let mut link = BufReader::new(StreamOwned::new(connection, stream));
            let mut asked = Vec::new();
            let mut answers = answers.into_iter();
            let mut line = String::new();
            while link.read_line(&mut line).is_ok_and(|length| length > 0) {
                asked.push(serde_json::from_str(&line).unwrap());
                line.clear();
                let many = if asked.len() == 1 { 1 } else { usize::MAX };
                for answer in answers.by_ref().take(many) {
                    if writeln!(link.get_mut(), "{answer}").is_err() {
                        break;
                    }
                }
                // Like a machine that goes away, so that nobody waits for more.
                if many > 1 {
                    break;
                }
            }
            asked
        })
    }

    /// Somebody without the key, who sends the start of an answer and then one
    /// byte at a time, to keep the other side waiting.
    pub(crate) fn dawdler() -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                std::thread::spawn(move || {
                    let mut next: &[u8] = &[22, 3, 3, 0x40, 0, 2, 0, 0x3f, 0xfc];
                    while stream.write_all(next).is_ok() {
                        next = &[0];
                        std::thread::sleep(Duration::from_millis(100));
                    }
                });
            }
        });
        address
    }

    #[test]
    fn everybody_on_a_network_has_one_address() {
        let of = |address: [u8; 4], netmask: [u8; 4]| everybody(address.into(), netmask.into());
        assert_eq!(
            of([192, 0, 2, 1], [255, 255, 255, 0]),
            Ipv4Addr::new(192, 0, 2, 255)
        );
        assert_eq!(
            of([198, 51, 100, 70], [255, 255, 255, 192]),
            Ipv4Addr::new(198, 51, 100, 127)
        );
    }

    #[test]
    fn a_machine_is_found_by_the_medium_that_it_started_from() {
        let machine = UdpSocket::bind("127.0.0.1:0").unwrap();
        let address = machine.local_addr().unwrap();
        let stranger = UdpSocket::bind("127.0.0.1:0").unwrap();
        std::thread::spawn(move || {
            let mut said = [0; 128];
            while let Ok((length, from)) = machine.recv_from(&mut said) {
                let question = std::str::from_utf8(&said[..length]).unwrap();
                // It started from bb, and somebody else answers nonsense.
                machine
                    .send_to(b"canaveral-setup/1 here cc\n", from)
                    .unwrap();
                stranger
                    .send_to(b"canaveral-setup/1 here bb\n", from)
                    .unwrap();
                if question == "canaveral-setup/1 find bb\n" {
                    machine
                        .send_to(b"canaveral-setup/1 here bb\n", from)
                        .unwrap();
                }
            }
        });
        let records = [record("aa").0, record("bb").0];
        let found = find(&records, &[Ipv4Addr::LOCALHOST], address.port()).unwrap();
        assert_eq!(found, [(1, address)]);
    }
}
