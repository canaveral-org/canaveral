//! Whether the Console is signed in to an installation, and as whom.

use canaveral_sdk::types::Me;

use super::errors::Wording;

/// What the Console knows about its session. The SDK changes it: the session
/// file, which the Console and the command line tool share, and the API's
/// answers.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Session {
    /// Reading the session and asking the API who it belongs to.
    #[default]
    Connecting,
    SignedIn(Me),
    SignedOut(SignedOut),
    /// The API no longer accepts the session.
    Expired,
    /// The API could not be reached, or refused for another reason.
    ConnectionLost(Wording),
}

/// Why there is no session.
#[derive(Clone, Debug, PartialEq)]
pub enum SignedOut {
    /// Nobody has signed in on this computer.
    NotSignedIn,
    /// The saved session is for another installation.
    OtherInstallation,
    /// The address or the session file cannot be used.
    Unusable(Wording),
}

impl Session {
    pub fn me(&self) -> Option<&Me> {
        match self {
            Self::SignedIn(me) => Some(me),
            _ => None,
        }
    }

    /// Whether trying again could change the state.
    pub fn can_retry(&self) -> bool {
        !matches!(self, Self::Connecting | Self::SignedIn(_))
    }

    /// Whether the person can sign in here: the address works, and there is
    /// no session it accepts.
    pub fn can_sign_in(&self) -> bool {
        matches!(
            self,
            Self::SignedOut(SignedOut::NotSignedIn | SignedOut::OtherInstallation) | Self::Expired
        )
    }
}

/// Something the person started on the Connection screen: signing in or out,
/// setting up an account, or a change to the profiles. One runs at a time.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Attempt {
    #[default]
    Idle,
    Sending,
    Failed(Wording),
}

impl Attempt {
    pub fn is_sending(&self) -> bool {
        matches!(self, Self::Sending)
    }
}

/// What a cluster on the computer itself is called until it has a name.
pub const THIS_COMPUTER: &str = "This computer's cluster";

/// A profile, as the Connection screen lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileRow {
    pub name: String,
    /// The person's own name for the cluster.
    pub cluster_name: Option<String>,
    /// The installation's address.
    pub address: String,
    /// Whether that address reaches only this computer.
    pub this_computer: bool,
    /// Whether the profile holds a session for its address.
    pub signed_in: bool,
    /// Whether the Console uses it now, at that address. A setting can give
    /// the profile's name another address, which is then another place.
    pub current: bool,
}

impl ProfileRow {
    /// What the person calls the cluster, or else the profile's name.
    pub fn title(&self) -> &str {
        match &self.cluster_name {
            Some(name) => name,
            None if self.this_computer && self.name == "default" => THIS_COMPUTER,
            None => &self.name,
        }
    }
}

/// A link that the person made for someone else.
#[derive(Clone, PartialEq, Eq)]
pub struct MadeLink {
    /// The name of the cluster that it leads to.
    pub name: String,
    pub link: String,
}

/// What a pasted link leads to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkReview {
    /// The cluster's own name.
    pub name: String,
    /// The address that works from here.
    pub address: String,
    pub kind: LinkKind,
}

impl LinkReview {
    /// What the person calls the cluster already, or else its own name.
    pub fn title(&self) -> &str {
        match &self.kind {
            LinkKind::New => &self.name,
            LinkKind::Saved { title } | LinkKind::Moved { title, .. } => title,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkKind {
    New,
    /// It is saved already and the link changes nothing.
    Saved {
        title: String,
    },
    /// It is saved already, with another address or certificate.
    Moved {
        title: String,
        from: String,
    },
}
