//! System images as the VM and sandbox drivers see them: name an image, get a
//! verified local file that many machines may read at the same time.

use crate::{download::Progress, Digest, MediaKind};
use std::fs::File;
use std::path::PathBuf;
use uuid::Uuid;

pub mod listed;
pub mod node;

/// The system images of one node.
///
/// An image is named by the ID that a machine's `ImageRef` holds. A listed
/// image is the same for every project. An image that someone added is found
/// only in its own project.
pub trait ImageFiles: Send + Sync {
    /// Starts getting the image, or continues, and returns at once. Call it
    /// again to follow the progress, or to retry after a failure.
    fn prepare(&self, project: Uuid, image: Uuid, media: MediaKind) -> ImageState;

    /// Opens an image that is ready and holds it for `user`, one VM or lease.
    ///
    /// The hold is durable. It keeps the file in place after a restart of the
    /// daemon, until `release`. Opening again for the same user is harmless.
    /// The first open after a restart reads the whole file to verify it, so do
    /// not call this on an async worker thread.
    fn open(
        &self,
        project: Uuid,
        image: Uuid,
        media: MediaKind,
        user: Uuid,
    ) -> Result<ImageFile, ImageProblem>;

    /// Ends the hold of `user`. Call it only when no process of the user has the
    /// file open and every disk that is based on it is destroyed. A stopped VM
    /// keeps such a disk, so it keeps its hold until it is deleted.
    ///
    /// Releasing twice, or without a hold, is harmless. But a user has one hold,
    /// however often it opened the image, so a late or repeated release must
    /// not follow a newer `open` for the same user: it would end that hold.
    fn release(&self, project: Uuid, image: Uuid, user: Uuid) -> Result<(), ImageProblem>;
}

/// A verified file that nobody may write to. `RawDisk` always holds the plain
/// bytes of the disk, in whatever format the publisher ships it.
#[derive(Debug)]
pub struct ImageFile {
    pub path: PathBuf,
    pub file: File,
    pub media: MediaKind,
    /// The SHA-256 of exactly this file, not of what the publisher ships.
    pub digest: Digest,
    /// The length of the file. For a disk this is the smallest disk a machine
    /// can have.
    pub size: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImageState {
    /// Other images go first.
    Waiting,
    Downloading(Progress),
    /// Everything arrived and is being checked and unpacked.
    Preparing,
    Ready,
    Failed(ImageProblem),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImageProblem {
    /// No such image exists for this project.
    Unknown,
    /// The image exists but is not on this node yet. Call `prepare`.
    NotReady,
    /// The image is not of the kind that was asked for.
    WrongKind,
    /// The bytes on this node no longer match. `prepare` gets them again once
    /// nothing uses the image.
    Damaged,
    Download(crate::download::DownloadError),
    /// The publisher's file matches its checksum but is not a usable image.
    Unusable(&'static str),
    Storage(crate::Error),
}

impl std::fmt::Display for ImageProblem {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unknown => out.write_str("there is no such image in this project"),
            Self::NotReady => out.write_str("the image is not on this node yet"),
            Self::WrongKind => out.write_str("the image is of another kind"),
            Self::Damaged => out.write_str("the copy of the image on this node is damaged"),
            Self::Download(error) => error.fmt(out),
            Self::Unusable(reason) => write!(out, "the image cannot be used: {reason}"),
            Self::Storage(error) => error.fmt(out),
        }
    }
}

impl std::error::Error for ImageProblem {}
