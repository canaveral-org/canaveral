//! The signed description of a build, `update.json`. The Console believes
//! nothing about an update that this module has not checked.
//!
//! `tools/release/console-update.mjs` writes it, and
//! `tools/release/fixtures/console-update.json` holds one for both.

use std::fmt::Write as _;

use ring::{
    digest,
    signature::{UnparsedPublicKey, ED25519},
};
use serde_json::Value;

use super::{Build, Refusal, Track};

/// Signed before the manifest's bytes, so the signature means nothing elsewhere.
const CONTEXT: &[u8] = b"canaveral-console-update-v1\n";
const PRODUCT: &str = "canaveral-console";
const TARGET: &str = "macos-arm64";
/// Far more than an app, and little enough to download by mistake.
const LARGEST_ARCHIVE: u64 = 1 << 30;

/// The public keys that updates are signed with. They are not Apple's. Dev and
/// nightly share a key; stable has one that signs nothing else. More than one
/// of a kind lets builds move to a new key.
#[derive(Clone, Debug, Default)]
pub struct Keys {
    pub preview: Vec<Vec<u8>>,
    pub stable: Vec<Vec<u8>>,
}

impl Keys {
    /// The keys this build was made with, or `None` in a build without them,
    /// which never updates itself.
    pub fn built_in() -> Option<Self> {
        let keys = Self {
            preview: parse(option_env!("CONSOLE_PREVIEW_UPDATE_PUBLIC_KEY")?)?,
            stable: parse(option_env!("CONSOLE_STABLE_UPDATE_PUBLIC_KEY")?)?,
        };
        Some(keys)
    }

    fn of(&self, track: Track) -> &[Vec<u8>] {
        match track {
            Track::Dev | Track::Nightly => &self.preview,
            Track::Stable => &self.stable,
        }
    }
}

/// Public keys of 32 bytes in base64, separated by commas.
pub(super) fn parse(text: &str) -> Option<Vec<Vec<u8>>> {
    text.split(',')
        .map(|key| base64(key).filter(|key| key.len() == 32))
        .collect()
}

/// Standard base64 with its padding.
fn base64(text: &str) -> Option<Vec<u8>> {
    const DIGITS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let digits = text.trim_end_matches('=');
    if text.is_empty() || !text.len().is_multiple_of(4) || text.len() - digits.len() > 2 {
        return None;
    }
    let (mut bits, mut held, mut bytes) = (0_u32, 0, Vec::new());
    for digit in digits.bytes() {
        let value = DIGITS.iter().position(|&known| known == digit)?;
        bits = bits << 6 | u32::try_from(value).ok()?;
        held += 6;
        if held >= 8 {
            held -= 8;
            bytes.push((bits >> held) as u8);
            bits &= (1 << held) - 1;
        }
    }
    Some(bytes)
}

/// A build that may replace this one: signed for the person's track and newer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    pub track: Track,
    pub version: String,
    pub number: u64,
    pub commit: String,
    pub minimum_system: String,
    pub archive: String,
    pub sha256: String,
    pub size: u64,
}

impl Offer {
    /// Checks a manifest and its signature. `current` is the running build.
    pub fn verify(
        manifest: &[u8],
        signature: &[u8],
        keys: &Keys,
        track: Track,
        current: u64,
    ) -> Result<Self, Refusal> {
        let signature = std::str::from_utf8(signature)
            .ok()
            .and_then(|text| base64(text.trim()))
            .ok_or(Refusal::NotSigned)?;
        let signed = [CONTEXT, manifest].concat();
        let trusted = |key: &Vec<u8>| {
            UnparsedPublicKey::new(&ED25519, key)
                .verify(&signed, &signature)
                .is_ok()
        };
        if !keys.of(track).iter().any(trusted) {
            return Err(Refusal::NotSigned);
        }
        let offer = Self::read(manifest, track).ok_or(Refusal::NotForThisApp)?;
        if offer.number <= current {
            return Err(Refusal::NotNewer);
        }
        Ok(offer)
    }

    fn read(manifest: &[u8], track: Track) -> Option<Self> {
        let value: Value = serde_json::from_slice(manifest).ok()?;
        let text = |value: &Value| value.as_str().map(str::to_owned);
        let archive = &value["archive"];
        let known = value["format"] == 1
            && value["product"] == PRODUCT
            && value["target"] == TARGET
            && value["track"] == track.name();
        let offer = Self {
            track,
            version: text(&value["version"])?,
            number: value["build"].as_u64()?,
            commit: text(&value["commit"])?,
            minimum_system: text(&value["minimum_system"])?,
            archive: text(&archive["name"])?,
            sha256: text(&archive["sha256"])?,
            size: archive["size"].as_u64()?,
        };
        // The name becomes a part of an address and of a path.
        let expected = format!("{PRODUCT}-{}-{}-{TARGET}.zip", offer.version, offer.number);
        let plain = |text: &str| {
            text.bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b".-".contains(&byte))
        };
        (known
            && plain(&offer.version)
            && offer.archive == expected
            && (1..=LARGEST_ARCHIVE).contains(&offer.size))
        .then_some(offer)
    }

    /// Whether these are the bytes that the manifest describes.
    pub fn matches(&self, archive: &[u8]) -> bool {
        let mut sha256 = String::new();
        for byte in digest::digest(&digest::SHA256, archive).as_ref() {
            let _ = write!(sha256, "{byte:02x}");
        }
        archive.len() as u64 == self.size && sha256 == self.sha256
    }

    /// Whether a Mac with this version of macOS can run the build.
    pub fn runs_on(&self, system: &str) -> bool {
        let parts = |version: &str| -> Vec<u32> {
            let mut parts: Vec<_> = version.split('.').map_while(|p| p.parse().ok()).collect();
            parts.resize(3, 0);
            parts
        };
        parts(system) >= parts(&self.minimum_system)
    }

    pub fn build(&self) -> Build<'_> {
        Build {
            version: &self.version,
            number: Some(self.number),
            commit: Some(&self.commit),
        }
    }
}
