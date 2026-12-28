//! An organisation's images in containerd, for [`crate::registry::local`].
use super::{required, snapshot_key, wire as w, Shared, ROOT, SNAPSHOTTER};
use crate::registry::local::{top_layer, Layer, Registered, Store};
use crate::registry::Archive;
use crate::Error;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use uuid::Uuid;

/// The label on a layer with the digest of its files.
const FILES: &str = "canaveral.files";
/// How the engine numbers the kinds of a snapshot. A view cannot be written
/// to, the files of a container are active, and a layer is committed.
const READ_ONLY: i32 = 1;
const ACTIVE: i32 = 2;
const COMMITTED: i32 = 3;
/// Starts the name of a view that only asks where layers are.
const VIEW: &str = "canaveral-layers-";

pub(super) struct Images<'a> {
    shared: &'a Shared,
    root: Uuid,
    org: &'a str,
}

impl Shared {
    pub(super) fn images<'a>(&'a self, root: Uuid, org: &'a str) -> Images<'a> {
        let shared = self;
        Images { shared, root, org }
    }
}

/// Whether this snapshot is a view of [`Images::directories`]. It exists for
/// a moment and holds nothing that runs. The engine collects one that a crash
/// left behind.
pub(super) fn is_view(root: Uuid, snapshot: &w::Snapshot) -> bool {
    snapshot.kind == READ_ONLY
        && snapshot.name.starts_with(VIEW)
        && snapshot.labels.get(ROOT) == Some(&root.to_string())
}

impl Images<'_> {
    fn owns(&self, image: &w::Image) -> bool {
        image.labels.get(ROOT) == Some(&self.root.to_string())
    }

    fn only(path: &str) -> Option<w::FieldMask> {
        Some(w::FieldMask {
            paths: vec![format!("labels.{path}")],
        })
    }

    /// Takes the layer directories out of the mounts of a view, lowest first.
    fn layer_paths(mounts: &[w::Mount]) -> Option<Vec<PathBuf>> {
        let [mount] = mounts else {
            return None;
        };
        match mount.kind.as_str() {
            "bind" => Some(vec![mount.source.as_str().into()]),
            "overlay" => {
                let mut options = mount.options.iter();
                let lower = options.find_map(|option| option.strip_prefix("lowerdir="))?;
                Some(lower.split(':').rev().map(PathBuf::from).collect())
            }
            _ => None,
        }
    }
}

impl Store for Images<'_> {
    fn namespace(&self) -> &str {
        self.org
    }

    async fn labels(&self, image: &str) -> Result<Option<BTreeMap<String, String>>, Error> {
        let reply = self
            .shared
            .rpc::<w::ImageReply>(self.org, w::IMAGES, "Get", w::Name::from(image))
            .await?;
        let Some(reply) = reply else {
            return Ok(None);
        };
        let found = required(reply.image)?;
        let digest = image.split_once('@').map(|(_, digest)| digest);
        if found.name != image
            || !self.owns(&found)
            || Some(required(found.target)?.digest.as_str()) != digest
        {
            return Err(Error::EngineUnavailable);
        }
        Ok(Some(found.labels))
    }

    async fn images(&self) -> Result<Vec<Registered>, Error> {
        let containers = required(
            self.shared
                .rpc::<w::Containers>(self.org, w::CONTAINERS, "List", w::Empty {})
                .await?,
        )?;
        let used: BTreeSet<_> = containers
            .containers
            .into_iter()
            .map(|container| container.image)
            .collect();
        let images = required(
            self.shared
                .rpc::<w::Images>(self.org, w::IMAGES, "List", w::Empty {})
                .await?,
        )?;
        let owned = images.images.into_iter().filter(|image| self.owns(image));
        Ok(owned
            .map(|image| Registered {
                top: top_layer(&image.labels),
                used: used.contains(&image.name),
                name: image.name,
            })
            .collect())
    }

    async fn layers(&self) -> Result<BTreeMap<String, Layer>, Error> {
        let snapshots = required(
            self.shared
                .socket()?
                .invoke_stream::<w::SnapshotList>(
                    self.org,
                    w::SNAPSHOTS,
                    "List",
                    w::Name::from(SNAPSHOTTER),
                )
                .await?,
        )?;
        let snapshots = snapshots.into_iter().flat_map(|batch| batch.infos);
        let (layers, others): (Vec<_>, Vec<_>) =
            snapshots.partition(|snapshot| snapshot.kind == COMMITTED);
        let writable = others.into_iter().filter(|other| other.kind == ACTIVE);
        let used: BTreeSet<_> = writable.map(|other| other.parent).collect();
        Ok(layers
            .into_iter()
            .map(|mut snapshot| {
                let layer = Layer {
                    parent: snapshot.parent,
                    files: snapshot.labels.remove(FILES),
                    used: used.contains(&snapshot.name),
                };
                (snapshot.name, layer)
            })
            .collect())
    }

    async fn directories(&self, top: &str) -> Result<Vec<PathBuf>, Error> {
        let view = w::Prepare {
            snapshotter: SNAPSHOTTER.into(),
            key: format!("{VIEW}{}", Uuid::new_v4()),
            parent: top.into(),
            labels: BTreeMap::from([(ROOT.into(), self.root.to_string())]),
        };
        let key = snapshot_key(&view.key);
        let mounts = self
            .shared
            .rpc::<w::Mounts>(self.org, w::SNAPSHOTS, "View", view)
            .await?;
        // The directories belong to the layers and stay without the view. The
        // engine may have collected the view already.
        self.shared
            .rpc::<w::Empty>(self.org, w::SNAPSHOTS, "Remove", key)
            .await?;
        required(Self::layer_paths(&required(mounts)?.mounts))
    }

    async fn blob(&self, digest: &str) -> Result<Option<Vec<u8>>, Error> {
        let request = w::ReadContent {
            digest: digest.into(),
        };
        let parts = self
            .shared
            .socket()?
            .invoke_stream::<w::ContentPart>(self.org, w::CONTENT, "Read", request)
            .await;
        match parts {
            Ok(parts) => {
                Ok(parts.map(|parts| parts.into_iter().flat_map(|part| part.data).collect()))
            }
            // The engine is there, but the bytes are not readable.
            Err(Error::EngineRejected) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn unpack(&self, archive: &Archive) -> Result<(), Error> {
        self.shared.unpack(self.root, self.org, archive).await
    }

    async fn label_image(&self, image: &str, key: &str, value: &str) -> Result<(), Error> {
        let (_, digest) = required(image.split_once('@'))?;
        let digest = digest.into();
        let update = w::ImageUpdate {
            // The mask keeps the target, but the engine reads the field.
            image: Some(w::Image {
                name: image.into(),
                labels: BTreeMap::from([(key.into(), value.into())]),
                target: Some(w::Descriptor { digest }),
            }),
            mask: Self::only(key),
        };
        let reply = required(
            self.shared
                .rpc::<w::ImageReply>(self.org, w::IMAGES, "Update", update)
                .await?,
        )?;
        required(
            required(reply.image)?
                .labels
                .remove(key)
                .filter(|now| now == value),
        )
        .map(drop)
    }

    async fn label_layer(&self, layer: &str, files: &str) -> Result<(), Error> {
        let update = w::SnapshotUpdate {
            snapshotter: SNAPSHOTTER.into(),
            info: Some(w::Snapshot {
                name: layer.into(),
                labels: BTreeMap::from([(FILES.into(), files.into())]),
                ..w::Snapshot::default()
            }),
            mask: Self::only(FILES),
        };
        let reply = required(
            self.shared
                .rpc::<w::SnapshotReply>(self.org, w::SNAPSHOTS, "Update", update)
                .await?,
        )?;
        required(
            required(reply.info)?
                .labels
                .remove(FILES)
                .filter(|now| now == files),
        )
        .map(drop)
    }

    async fn release(&self) -> Result<(), Error> {
        let leases = required(
            self.shared
                .rpc::<w::Leases>(self.org, w::LEASES, "List", w::Empty {})
                .await?,
        )?;
        for lease in leases.leases {
            let id = lease.id;
            let delete = w::DeleteLease { id, sync: true };
            self.shared
                .rpc::<w::Empty>(self.org, w::LEASES, "Delete", delete)
                .await?;
        }
        Ok(())
    }

    async fn remove(&self, image: &str) -> Result<(), Error> {
        let delete = w::DeleteImage {
            name: image.into(),
            sync: true,
            target: None,
        };
        self.shared
            .rpc::<w::Empty>(self.org, w::IMAGES, "Delete", delete)
            .await?;
        Ok(())
    }
}
