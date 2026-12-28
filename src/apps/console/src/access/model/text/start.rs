//! What the way to a cluster says.

use crate::model::session::{LinkKind, LinkReview};

pub const CREATE: &str = "Create a cluster";
pub const CONNECT: &str = "Connect to a cluster";
pub const THIS_COMPUTER: &str = "Use the cluster on this computer";
pub const BACK: &str = "Go back";
pub const LINK: &str = "Connection link";
pub const CONTINUE: &str = "Continue";
pub const LOOKING: &str = "Looking for the cluster…";
pub const CLUSTER_NAME: &str = "Your name for it";
pub const SAVE: &str = "Save and sign in";
pub const OPEN: &str = "Open it";
pub const REPLACE: &str = "Use the new address and sign in again";

pub const INVITE_SECTION: &str = "Let someone connect";
pub const MAKE_LINK: &str = "Make a connection link";
pub const MAKING_LINK: &str = "Making a link…";
pub const COPY_LINK: &str = "Copy link";

pub fn intro() -> Vec<String> {
    vec![
        "No cluster is saved on this computer yet.".into(),
        "Create one on a machine of your own, or connect to one that exists.".into(),
    ]
}

/// The Console cannot install a machine yet, so it says how it is done.
pub fn create_steps() -> Vec<String> {
    vec![
        "A cluster starts on its first machine, a Mac with Apple silicon or a Linux machine, and keeps its state there.".into(),
        "The Console cannot install that machine yet. Follow the instructions at github.com/canaveralorg/canaveral, under Install the Canaveral service. They end with a setup credential, which makes you the first operator.".into(),
        "If you installed it on this computer, use the cluster on this computer and set up your account there.".into(),
        "If it is another machine, give it a network address and a certificate as the instructions say. Then sign in there with the canaveral command, run canaveral cluster link, and connect here with the link that it prints.".into(),
    ]
}

pub fn link_intro() -> Vec<String> {
    vec![
        "Paste the link that the cluster's admin gave you, or one from your other computer.".into(),
        "It says where the cluster is and proves that it is the right one. You still sign in."
            .into(),
    ]
}

/// What a link leads to, before anything is saved.
pub fn review(review: &LinkReview) -> Vec<String> {
    let LinkReview { name, address, .. } = review;
    match &review.kind {
        LinkKind::New => vec![
            format!("This is {name}, at {address}."),
            "It has the certificate that the link names. Check that you got the link from someone you trust.".into(),
        ],
        LinkKind::Saved { title } => vec![
            format!("You already have this cluster: {title}, at {address}."),
            "Nothing changes.".into(),
        ],
        LinkKind::Moved { title, from } => vec![
            format!("This link changes a cluster that you already have: {title}."),
            if from == address {
                format!("It stays at {address}, but with another certificate.")
            } else {
                format!("It was at {from}, and the link says {address}.")
            },
            "If you did not expect this, ask the cluster's admin first. You are signed out of it on this computer and sign in again.".into(),
        ],
    }
}

pub fn made_link() -> Vec<String> {
    vec![
        "The link is ready. It works for 7 days.".into(),
        "It holds the cluster's address and public certificate, and no password. Whoever gets it needs an account to sign in.".into(),
    ]
}

pub fn invite_intro() -> Vec<String> {
    vec!["Give this link to someone with an account here, or use it on your other computer.".into()]
}
