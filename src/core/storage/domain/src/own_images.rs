//! System images a project adds itself, next to the ones Canaveral lists.

use crate::{Object, ProjectScope, Version};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const MAX_OWN_IMAGES: u64 = 64;
const MAX_IMAGE_BYTES: u64 = (1 << 53) - 1;

/// How the file at the address holds the disk.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnImageFormat {
    Raw,
    Qcow2,
}

/// One exact file. There is no edit: another address or checksum is another
/// image, and machines keep the one they started from.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OwnImageSpec {
    pub name: String,
    pub architecture: String,
    pub source: String,
    /// `sha256:` or `sha512:` and lowercase hex.
    pub checksum: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_bytes: Option<u64>,
    pub format: OwnImageFormat,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OwnImage {
    pub id: Uuid,
    pub project: ProjectScope,
    pub version: Version,
    pub spec: OwnImageSpec,
}

pub fn own_image_object(project: ProjectScope, id: Uuid) -> Object {
    Object {
        collection: crate::Collection::OwnImages { project },
        id,
    }
}

impl OwnImageSpec {
    pub fn valid(&self) -> bool {
        (1..=128).contains(&self.name.len())
            && self.name.trim() == self.name
            && self.name.bytes().all(|byte| (b' '..=b'~').contains(&byte))
            && matches!(self.architecture.as_str(), "aarch64" | "x86_64")
            && address(&self.source)
            && checksum(&self.checksum)
            && self
                .download_bytes
                .is_none_or(|size| (1..=MAX_IMAGE_BYTES).contains(&size))
    }
}

/// An `https` address without a user name or password: whoever can
/// list the project's VMs can read it. Whether a node may connect to it is the node's rule.
fn address(value: &str) -> bool {
    let Some(rest) = value.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split(['/', '?']).next().unwrap_or_default();
    value.len() <= 2048
        && !host.is_empty()
        && !host.contains(['@', '\\'])
        && !value.contains(['#', '\\'])
        && value.bytes().all(|byte| byte.is_ascii_graphic())
}

fn checksum(value: &str) -> bool {
    let (digits, length) = if let Some(digits) = value.strip_prefix("sha256:") {
        (digits, 64)
    } else if let Some(digits) = value.strip_prefix("sha512:") {
        (digits, 128)
    } else {
        return false;
    };
    digits.len() == length
        && digits
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> OwnImageSpec {
        OwnImageSpec {
            name: "Our base 1".into(),
            architecture: "aarch64".into(),
            source: "https://images.example.com/base.qcow2?build=1".into(),
            checksum: format!("sha256:{}", "ab".repeat(32)),
            download_bytes: Some(4096),
            format: OwnImageFormat::Qcow2,
        }
    }

    #[test]
    fn an_own_image_names_one_exact_file() {
        assert!(spec().valid());
        let accepted: [fn(&mut OwnImageSpec); 3] = [
            |spec| spec.download_bytes = None,
            |spec| spec.checksum = format!("sha512:{}", "0f".repeat(64)),
            |spec| spec.source = "https://images.example.com:8443".into(),
        ];
        for (index, change) in accepted.into_iter().enumerate() {
            let mut spec = spec();
            change(&mut spec);
            assert!(spec.valid(), "case {index}");
        }
        let refused: [fn(&mut OwnImageSpec); 16] = [
            |spec| spec.name = String::new(),
            |spec| spec.name = " base".into(),
            |spec| spec.name = "bad\u{1b}[2J".into(),
            |spec| spec.name = "a".repeat(129),
            |spec| spec.architecture = "arm64".into(),
            |spec| spec.source = "http://images.example.com/base".into(),
            |spec| spec.source = "https:///base".into(),
            |spec| spec.source = "https://user:word@images.example.com/base".into(),
            |spec| spec.source = "https://images.example.com/base#part".into(),
            |spec| spec.source = "https://images.example.com/a base".into(),
            |spec| spec.source = "https://images.example.com\\@example.org/".into(),
            |spec| spec.checksum = "ab".repeat(32),
            |spec| spec.checksum = format!("sha256:{}", "AB".repeat(32)),
            |spec| spec.checksum = format!("sha512:{}", "ab".repeat(32)),
            |spec| spec.download_bytes = Some(0),
            |spec| spec.download_bytes = Some(1 << 53),
        ];
        for (index, change) in refused.into_iter().enumerate() {
            let mut spec = spec();
            change(&mut spec);
            assert!(!spec.valid(), "case {index}");
        }
    }
}
