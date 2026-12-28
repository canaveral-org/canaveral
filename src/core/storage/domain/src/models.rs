use crate::Version;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Together these keep the largest declaration inside one API request.
pub const MAX_MODEL_FILES: usize = 32;
pub const MAX_MODEL_NODES: usize = 64;
const MAX_FILE_BYTES: u64 = (1 << 53) - 1;

/// One file of a model, named by its content. Two models that list the same
/// checksum share one stored file on a node.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelFile {
    pub path: String,
    pub size_bytes: u64,
    pub sha256: String,
}

/// What an operator saw and accepted before anything is downloaded.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelSpec {
    pub repository: String,
    /// A full commit, so the declaration can never mean other files later.
    pub revision: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub license: Option<String>,
    pub files: Vec<ModelFile>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelRefusal {
    NotEnoughSpace,
    ChecksumMismatch,
    NeedsAccount,
    NotFound,
    HostNotAllowed,
    PublisherUnavailable,
    StorageFailed,
}

/// What a node last reported about its copy. The node alone reports it.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "status",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ModelProgress {
    Waiting,
    Downloading { received_bytes: u64 },
    Ready,
    Refused { reason: ModelRefusal },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelCopy {
    pub node_id: Uuid,
    pub progress: ModelProgress,
    /// Something on the node holds the files open.
    pub in_use: bool,
    /// The node must delete it. Only the node's report that it is gone ends
    /// this.
    pub removing: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ModelReport {
    Held {
        progress: ModelProgress,
        in_use: bool,
    },
    /// The node holds no file for this model.
    Gone,
}

/// A model belongs to the installation. Projects do not own model files.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Model {
    pub id: Uuid,
    pub version: Version,
    pub spec: ModelSpec,
    /// The whole model goes once every node has deleted its copy.
    pub removing: bool,
    /// One per node, in node order.
    pub copies: Vec<ModelCopy>,
}

impl ModelSpec {
    pub fn valid(&self) -> bool {
        self.repository
            .split_once('/')
            .is_some_and(|(owner, name)| name_part(owner) && name_part(name))
            && lower_hex(&self.revision, 40)
            && self.license.as_deref().is_none_or(|license| {
                (1..=256).contains(&license.len()) && license.bytes().all(|byte| (b' '..=b'~').contains(&byte))
            })
            && (1..=MAX_MODEL_FILES).contains(&self.files.len())
            && self.files.iter().all(ModelFile::valid)
            // Strict path order also rules out a repeated path.
            && self.files.windows(2).all(|pair| pair[0].path < pair[1].path)
            && self.total_bytes().is_some()
    }

    /// The bytes one node stores, counting a repeated content once.
    pub fn total_bytes(&self) -> Option<u64> {
        let mut seen = std::collections::BTreeMap::new();
        for file in &self.files {
            // One checksum names one content, so it has one size.
            if *seen.entry(&file.sha256).or_insert(file.size_bytes) != file.size_bytes {
                return None;
            }
        }
        seen.values()
            .try_fold(0_u64, |total, size| total.checked_add(*size))
            .filter(|total| *total <= MAX_FILE_BYTES)
    }
}

impl ModelFile {
    fn valid(&self) -> bool {
        self.path.len() <= 256
            && self.path.split('/').all(|part| {
                !part.is_empty()
                    && !part.starts_with('.')
                    && part
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"._-+".contains(&byte))
            })
            && (1..=MAX_FILE_BYTES).contains(&self.size_bytes)
            && lower_hex(&self.sha256, 64)
    }
}

impl Model {
    pub fn valid(&self) -> bool {
        !self.id.is_nil()
            && self.version > 0
            && self.spec.valid()
            && self.copies.iter().all(|copy| {
                !copy.node_id.is_nil()
                    && self.accepts(copy.progress)
                    && (!self.removing || copy.removing)
            })
            && self
                .copies
                .windows(2)
                .all(|pair| pair[0].node_id < pair[1].node_id)
            && !(self.removing && self.copies.is_empty())
    }

    /// Whether a node can truthfully report this about the model.
    pub fn accepts(&self, progress: ModelProgress) -> bool {
        match progress {
            ModelProgress::Downloading { received_bytes } => self
                .spec
                .total_bytes()
                .is_some_and(|total| received_bytes <= total),
            _ => true,
        }
    }
}

impl ModelCopy {
    pub fn waiting(node_id: Uuid) -> Self {
        Self {
            node_id,
            progress: ModelProgress::Waiting,
            in_use: false,
            removing: false,
        }
    }
}

fn name_part(part: &str) -> bool {
    (1..=96).contains(&part.len())
        && part.starts_with(|first: char| first.is_ascii_alphanumeric())
        && !part.contains("..")
        && part
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

fn lower_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, sha: char, size_bytes: u64) -> ModelFile {
        ModelFile {
            path: path.into(),
            size_bytes,
            sha256: sha.to_string().repeat(64),
        }
    }

    fn spec() -> ModelSpec {
        ModelSpec {
            repository: "example/tiny-GGUF".into(),
            revision: "0123456789abcdef0123456789abcdef01234567".into(),
            license: Some("apache-2.0".into()),
            files: vec![file("a.gguf", 'a', 10), file("parts/b.gguf", 'b', 20)],
        }
    }

    #[test]
    fn a_model_spec_names_exact_files_once() {
        assert!(spec().valid());
        let refused: [fn(&mut ModelSpec); 12] = [
            |spec| spec.repository = "tiny".into(),
            |spec| spec.repository = "example/../tiny".into(),
            |spec| spec.revision = "main".into(),
            |spec| spec.license = Some(String::new()),
            |spec| spec.license = Some("bad\u{1b}[2J".into()),
            |spec| spec.license = Some("\u{202e}tim".into()),
            |spec| spec.files.clear(),
            |spec| spec.files.reverse(),
            |spec| spec.files[1].path = "a.gguf".into(),
            |spec| spec.files[0].path = "../a.gguf".into(),
            |spec| spec.files[0].size_bytes = 0,
            |spec| spec.files[0].sha256 = "A".repeat(64),
        ];
        for (index, change) in refused.into_iter().enumerate() {
            let mut spec = spec();
            change(&mut spec);
            assert!(!spec.valid(), "case {index}");
        }
    }

    #[test]
    fn a_repeated_content_is_counted_once_and_has_one_size() {
        let mut spec = spec();
        assert_eq!(spec.total_bytes(), Some(30));
        spec.files[1] = file("parts/b.gguf", 'a', 10);
        assert_eq!(spec.total_bytes(), Some(10));
        spec.files[1].size_bytes = 11;
        assert_eq!(spec.total_bytes(), None);
        assert!(!spec.valid());
    }
}
