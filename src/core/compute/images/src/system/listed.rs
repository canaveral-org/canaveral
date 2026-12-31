//! The systems that Canaveral offers. The list ships with Canaveral, so that
//! nothing a publisher changes can change an image. To renew it, run
//! `node tools/build/update-system-images.mjs`.

use super::node::{Packing, Source};
use crate::{MediaKind, download::Checksum};
use serde::{Deserialize, Deserializer};
use std::sync::LazyLock;
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Listed {
    pub id: Uuid,
    pub system: String,
    pub version: String,
    pub name: String,
    /// The publisher's own name for this build.
    pub build: String,
    pub architecture: String,
    url: String,
    #[serde(deserialize_with = "checksum")]
    checksum: Checksum,
    /// The length of the download.
    pub size: u64,
    packing: Packing,
    /// A newer build of the same system is listed. Machines that were made
    /// from this one keep it.
    pub superseded: bool,
}

fn checksum<'de, D: Deserializer<'de>>(input: D) -> Result<Checksum, D::Error> {
    String::deserialize(input)?
        .parse()
        .map_err(serde::de::Error::custom)
}

static LISTED: LazyLock<Vec<Listed>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../listed.json")).expect("the list of systems is valid")
});

/// Every listed image, the newest build of each system first.
pub fn listed() -> &'static [Listed] {
    &LISTED
}

impl Listed {
    pub fn source(&self) -> Source {
        Source {
            project: None,
            url: self.url.clone(),
            checksum: self.checksum,
            size: Some(self.size),
            packing: self.packing,
            media: MediaKind::RawDisk,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn every_listed_image_is_pinned_to_one_dated_build() {
        let mut ids = BTreeSet::new();
        let mut current = BTreeSet::new();
        for image in listed() {
            assert!(ids.insert(image.id), "{} is listed twice", image.id);
            assert!(image.url.starts_with("https://"));
            assert!(
                image.url.contains(&image.build) && !image.url.contains("latest"),
                "{} can change",
                image.url
            );
            assert!(image.size > 0);
            if !image.superseded {
                assert!(current.insert((
                    image.system.as_str(),
                    image.version.as_str(),
                    image.architecture.as_str()
                )));
            }
        }
        for system in ["ubuntu", "debian", "fedora"] {
            for architecture in ["x86_64", "aarch64"] {
                assert!(
                    current
                        .iter()
                        .any(|(name, _, arch)| *name == system && *arch == architecture)
                );
            }
        }
    }
}
