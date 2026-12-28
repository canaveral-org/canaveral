//! Connection links: what a person pastes to reach a cluster for the first
//! time, or again after it moved.
//!
//! ```text
//! canaveral://connect?v=1&id=<uuid>&name=<text>&at=<origin>&ca=<DER>&until=<seconds>
//! ```
//!
//! `at` repeats for more addresses and `ca` for more authorities. Without a
//! `ca` the cluster has a certificate of a public authority. Nothing in a link
//! is a secret, and it grants nothing: the person still signs in. Its end is
//! checked where it is opened. Someone who can change the end can write a
//! whole link, so a signature would add nothing; the end keeps an old link
//! from vouching for a certificate that the cluster has replaced.

use crate::{
    ApiOrigin, CanaveralClient, CertificateProblem, ClientOptions, ConfigError, Credentials, Error,
};
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine,
};
use futures_util::{stream::FuturesOrdered, StreamExt};
use std::{
    fmt,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use url::{form_urlencoded, Url};
use uuid::Uuid;

const PREFIX: &str = "canaveral://connect";
const VERSION: &str = "1";
const MAX_LINK_BYTES: usize = 32 * 1024;
const MAX_ADDRESSES: usize = 8;
const MAX_AUTHORITIES: usize = 4;
const MAX_NAME_CHARS: usize = 128;
/// The clocks of two computers may differ by this much.
const CLOCK_SKEW: Duration = Duration::from_secs(24 * 60 * 60);
/// How long one address may take to answer.
const PROBE: Duration = Duration::from_secs(10);

/// Where a cluster is and how to recognise it, without any access to it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConnectionLink {
    installation: Uuid,
    name: String,
    addresses: Vec<ApiOrigin>,
    /// The certificates to trust, in DER. None means the public authorities.
    authorities: Vec<Vec<u8>>,
    /// Seconds since 1970.
    until: u64,
}

/// Why a link cannot be made or used.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LinkError {
    /// The text is not a connection link.
    NotALink,
    /// A newer program made the link.
    NewerVersion,
    /// A part of the link is missing or invalid.
    Damaged,
    Expired,
    /// An address is not HTTPS, or reaches only the computer itself.
    UnusableAddress,
    /// The validity is zero or longer than [`ConnectionLink::MAX_VALIDITY`].
    InvalidValidity,
    /// An address answered with a certificate that the link does not vouch
    /// for.
    Certificate(CertificateProblem),
    /// Something else than a Canaveral API answered.
    NotCanaveral,
    /// No address answered.
    Unreachable,
}

impl fmt::Display for LinkError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "connection link: {self:?}")
    }
}

impl std::error::Error for LinkError {}

impl ConnectionLink {
    pub const DEFAULT_VALIDITY: Duration = Duration::from_secs(7 * 24 * 60 * 60);
    pub const MAX_VALIDITY: Duration = Duration::from_secs(30 * 24 * 60 * 60);

    /// A link to the cluster at `addresses`, best address first.
    /// `ca_certificate` is what [`ClientOptions::ca_certificate`] takes; only
    /// its certificates enter the link, whatever else the file holds.
    pub fn new(
        installation: Uuid,
        name: &str,
        addresses: Vec<ApiOrigin>,
        ca_certificate: Option<&[u8]>,
        validity: Duration,
        now: SystemTime,
    ) -> Result<Self, LinkError> {
        if validity.is_zero() || validity > Self::MAX_VALIDITY {
            return Err(LinkError::InvalidValidity);
        }
        let authorities = match ca_certificate {
            Some(pem) => certificates(pem).ok_or(LinkError::Damaged)?,
            None => Vec::new(),
        };
        let name: String = name.chars().filter(|c| is_visible(*c)).collect();
        Self {
            installation,
            name: name.trim().chars().take(MAX_NAME_CHARS).collect(),
            addresses,
            authorities,
            until: seconds(now + validity),
        }
        .checked()
    }

    /// Reads a pasted link. Spaces and line breaks that a mail program added
    /// do not matter.
    pub fn parse(text: &str, now: SystemTime) -> Result<Self, LinkError> {
        if text.len() > MAX_LINK_BYTES {
            return Err(LinkError::NotALink);
        }
        let text: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        let text = text.trim_matches(['<', '>', '"', '\'', '`']);
        let query = text
            .strip_prefix(PREFIX)
            .and_then(|rest| rest.trim_start_matches('/').strip_prefix('?'))
            .ok_or(LinkError::NotALink)?;
        let fields: Vec<_> = form_urlencoded::parse(query.as_bytes()).collect();
        let all = |wanted: &'static str| {
            fields
                .iter()
                .filter(move |(key, _)| key == wanted)
                .map(|(_, value)| value.as_ref())
        };
        let one = |wanted| {
            let mut values = all(wanted);
            match (values.next(), values.next()) {
                (Some(value), None) => Ok(value),
                _ => Err(LinkError::Damaged),
            }
        };
        if one("v")? != VERSION {
            return Err(LinkError::NewerVersion);
        }
        let damaged = |_| LinkError::Damaged;
        let link = Self {
            installation: Uuid::parse_str(one("id")?).map_err(|_| LinkError::Damaged)?,
            name: one("name")?.to_owned(),
            addresses: all("at")
                .map(|address| {
                    let url = Url::parse(address).map_err(|_| LinkError::Damaged)?;
                    ApiOrigin::new(url).map_err(|_| LinkError::UnusableAddress)
                })
                .collect::<Result<_, _>>()?,
            authorities: all("ca")
                .map(|der| URL_SAFE_NO_PAD.decode(der).map_err(|_| LinkError::Damaged))
                .collect::<Result<_, _>>()?,
            until: one("until")?.parse().map_err(damaged)?,
        }
        .checked()?;
        let now = seconds(now);
        if link.until <= now {
            return Err(LinkError::Expired);
        }
        // No program makes a link that lasts longer.
        if link.until > now + (Self::MAX_VALIDITY + CLOCK_SKEW).as_secs() {
            return Err(LinkError::Damaged);
        }
        Ok(link)
    }

    fn checked(self) -> Result<Self, LinkError> {
        if self
            .addresses
            .iter()
            .any(|address| !address.is_https() || address.is_this_computer())
        {
            return Err(LinkError::UnusableAddress);
        }
        let valid = (1..=MAX_ADDRESSES).contains(&self.addresses.len())
            && self.authorities.len() <= MAX_AUTHORITIES
            && self.authorities.iter().all(|der| !der.is_empty())
            && (1..=MAX_NAME_CHARS).contains(&self.name.chars().count())
            && self.name.trim() == self.name
            && self.name.chars().all(is_visible)
            && self.to_string().len() <= MAX_LINK_BYTES;
        valid.then_some(self).ok_or(LinkError::Damaged)
    }

    /// The cluster's ID. It tells a known cluster from a new one; it proves
    /// nothing.
    pub fn installation(&self) -> Uuid {
        self.installation
    }

    /// The name that the cluster had when the link was made.
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn addresses(&self) -> &[ApiOrigin] {
        &self.addresses
    }

    /// The certificates to trust as [`ClientOptions::ca_certificate`] takes
    /// them, or `None` for a cluster with a public certificate.
    pub fn ca_certificate(&self) -> Option<Vec<u8>> {
        (!self.authorities.is_empty())
            .then(|| self.authorities.iter().flat_map(|der| pem(der)).collect())
    }

    pub fn until(&self) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(self.until)
    }

    /// Whether `ca_certificate` trusts exactly what this link trusts.
    pub fn trusts_the_same(&self, ca_certificate: Option<&[u8]>) -> bool {
        let sorted = |mut list: Vec<Vec<u8>>| {
            list.sort();
            list
        };
        match ca_certificate {
            None => self.authorities.is_empty(),
            Some(pem) => certificates(pem)
                .is_some_and(|saved| sorted(saved) == sorted(self.authorities.clone())),
        }
    }

    /// Asks every address, without credentials, whether a Canaveral API with
    /// the right certificate is there. `clients` makes the clients; pass
    /// [`CanaveralClient::new`]. The answers keep the order of the addresses.
    pub fn check<'a>(
        &'a self,
        clients: impl Fn(ClientOptions) -> Result<CanaveralClient, ConfigError> + 'a,
    ) -> impl futures_util::Stream<Item = (ApiOrigin, Result<(), LinkError>)> + 'a {
        self.addresses
            .iter()
            .map(|address| {
                let mut options = ClientOptions::new(address.clone(), Credentials::anonymous());
                options.ca_certificate = self.ca_certificate();
                options.timeout = PROBE;
                options.read_retries = 0;
                let client = clients(options);
                async move { (address.clone(), probe(client).await) }
            })
            .collect::<FuturesOrdered<_>>()
    }

    /// The first address in the link's order that works, or the most telling
    /// failure. `known` is asked first: an address that is saved already and
    /// still works need not change.
    pub async fn reach(
        &self,
        known: Option<&ApiOrigin>,
        clients: impl Fn(ClientOptions) -> Result<CanaveralClient, ConfigError>,
    ) -> Result<ApiOrigin, LinkError> {
        let mut link = self.clone();
        // A stable sort: `false` comes first.
        link.addresses.sort_by_key(|address| Some(address) != known);
        let mut worst = LinkError::Unreachable;
        let mut answers = std::pin::pin!(link.check(clients));
        while let Some((address, answer)) = answers.next().await {
            match answer {
                Ok(()) => return Ok(address),
                Err(error @ (LinkError::Certificate(_) | LinkError::Damaged)) => worst = error,
                Err(error) if worst == LinkError::Unreachable => worst = error,
                Err(_) => {}
            }
        }
        Err(worst)
    }
}

impl fmt::Display for ConnectionLink {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut query = form_urlencoded::Serializer::new(String::new());
        query
            .append_pair("v", VERSION)
            .append_pair("id", &self.installation.to_string())
            .append_pair("name", &self.name);
        for address in &self.addresses {
            query.append_pair("at", &address.to_string());
        }
        for der in &self.authorities {
            query.append_pair("ca", &URL_SAFE_NO_PAD.encode(der));
        }
        query.append_pair("until", &self.until.to_string());
        write!(out, "{PREFIX}?{}", query.finish())
    }
}

async fn probe(client: Result<CanaveralClient, ConfigError>) -> Result<(), LinkError> {
    // The addresses are checked, so only the certificates can be refused.
    let client = client.map_err(|_| LinkError::Damaged)?;
    match client.get_me().await {
        Ok(_) => Ok(()),
        // The API's own refusal: nobody is signed in.
        Err(error) if error.api_error().is_some() => Ok(()),
        Err(error @ Error::Transport(_)) => Err(error
            .certificate_problem()
            .map_or(LinkError::Unreachable, LinkError::Certificate)),
        Err(_) => Err(LinkError::NotCanaveral),
    }
}

/// Whether a name may hold the character: nothing that moves a terminal's
/// cursor, reverses text or cannot be seen.
pub(crate) fn is_visible(c: char) -> bool {
    !c.is_control()
        && !matches!(c, '\u{ad}' | '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{feff}')
}

fn seconds(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// The certificates in a PEM file, in DER. `None` when there is none or one is
/// broken. Other blocks, such as a private key, are left out.
fn certificates(pem: &[u8]) -> Option<Vec<Vec<u8>>> {
    const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
    const END: &str = "-----END CERTIFICATE-----";
    let text = std::str::from_utf8(pem).ok()?;
    let found: Option<Vec<_>> = text
        .split(BEGIN)
        .skip(1)
        .map(|block| {
            let body: String = block
                .split_once(END)?
                .0
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect();
            STANDARD.decode(body).ok()
        })
        .collect();
    found.filter(|found| !found.is_empty())
}

fn pem(der: &[u8]) -> Vec<u8> {
    let body = STANDARD.encode(der);
    let mut pem = String::from("-----BEGIN CERTIFICATE-----\n");
    for line in body.as_bytes().chunks(64) {
        pem.push_str(std::str::from_utf8(line).expect("base64"));
        pem.push('\n');
    }
    pem.push_str("-----END CERTIFICATE-----\n");
    pem.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origin(text: &str) -> ApiOrigin {
        ApiOrigin::new(text.parse().unwrap()).unwrap()
    }

    fn now() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_800_000_000)
    }

    fn link(ca_certificate: Option<&[u8]>) -> ConnectionLink {
        ConnectionLink::new(
            Uuid::from_u128(7),
            "Home & lab",
            vec![
                origin("https://192.0.2.1:8443"),
                origin("https://home.example"),
            ],
            ca_certificate,
            ConnectionLink::DEFAULT_VALIDITY,
            now(),
        )
        .unwrap()
    }

    #[test]
    fn a_link_survives_a_mail_program_and_keeps_every_part() {
        let trusted = [pem(&[1; 70]), pem(&[2; 3])].concat();
        for made in [link(Some(&trusted)), link(None)] {
            let text = made.to_string();
            let folded = format!(" <{}\r\n  {}>\n", &text[..60], &text[60..]);
            assert_eq!(ConnectionLink::parse(&folded, now()), Ok(made));
        }
        let made = link(Some(&trusted));
        assert_eq!(made.ca_certificate(), Some(trusted.clone()));
        assert!(made.trusts_the_same(Some(&[pem(&[2; 3]), pem(&[1; 70])].concat())));
        assert!(!made.trusts_the_same(Some(&pem(&[1; 70]))));
        assert!(!made.trusts_the_same(None));
        assert!(link(None).trusts_the_same(None));
    }

    #[test]
    fn a_link_never_holds_the_private_key_beside_the_certificate() {
        let key = "-----BEGIN PRIVATE KEY-----\nc2VjcmV0\n-----END PRIVATE KEY-----\n";
        let file = [key.as_bytes(), &pem(&[1; 70]), key.as_bytes()].concat();
        let made = link(Some(&file));
        assert_eq!(made.ca_certificate(), Some(pem(&[1; 70])));
        let nothing = ConnectionLink::new(
            Uuid::nil(),
            "Home",
            vec![origin("https://home.example")],
            Some(key.as_bytes()),
            ConnectionLink::DEFAULT_VALIDITY,
            now(),
        );
        assert_eq!(nothing, Err(LinkError::Damaged));
    }

    #[test]
    fn a_link_ends_and_cannot_be_made_to_last() {
        let text = link(None).to_string();
        let parse = |text: &str, later: Duration| ConnectionLink::parse(text, now() + later);
        let week = ConnectionLink::DEFAULT_VALIDITY;
        assert!(parse(&text, week - Duration::from_secs(1)).is_ok());
        assert_eq!(parse(&text, week), Err(LinkError::Expired));
        let (start, _) = text.split_once("until=").unwrap();
        assert_eq!(
            parse(&format!("{start}until=9999999999"), Duration::ZERO),
            Err(LinkError::Damaged)
        );
        for validity in [Duration::ZERO, ConnectionLink::MAX_VALIDITY * 2] {
            let address = vec![origin("https://home.example")];
            assert_eq!(
                ConnectionLink::new(Uuid::nil(), "Home", address, None, validity, now()),
                Err(LinkError::InvalidValidity)
            );
        }
    }

    #[cfg(feature = "testing")]
    #[tokio::test]
    async fn the_first_address_that_works_is_used() {
        use crate::testing::{FakeApi, FakeResponse};

        type Answer = fn(&FakeApi);
        let works: Answer = |api| api.reply("getMe", FakeResponse::problem(401, "unauthenticated"));
        let silent: Answer = |api| api.disconnect("getMe");
        let other: Answer = |api| api.reply("getMe", FakeResponse::new(404, "nginx".into()));
        let false_one: Answer =
            |api| api.refuse_certificate("getMe", CertificateProblem::Untrusted);
        let made = link(None);
        let [first, second] = [0, 1].map(|index| made.addresses()[index].clone());
        let refused = LinkError::Certificate(CertificateProblem::Untrusted);
        for (answers, known, expected) in [
            ([works, works], None, Ok(&first)),
            ([works, works], Some(&second), Ok(&second)),
            ([silent, works], None, Ok(&second)),
            ([silent, silent], None, Err(LinkError::Unreachable)),
            ([other, silent], None, Err(LinkError::NotCanaveral)),
            ([false_one, other], None, Err(refused)),
            ([other, false_one], None, Err(refused)),
        ] {
            let clients = |options: ClientOptions| {
                let api = FakeApi::new();
                answers[usize::from(options.origin == second)](&api);
                Ok(api.client_with(options))
            };
            assert_eq!(
                made.reach(known, clients).await.as_ref(),
                expected.as_ref().copied()
            );
        }
    }

    #[test]
    fn a_text_that_is_no_usable_link_says_why() {
        let good = link(None).to_string();
        let parse = |text: &str| ConnectionLink::parse(text, now()).unwrap_err();
        assert_eq!(parse("https://home.example"), LinkError::NotALink);
        assert_eq!(parse(""), LinkError::NotALink);
        assert_eq!(parse(&good.replace("v=1", "v=2")), LinkError::NewerVersion);
        for damaged in [
            &good[..good.len() - 20],
            &good.replace("id=", "di="),
            &format!("{good}&name=Other"),
            &format!("{good}&ca=*"),
            &good.replace("Home", "%1B%5B2J"),
            &good.replace("Home", "%E2%80%AE"),
        ] {
            assert_eq!(parse(damaged), LinkError::Damaged, "{damaged}");
        }
        // A sign-in must never go to a program on the person's own computer.
        for local in [
            "http://127.0.0.1:1",
            "https://localhost",
            "https://0.0.0.0",
            "https://[::1]",
        ] {
            let text = format!("{good}&at={local}");
            assert_eq!(parse(&text), LinkError::UnusableAddress, "{local}");
        }
    }
}
