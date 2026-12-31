//! The words a person reads when something goes wrong: what happened, and what
//! to do. Every error of the SDK is turned into text here and nowhere else, so
//! the same refusal reads the same on every screen.

use std::borrow::Cow;

#[cfg(not(target_arch = "wasm32"))]
use canaveral_sdk::stored::StoreError;
use canaveral_sdk::{CertificateProblem, ConfigError, Error, ErrorCode, LinkError};

/// The server may have received this change, but its answer was lost.
pub(crate) fn answer_was_lost(error: &Error) -> bool {
    matches!(error, Error::UncertainMutation(_))
}

/// What happened, and what the person can do about it.
#[derive(Clone, Debug)]
pub struct Wording {
    /// Index among the form’s text fields, when this message describes one.
    pub field: Option<usize>,
    pub what: Cow<'static, str>,
    pub then: Cow<'static, str>,
}

// Wording comparisons identify the message independently of where it is displayed.
impl PartialEq for Wording {
    fn eq(&self, other: &Self) -> bool {
        self.what == other.what && self.then == other.then
    }
}
impl Eq for Wording {}

impl Wording {
    pub fn at(mut self, field: usize) -> Self {
        self.field = Some(field);
        self
    }

    pub fn after(mut self, offset: usize) -> Self {
        self.field = self.field.map(|field| field + offset);
        self
    }
}

const fn w(what: &'static str, then: &'static str) -> Wording {
    Wording {
        field: None,
        what: Cow::Borrowed(what),
        then: Cow::Borrowed(then),
    }
}

/// Both a lone session file and a profile are set, which the command line tool
/// refuses too.
pub const SESSION_FILE_AND_PROFILE: Wording = w(
    "Set CANAVERAL_CORE_SESSION_FILE or CANAVERAL_CORE_PROFILE, not both.",
    "Unset one of them, then start the Console again.",
);

/// An account ID that is not one, refused before anything is sent.
pub const ACCOUNT_ID_INVALID: Wording = w(
    "That is not an account ID.",
    "Enter the account ID you got at setup.",
);

/// The account may not see the services of a project.
pub const SERVICES_FOR_ADMINS: Wording = w(
    "Only admins of this project see its services.",
    "Ask an admin of the project to make you an admin too.",
);

/// The account may see a service, and not what its containers wrote.
pub const OUTPUT_FOR_ADMINS: Wording = w(
    "Only admins of this project read what a service wrote.",
    "Ask an admin of the project what went wrong, or to make you an admin too.",
);

/// A new account without a name.
pub const DISPLAY_NAME_MISSING: Wording = w(
    "The new account needs a name.",
    "Enter the name that others see.",
);

/// A new account without a password.
pub const PASSWORD_MISSING: Wording = w(
    "The new account needs a password.",
    "Enter a new password twice.",
);

/// The new password and its repetition differ.
pub const PASSWORDS_DIFFER: Wording = w(
    "The two passwords are not the same.",
    "Enter the new password twice.",
);

/// A new profile under the name of one that exists.
pub const PROFILE_EXISTS: Wording = w(
    "A profile with this name exists.",
    "Choose another name, or remove that profile first.",
);

/// The certificate authority file of a new profile cannot be read.
pub const PROFILE_CA_UNREADABLE: Wording = w(
    "The certificate authority file cannot be read.",
    "Check the path of the certificate file.",
);

/// The certificate authority file of a new profile is not a certificate.
pub const PROFILE_CA_INVALID: Wording = w(
    "The certificate authority file is not a certificate.",
    "Check the path of the certificate file.",
);

/// A link for others needs an address that others can reach.
pub const LINK_LOCAL_ADDRESS: Wording = w(
    "You are connected to an address that works only on this computer, so a link would not work elsewhere.",
    "Run canaveral cluster link with --address and the cluster's https address, or connect to that address first.",
);

/// Only an operator can read what a first link needs.
pub const LINK_NEEDS_OPERATOR: Wording = w(
    "Only an operator of the cluster can make its first link.",
    "Ask an operator for one. Once you connected with a link, you can pass it on yourself.",
);

/// The profile in use cannot be removed while one of its requests is out.
pub const PROFILE_BUSY: Wording = w(
    "The Console is still waiting for this profile's installation.",
    "Wait for the answer, then remove the profile.",
);

/// A change was started while nobody is signed in.
pub const NOT_SIGNED_IN: Wording = w(
    "You are not signed in.",
    "Sign in on the Connection screen.",
);

/// No port of this computer could be opened for a service.
pub const NO_LOCAL_PORT: Wording = w(
    "This computer has no port free for the service.",
    "Close a program that you do not need, then try again.",
);

pub const NO_LOCAL_APP_CONNECTION: Wording =
    w("This computer could not open the connection.", TRY_AGAIN);

/// What a dashboard app says when it cannot connect.
pub fn describe_app_connection(error: &Error) -> Wording {
    match error.code() {
        Some(ErrorCode::Unauthenticated) => NOT_SIGNED_IN,
        Some(ErrorCode::Forbidden | ErrorCode::NotFound) => w(
            "You can no longer open this app.",
            "Ask a project admin if you still need it.",
        ),
        Some(ErrorCode::ClientPortClosed) => w(
            "This app is closed to connections from your computer.",
            "Ask a project admin to make it available.",
        ),
        Some(ErrorCode::ClientNoHealthyCopy) => {
            w("The Console could not connect just now.", TRY_AGAIN)
        }
        Some(ErrorCode::ClientConnectionLimit) => {
            w("This app has too many connections right now.", TRY_AGAIN)
        }
        Some(ErrorCode::ClientConnectionRefused) => {
            w("This app did not accept the connection.", TRY_AGAIN)
        }
        Some(ErrorCode::ClientCopyLost) => w("The connection to this app was lost.", TRY_AGAIN),
        _ => w("The Console could not reach this app.", TRY_AGAIN),
    }
}

/// An edit was started before the thing it changes was read.
pub const NOT_LOADED: Wording = w(
    "The Console has not read this yet.",
    "Wait until it shows, then make your change.",
);

/// A name field was left empty.
pub const NAME_MISSING: Wording = w("A name is needed.", "Enter a name.");

/// A setup credential that an account cannot accept. The API gives a used, an
/// expired, an unknown credential and one that sets up a new account the same
/// refusal, and so does the Console.
pub const INVITATION_REFUSED: Wording = w(
    "The installation did not accept this setup credential.",
    "It may be used, expired or meant to set up a new account. Ask for a new invitation, or set up an account on the Connection screen.",
);

/// A tile that lacks what members read.
pub const TILE_INCOMPLETE: Wording = w(
    "The tile needs a name and a sentence.",
    "Fill in both, so members know what the app is for.",
);

/// A tile of a service that has neither a port nor a public address.
pub const NOTHING_TO_OPEN: Wording = w(
    "This service has nothing to open.",
    "Give it a port first. Then you can show it to members.",
);

/// What the tile opened is gone, and there is something else that it can open.
pub const NOTHING_CHOSEN: Wording = w(
    "This tile does not open anything yet.",
    "Choose what it opens. What it opened before may be gone.",
);

/// An edit on a version that someone changed meanwhile. The Console has read
/// it again.
pub const REOPEN_CHANGED: Wording = w(
    "Someone changed this while you were editing it.",
    "Cancel this dialog and check the refreshed information before making a new change.",
);

pub const CHANGED_MEANWHILE: Wording = w(
    "Someone changed this while you were editing it.",
    "The Console has read it again. Make your change on the new version.",
);

/// A change whose answer was lost, and which the API keeps no receipt of, so
/// it cannot be sent again as itself. The Console has read the state again.
pub const CHANGE_UNCERTAIN: Wording = w(
    "The change may have been made, but its answer was lost.",
    "The Console has read it again. If the change is not there, make it again.",
);

/// The session ended before it was known whether a service was made. The form
/// is empty again by then.
pub const SERVICE_MAY_EXIST: Wording = w(
    "The service may have been made, but its answer was lost.",
    "Look for it in the list of services. If it is not there, make it again.",
);

/// The same for one that is planned on a canvas, which keeps its ID.
pub const PLANNED_MAY_EXIST: Wording = w(
    "The service may be made already, because the answer was lost.",
    "Applying it again does not make it twice.",
);

/// A role that the installation does not define. The command line tool
/// refuses it too.
pub const ROLES_INVALID: Wording = w(
    "A role is not one the installation knows.",
    "Use control and the host roles vm, container, mobile-device, browser, model, volume, bucket, database, share, ingress and relay, separated by commas.",
);

/// A setting that takes a whole number got something else.
pub const SETTING_NUMBER_INVALID: Wording = w(
    "That is not a whole number.",
    "Enter only the number, without its unit.",
);

/// An edit that changes nothing, which the command line tool refuses too.
pub const NOTHING_CHANGED: Wording = w(
    "Nothing was changed.",
    "Change the name, the roles or a budget.",
);

/// A change of a service that changes nothing.
pub const SERVICE_NOT_CHANGED: Wording = w("Nothing was changed.", "Change something, or cancel.");

/// Ports that are not a name and a number each.
pub const PORTS_INVALID: Wording = w(
    "The ports are not in the expected form.",
    "Write a name and a number for each of at most 8 ports, separated by commas, such as http 8080, metrics 9090. A name has lowercase letters, digits and hyphens.",
);

/// A port that the service already has.
pub const PORTS_TWICE: Wording = w(
    "Two ports of this service have the same name or number.",
    "Give each port its own. The containers of a service share their ports.",
);

/// A copy of a new service that is larger than any machine it is for.
pub const NO_MACHINE_FITS: Wording = w(
    "This size fits on no machine here.",
    "Choose a smaller size, or ask an operator to set aside more on a machine.",
);

/// A port of a new service that cannot be added to it.
pub const PORT_NOT_ADDED: Wording = w(
    "This port cannot be added.",
    "Enter a number from 1 to 65535. Its name may have small letters, digits and hyphens, and a service has at most 8 ports.",
);

/// A health check of a port that the container does not have.
pub const CHECK_PORT_UNKNOWN: Wording = w(
    "The health check needs one of the ports above.",
    "Enter the name of that port, or leave it empty for no health check.",
);

/// Numbers of a health check outside the contract's bounds.
pub const CHECK_INVALID: Wording = w(
    "The numbers of the health check are not possible.",
    "Check every 1 to 3600 seconds, wait no longer than that for an answer, and count 1 to 20 in a row.",
);

/// A look-up without an image to look for.
pub const IMAGE_MISSING: Wording = w(
    "No image is named yet.",
    "Enter the image to run, such as nginx:1.29, then look it up.",
);

/// The field names an image that nobody asked about yet.
pub const IMAGE_NOT_LOOKED_UP: Wording = w(
    "The image has not been looked up yet.",
    "Look it up, to see what it is and fill in the rest.",
);

/// An image with a problem that the form cannot solve.
pub const IMAGE_BLOCKED: Wording = w(
    "This image cannot start with this form.",
    "Choose another image, or create the service from JSON.",
);

/// The field names another image than the one that was found.
pub const IMAGE_RENAMED: Wording = w(
    "This is not the image that was looked up.",
    "Look it up again, to see what it is and fill in the rest.",
);

/// A name that the contract does not take for a service, a virtual machine or
/// a route.
pub const SERVICE_NAME_INVALID: Wording = w(
    "The name cannot be used.",
    "Use up to 63 small letters, digits and hyphens, with a letter or digit at both ends, such as my-site.",
);

/// CPUs that are not a number of thousandths.
pub const CPUS_INVALID: Wording = w(
    "The number of CPUs is not possible.",
    "Enter a number above zero, such as 0.25 or 2, with at most three digits after the point.",
);

/// An amount of memory that is not a size.
pub const MEMORY_INVALID: Wording = w(
    "The amount of memory is not possible.",
    "Enter a number and a unit, such as 256 MB or 1 GB.",
);

/// A command that the contract does not take.
pub const COMMAND_INVALID: Wording = w(
    "The command cannot be used.",
    "Use a program name or path, such as app --port 8080, and close every quote.",
);

/// An image that names no program, without a command.
pub const COMMAND_MISSING: Wording = w(
    "This image needs a command.",
    "Enter the name or path of the program to start, such as app or /usr/bin/app.",
);

/// More variables than one container takes.
pub const VARIABLES_TOO_LARGE: Wording = w(
    "The environment variables are too large.",
    "Use at most 64, with at most 16 KB of names and values together.",
);

/// A variable with a name that the contract does not take.
pub fn variable_name(name: &str) -> Wording {
    Wording {
        field: None,
        what: match name {
            "" => "A variable has a value but no name.".into(),
            name => format!("{name} cannot be the name of a variable.").into(),
        },
        then: "Use letters, digits and underscores, and do not start with a digit.".into(),
    }
}

/// Two variables with one name.
pub fn variable_twice(name: &str) -> Wording {
    Wording {
        field: None,
        what: format!("The variable {name} is there twice.").into(),
        then: "Remove one of them.".into(),
    }
}

/// A variable with a value that the contract does not take.
pub fn variable_value(name: &str) -> Wording {
    Wording {
        field: None,
        what: format!("The value of {name} is too long.").into(),
        then: "Use at most 4096 bytes.".into(),
    }
}

/// A change of a service that lost to another one. The reports of its nodes
/// count as changes too.
pub const SERVICE_MOVED: Wording = w(
    "The service changed just before this arrived, so nothing was done.",
    "Try again. The Console has read it again, and says so if someone changed its settings.",
);

/// A change of a service by someone who is not an admin of its project.
pub const SERVICE_CHANGE_FOR_ADMINS: Wording = w(
    "Only admins of this project change its services.",
    "Ask an admin of the project to make the change, or to make you an admin too.",
);

/// A size of a new volume that is not a whole number of GB, or too large.
pub const VOLUME_SIZE_INVALID: Wording = w(
    "This is not a size that a volume can have.",
    "Enter a whole number of GB, such as 10. The most is 1024 GB.",
);

/// Where a volume of a service has to be cannot be told.
pub const VOLUME_HOME_UNKNOWN: Wording = w(
    "The Console cannot tell which machine keeps the data of this service.",
    "Use the command line tool to give it another volume.",
);

/// A new volume for a service that runs nowhere, for someone who cannot choose
/// a machine.
pub const VOLUME_NEEDS_MACHINE: Wording = w(
    "The service does not run on a machine yet.",
    "Start it first. The volume goes on the machine where it runs.",
);

/// A new volume while no machine that suits the service takes one, for someone
/// who sees them all.
pub const NO_MACHINE_HOLDS: Wording = w(
    "No machine that can run this service takes a new volume now.",
    "Give a machine that is for this organisation only the role volume first.",
);

/// A new volume without the machine that somebody has to choose.
pub const MACHINE_MISSING: Wording = w(
    "No machine is chosen.",
    "Choose the machine that keeps the volume. The service then runs there.",
);

/// No volume was chosen for a service.
pub const VOLUME_MISSING: Wording = w(
    "No volume is chosen.",
    "Choose the volume that the service gets.",
);

/// No container was chosen for a volume.
pub const WRITER_MISSING: Wording = w(
    "No container is chosen.",
    "Choose the container that uses the volume.",
);

/// A volume that its machine has not made, or that something else has.
pub const VOLUME_NOT_FREE: Wording = w(
    "The volume is not ready to be used yet, or something else has it.",
    "Try again in a moment. If it stays like this, an operator can see on the machine what is wrong.",
);

/// A volume on a machine where the service cannot run.
pub const VOLUME_ELSEWHERE: Wording = w(
    "The service cannot run on the machine that has this volume.",
    "Close this and choose another volume. An operator can see on the machine what is wrong.",
);

/// A volume on another machine, while the machines are not read.
pub const MACHINES_UNREAD: Wording = w(
    "The Console could not read yet whether the service can run on the machine that has this volume.",
    "Try again in a moment.",
);

/// The folder of a volume in a container is not one the contract takes.
pub const FOLDER_INVALID: Wording = w(
    "This is not a folder that a volume can have.",
    "Enter one folder, such as /data. It has lowercase letters, digits and hyphens.",
);

pub const FOLDER_OF_SYSTEM: Wording = w(
    "The system in the container needs this folder.",
    "Enter another folder, such as /data.",
);

pub const FOLDER_TAKEN: Wording = w(
    "Another volume of this container has this folder.",
    "Enter another folder.",
);

/// The text for a volume that could not be made.
pub fn describe_new_volume(error: &Error) -> Wording {
    match error.code() {
        Some(ErrorCode::Forbidden) => w(
            "Only admins of this project make volumes.",
            "Ask an admin of the project to make it, or to make you an admin too.",
        ),
        _ => describe_change(error),
    }
}

/// The removal of a service that a database is connected to.
pub const SERVICE_HAS_DATABASE: Wording = w(
    "A database is still connected to this service.",
    "Disconnect it on the Databases screen, then remove the service.",
);

/// The removal of a service that is not under direct management.
pub const SERVICE_MANAGED: Wording = w(
    "Something else manages this service.",
    "Change its management to people and keys first, then remove it.",
);

/// The text for a failed change of a service.
pub fn describe_service_change(error: &Error) -> Wording {
    match error.code() {
        // One that may have been made before says so.
        Some(ErrorCode::VersionConflict) if !matches!(error, Error::UncertainMutation(_)) => {
            SERVICE_MOVED
        }
        Some(ErrorCode::Forbidden) => SERVICE_CHANGE_FOR_ADMINS,
        _ => describe_change(error),
    }
}

/// Refusals of a rollback, including a newer service and an expired version.
pub fn describe_service_rollback(error: &Error) -> Wording {
    match error.code() {
        Some(ErrorCode::PermanentManagementConflict) => w(
            "Who manages this service is not settled.",
            "Settle its management before going back.",
        ),
        _ => describe_service_change(error),
    }
}

/// Someone who may not change the secrets of a project.
pub const SECRETS_FOR_ADMINS: Wording = w(
    "Only admins of this project change its secrets.",
    "Ask an admin of the project to make the change, or to make you an admin too.",
);

/// The text for a failed change of a secret.
pub fn describe_secret_change(error: &Error) -> Wording {
    match error.code() {
        Some(ErrorCode::Forbidden) => SECRETS_FOR_ADMINS,
        _ => describe_change(error),
    }
}

/// The text for a failed removal of a service.
pub fn describe_service_removal(error: &Error) -> Wording {
    match error.code() {
        Some(ErrorCode::ParentNotEmpty) => SERVICE_HAS_DATABASE,
        Some(ErrorCode::PermanentManagementConflict) => SERVICE_MANAGED,
        _ => describe_service_change(error),
    }
}

/// A new size of a volume that is not a whole number of GB, or too large.
pub const GROWTH_INVALID: Wording = w(
    "This is not a size that a volume can have.",
    "Enter a whole number of GB, up to 1024.",
);

/// A new size of a volume that is not larger than `now`.
pub fn growth_too_small(now: &str) -> Wording {
    Wording {
        field: None,
        what: "A volume can only become larger.".into(),
        then: format!("Enter more than the {now} that it has now.").into(),
    }
}

/// A name of a volume that the contract does not take.
pub const VOLUME_NAME_INVALID: Wording = w(
    "The name cannot be used.",
    "Use up to 63 small letters, digits and hyphens, with a letter or digit at both ends, such as uploads.",
);

/// The text for a volume that could not be removed.
pub fn describe_volume_removal(error: &Error) -> Wording {
    match error.code() {
        Some(ErrorCode::VolumeReferenced) => w(
            "A service or virtual machine still has this volume, so it was not removed.",
            "Take the volume away from it first.",
        ),
        Some(ErrorCode::VolumeWriterBusy) => w(
            "The machine has not let go of this volume yet, so it was not removed.",
            "Wait a moment, then try again.",
        ),
        _ => describe_volume_change(error),
    }
}

/// The text for a failed change of a volume.
pub fn describe_volume_change(error: &Error) -> Wording {
    match error.code() {
        // One that may have been made before says so.
        Some(ErrorCode::VersionConflict) if !matches!(error, Error::UncertainMutation(_)) => w(
            "The volume changed just before this arrived, so nothing was done.",
            "Try again. The Console has read it again, and says so if someone else changed it.",
        ),
        Some(ErrorCode::Forbidden) => w(
            "Only admins of this project change its volumes.",
            "Ask an admin of the project to make the change, or to make you an admin too.",
        ),
        Some(ErrorCode::VolumeQuota) => w(
            "This is more than the volumes of the project may have together.",
            "Choose a smaller size, or ask an owner to raise the limit.",
        ),
        Some(ErrorCode::VolumeContribution) => w(
            "The machine of this volume does not give this much space to volumes.",
            "Choose a smaller size, or let the machine give more space to volumes.",
        ),
        _ => describe_change(error),
    }
}

pub const SIMULATOR_NOT_YOURS: Wording = w(
    "Only the person who borrowed this simulator can use it.",
    "Borrow one of your own: canaveral simulator borrow.",
);

pub const SIMULATOR_KEY_GONE: Wording = w(
    "The key to this simulator was already given out, and it is given once.",
    "Use it where it was opened first. If that is closed, return this simulator and borrow another one.",
);

pub const SIMULATOR_ENDED: Wording = w(
    "The simulator was returned, or its time is up.",
    "Borrow another one: canaveral simulator borrow.",
);

pub const SIMULATOR_AWAY: Wording = w(
    "The Mac with this simulator does not answer.",
    "Open the screen again in a moment.",
);

/// A new node identity without its mesh public key.
pub const MESH_KEY_MISSING: Wording = w(
    "A mesh public key is needed.",
    "Enter the node's new mesh public key.",
);

/// A lifetime that is not a whole number of seconds.
pub const LIFETIME_INVALID: Wording = w(
    "The lifetime is not a whole number of seconds.",
    "Enter the seconds the token stays valid, or leave the field empty for the installation's default.",
);

/// The installation offers no address or authority that a node can join
/// through, so no join string can be made.
pub const JOIN_MATERIAL_INVALID: Wording = w(
    "The installation does not offer what a node needs to join.",
    "Check that a control node advertises an enrolment address, then try again.",
);

/// The Console could not make a random token.
pub const CREDENTIAL_UNAVAILABLE: Wording = w(
    "The Console could not make a token.",
    "Try again. If it happens again, this computer may not offer random numbers to programs.",
);

/// The join string would be larger than a node accepts.
pub const JOIN_STRING_TOO_LARGE: Wording = w(
    "The join string would be larger than a node accepts.",
    ASK_OPERATOR,
);

/// A prepared membership change that is not JSON.
pub const CHANGE_NOT_JSON: Wording = w(
    "The change is not valid JSON.",
    "Paste the change as the command canaveral node membership takes it.",
);

/// The control set has no intent to apply, archive or withdraw.
pub const NO_PENDING_INTENT: Wording = w(
    "No membership change is waiting.",
    "Prepare a change first.",
);

/// The control set has no checkpoint to archive.
pub const NO_CHECKPOINT_REQUIRED: Wording = w(
    "The waiting change needs no checkpoint.",
    "Apply the change instead.",
);

/// Field `index` of an amount, in the order of [`super::forms::AMOUNT_FIELDS`],
/// that could not be read. `of` names which amount, where a form has several.
pub fn invalid_amount(index: usize, of: Option<&str>) -> Wording {
    let field = ["CPU count", "memory", "disk", "GPU memory"][index];
    let of = of.map_or_default(|of| format!(" for {of}"));
    let example = match index {
        0 => "as a number, such as 2 or 0.5",
        _ => "as a size, such as 8 GB",
    };
    Wording {
        field: Some(index),
        what: format!("Type the {field}{of} {example}.").into(),
        then: "".into(),
    }
}

/// A new project key that may do nothing.
pub const KEY_ACTION_MISSING: Wording = w(
    "The key may not do anything yet.",
    "Tick at least one thing that it may do.",
);

/// A form that needs one of its choices made, such as a role.
pub const CHOICE_MISSING: Wording = w("A choice is needed.", "Choose one of the options.");

/// A project that still holds something cannot be deleted.
pub const PROJECT_NOT_EMPTY: Wording = w(
    "This project is not empty.",
    "Remove what it still holds, such as its workloads, then delete it.",
);

/// A change that would leave an organisation without an owner.
pub const LAST_OWNER: Wording = w(
    "This is the organisation's last owner.",
    "Make another member an owner first.",
);

/// A change that would leave a project without an admin.
pub const LAST_PROJECT_ADMIN: Wording = w(
    "This is the project's last admin.",
    "Make someone else an admin first.",
);

/// A list of IDs that are not all UUIDs.
pub const IDS_INVALID: Wording = w(
    "Every ID in the list must be a UUID.",
    "Enter the IDs separated by commas, or leave the field empty.",
);

/// An image ID that is not a UUID.
pub const IMAGE_ID_INVALID: Wording = w(
    "The image ID is not a UUID.",
    "Enter the ID of an image of the installation.",
);

/// A stack ID that is not a UUID.
pub const STACK_ID_INVALID: Wording = w(
    "The stack ID is not a UUID.",
    "Enter the ID of the stack that is to manage it.",
);

/// A spec typed as JSON that is not a JSON object.
pub const SPEC_NOT_JSON: Wording = w(
    "The description is not a JSON object.",
    "Paste the description as the command line tool takes it in a file.",
);

/// A new spec typed as JSON that does not match the contract, or that has a
/// field this version does not know. The command line tool refuses it too.
pub const SPEC_UNKNOWN: Wording = w(
    "The description does not match this kind of resource, or has a field this Console does not know.",
    "Check the description against the contract, then try again.",
);

/// A database name that is not a DNS label, as the contract asks.
pub const DATABASE_NAME_INVALID: Wording = w(
    "A database name is 1 to 63 lowercase letters, digits and hyphens, and starts and ends with a letter or a digit.",
    "Enter a name such as orders or app-cache.",
);

/// A name that is longer than an engine can take, such as one that leaves no
/// room for the name of its server.
pub fn database_name_long(engine: &str, longest: u64) -> Wording {
    Wording {
        field: None,
        what: format!("The name of a {engine} database is at most {longest} characters.").into(),
        then: "Enter a shorter name.".into(),
    }
}

/// An irreversible deletion without the name of the thing being deleted.
pub const REMOVAL_NAME_DIFFERS: Wording = w(
    "That name does not match.",
    "Type its name exactly as it is shown, or close the dialog to keep it.",
);

/// The deletion of a database that a service is connected to.
pub const DATABASE_CONNECTED: Wording = w(
    "A service is still connected to this database.",
    "Disconnect it first, then delete the database.",
);

/// The name of a secret that is not a DNS label, as the contract asks.
pub const SECRET_NAME_INVALID: Wording = w(
    "The name of a secret is 1 to 63 lowercase letters, digits and hyphens, and starts and ends with a letter or a digit.",
    "Enter a name such as database-password.",
);

/// A secret without a value.
pub const SECRET_VALUE_MISSING: Wording = w("The value is empty.", "Type or paste the value.");

/// A value that is longer than the contract takes.
pub const SECRET_VALUE_TOO_LONG: Wording = w(
    "The value is longer than 32 KB.",
    "Keep a file of this size in a volume, and only the key to it here.",
);

/// A secret to give, without one chosen.
pub const SECRET_MISSING: Wording = w("No secret is chosen.", "Choose a secret of this project.");

/// A secret to give, without the container that reads it.
pub const READER_MISSING: Wording = w(
    "No container is chosen.",
    "Choose the container that reads the secret.",
);

/// A new database without an engine.
pub const ENGINE_MISSING: Wording = w("A database needs an engine.", "Choose one of the list.");

/// A connection without a service chosen.
pub const SERVICE_MISSING: Wording = w(
    "No service is chosen.",
    "Choose the service of this project that the database is meant for.",
);

/// A connection to the service the database is already connected to.
pub const ALREADY_CONNECTED: Wording = w(
    "The database is already connected to that service.",
    "Choose another service, or close the dialog.",
);

/// A TCP port that is not between 1 and 65535.
pub const PORT_INVALID: Wording = w(
    "The port must be a whole number from 1 to 65535.",
    "Enter the port to listen on.",
);

/// An HTTPS route without a hostname.
pub const HOSTNAME_MISSING: Wording = w(
    "An HTTPS route needs its exact hostname.",
    "Enter a hostname, such as app.example.com.",
);

/// A backend whose service is neither a name of one nor an ID.
pub const SERVICE_UNKNOWN: Wording = w(
    "This project has no service with that name.",
    "Enter the name of a service of this project, or its ID.",
);

/// A service typed by a name that several services have.
pub const SERVICE_NAME_SHARED: Wording = w(
    "Several services of this project have that name.",
    "Enter the ID of the one you mean.",
);

/// A service typed by its name while the services are not read.
pub const SERVICES_UNREAD: Wording = w(
    "The services of this project are not read yet, so the name can't be looked up.",
    "Try again in a moment, or enter the ID of the service.",
);

/// A backend whose ephemeral request is not an ID.
pub const REQUEST_ID_INVALID: Wording = w(
    "An ephemeral request is found by its ID, and this is not one.",
    "Enter the ID of an ephemeral request of this project.",
);

/// A backend without a port.
pub const BACKEND_PORT_INVALID: Wording = w(
    "The backend needs a port: a service's port name, or a port number for an ephemeral request.",
    "Enter the port.",
);

/// A hostname claim without serving nodes.
pub const NODES_MISSING: Wording = w(
    "At least one serving node is needed, and every node ID must be a UUID.",
    "Enter the IDs of the ingress nodes, separated by commas.",
);

/// A publication whose binds do not read as NODE@ADDRESS.
pub const BINDS_INVALID: Wording = w(
    "Every bind must be a node ID and an IP address, as NODE@ADDRESS.",
    "Enter the binds separated by commas, such as a node ID, @ and 192.0.2.10.",
);

/// A renewal whose lifetime is not a whole number of seconds.
pub const SECONDS_INVALID: Wording = w(
    "The lifetime must be a whole number of seconds, more than zero.",
    "Enter how many seconds the lease should last from now.",
);

/// The text for a failed change to a member of an organisation, or to the
/// role of one.
pub fn describe_member_change(error: &Error) -> Wording {
    match error.code() {
        Some(ErrorCode::LastOwner) => LAST_OWNER,
        _ => describe_change(error),
    }
}

/// The text for a failed change to someone's project access.
pub fn describe_project_access_change(error: &Error) -> Wording {
    match error.code() {
        Some(ErrorCode::LastAdmin | ErrorCode::LastOwner) => LAST_PROJECT_ADMIN,
        _ => describe_change(error),
    }
}

/// The text for a failed deletion of a database.
pub fn describe_database_deletion(error: &Error) -> Wording {
    match error.code() {
        Some(ErrorCode::ParentNotEmpty) => DATABASE_CONNECTED,
        _ => describe_change(error),
    }
}

/// The text for a failed deletion of a project.
pub fn describe_project_deletion(error: &Error) -> Wording {
    match error.code() {
        Some(ErrorCode::ParentNotEmpty) => PROJECT_NOT_EMPTY,
        _ => describe_change(error),
    }
}

/// The text for a failed read of a project's services.
pub fn describe_services(error: &Error) -> Wording {
    match error.code() {
        Some(ErrorCode::Forbidden) => SERVICES_FOR_ADMINS,
        _ => describe(error),
    }
}

/// A cluster from before it measured what services use.
pub const USE_NOT_MEASURED: Wording = w(
    "This cluster doesn't measure what services use yet.",
    "Update it to see charts.",
);

/// The text for a failed read of what a service uses.
pub fn describe_service_use(error: &Error) -> Wording {
    match error.status() {
        Some(404) => USE_NOT_MEASURED,
        _ => describe(error),
    }
}

/// The API answers the same for a service that is gone as for a request that a
/// cluster from before restarts does not know.
pub const NO_RESTART: Wording = w(
    "The service is gone, or this cluster can't restart one in one step yet.",
    "Close this to see whether it is still there. If it is, update the cluster, or stop the service and start it again.",
);

/// A restart ends in a running service or says why it does not.
pub const RESTART_NOT_RUNNING: Wording = w(
    "The service is stopped or being removed.",
    "Close this to see how it is now.",
);

/// A restart is a stop and a start, and other changes can come before either.
pub const RESTART_MOVED: Wording = w(
    "The service kept changing, so the restart did not finish.",
    "Close this to see whether it is stopped. If it is, start it again.",
);

/// Whether a refused restart says that the service is not as it is shown.
pub fn restart_found_other(error: &Error) -> bool {
    matches!(
        error.code(),
        Some(ErrorCode::NotFound | ErrorCode::PermanentBusy)
    )
}

/// The text for a failed restart of a service.
pub fn describe_restart(error: &Error) -> Wording {
    match error.code() {
        Some(ErrorCode::NotFound) => NO_RESTART,
        Some(ErrorCode::PermanentBusy) => RESTART_NOT_RUNNING,
        // One that may have been made before says so.
        Some(ErrorCode::VersionConflict) if !matches!(error, Error::UncertainMutation(_)) => {
            RESTART_MOVED
        }
        _ => describe_service_change(error),
    }
}

/// The text for a failed read of what the containers of a service wrote.
pub fn describe_service_output(error: &Error) -> Wording {
    match error.code() {
        Some(ErrorCode::Forbidden) => OUTPUT_FOR_ADMINS,
        _ => describe(error),
    }
}

pub fn describe_service_history(error: &Error) -> Wording {
    match error.code() {
        Some(ErrorCode::Forbidden) => w(
            "Only admins of this project can read earlier deployments.",
            "Ask a project admin to read them.",
        ),
        _ => describe(error),
    }
}

/// The text for the screen of a borrowed simulator that ended or did not open.
pub fn describe_simulator_screen(error: &Error) -> Wording {
    match error.code() {
        Some(ErrorCode::NotFound | ErrorCode::Forbidden) => SIMULATOR_NOT_YOURS,
        Some(ErrorCode::LeaseKeyAlreadyIssued | ErrorCode::LeaseKeyClaimRaced) => {
            SIMULATOR_KEY_GONE
        }
        Some(ErrorCode::CapabilityLeaseEnded) => SIMULATOR_ENDED,
        Some(
            ErrorCode::CapabilityUnavailable
            | ErrorCode::CapabilityUnsupported
            | ErrorCode::CapabilityRemote
            | ErrorCode::CapabilityChannelLost,
        ) => SIMULATOR_AWAY,
        _ => describe(error),
    }
}

/// The text for a failed change in a dialog: [`describe`], except where the
/// dialog has done something about it.
pub fn describe_change(error: &Error) -> Wording {
    match error {
        Error::UncertainMutation(uncertain) if !uncertain.can_retry() => CHANGE_UNCERTAIN,
        error if error.code() == Some(&ErrorCode::VersionConflict) => CHANGED_MEANWHILE,
        error => describe(error),
    }
}

/// The text for a failed acceptance of an invitation.
pub fn describe_invitation(error: &Error) -> Wording {
    match error.code() {
        Some(ErrorCode::InvalidCredentials) => INVITATION_REFUSED,
        _ => describe_change(error),
    }
}

/// The answer of a setup was lost, so the account may exist. The account ID
/// does not depend on the answer.
pub fn setup_uncertain(account_id: &str) -> Wording {
    Wording {
        field: None,
        what: "Setup may have finished.".into(),
        then: format!("Your account ID is {account_id}; try signing in.").into(),
    }
}

const TRY_AGAIN: &str = "Try again in a moment.";
const ASK_OPERATOR: &str = "Ask the operator of the installation to look at it.";

/// The text for a failed request.
pub fn describe(error: &Error) -> Wording {
    if let Some(problem) = error.certificate_problem() {
        return certificate(problem);
    }
    match error {
        Error::UncertainMutation(_) => w(
            "The change may have been made, but its answer was lost.",
            "Try again. The Console sends the same change, so it is not made twice.",
        ),
        Error::Api(api) => {
            let mut wording = code(&api.problem.code);
            // A rate limit says how long to wait. Only whole seconds are worth
            // reading. Other refusals keep their own advice, even with Retry-After.
            let wait = (api.problem.code == ErrorCode::RateLimited)
                .then(|| error.retry_after())
                .flatten()
                .filter(|wait| wait.as_secs() > 0);
            if let Some(wait) = wait {
                wording.then = match wait.as_secs() {
                    1 => "Try again in a second.".into(),
                    seconds => format!("Try again in {seconds} seconds.").into(),
                };
            }
            wording
        }
        Error::Transport(_) => w(
            "The Console could not reach the installation.",
            "Check that the installation is running and that this computer can reach it, then try again.",
        ),
        Error::InvalidResponse(_) => w(
            "The installation sent an answer the Console does not understand.",
            "Something between this computer and the installation may have answered instead. If it happens again, check that the Console and the installation are up to date.",
        ),
        Error::ResponseTooLarge { .. } => w(
            "The answer was larger than the Console accepts.",
            ASK_OPERATOR,
        ),
        Error::IntegrityMismatch => w("An image from the machine arrived damaged.", TRY_AGAIN),
        Error::Closed { .. } => w("The installation closed the connection.", TRY_AGAIN),
        // The SDK refused to send it, so the Console asked for something wrong.
        Error::InvalidRequest {
            reason:
                "This control node does not support devices yet. Finish updating the control nodes, then connect again.",
        } => w(
            "This control node does not support client devices yet.",
            "Finish updating the control nodes, then connect again.",
        ),
        Error::InvalidRequest { .. } => w(
            "The Console could not send this request.",
            "This is a fault in the Console. Report it with what you were doing.",
        ),
    }
}

/// The text for a failed sign-in or sign-out. The API keeps no receipt of
/// them, so trying again is a new request and sending the same one again does
/// not apply: what matters is why the latest attempt failed.
pub fn describe_without_receipt(error: &Error) -> Wording {
    match error {
        Error::UncertainMutation(uncertain) => describe(&uncertain.cause),
        error => describe(error),
    }
}

/// The text for a server whose certificate the SDK refused. Nothing was sent.
pub fn certificate(problem: CertificateProblem) -> Wording {
    match problem {
        CertificateProblem::Untrusted => w(
            "The certificate at this address is not the one that this cluster should have. Nothing was sent.",
            "If the cluster got a new certificate, ask its admin for a new connection link. If not, something else may be answering at its address.",
        ),
        CertificateProblem::OtherAddress => w(
            "The certificate at this address is for another address. Nothing was sent.",
            "Ask the cluster's admin for a connection link with an address that the certificate names.",
        ),
        CertificateProblem::OutOfDate => w(
            "The cluster's certificate has expired or is not valid yet. Nothing was sent.",
            "Check the clock of this computer. If it is right, ask the cluster's admin to renew the certificate.",
        ),
    }
}

/// The text for a connection link that cannot be used.
pub fn link(error: LinkError) -> Wording {
    match error {
        LinkError::NotALink => w(
            "This is not a connection link.",
            "Paste the whole link. It starts with canaveral://connect.",
        ),
        LinkError::NewerVersion => w(
            "A newer version of Canaveral made this link.",
            "Update the Console, then paste the link again.",
        ),
        LinkError::Damaged => w(
            "A part of this link is missing or damaged.",
            "Copy the whole link again, or ask for a new one.",
        ),
        LinkError::Expired => w(
            "This link no longer works.",
            "Ask for a new one. If the link is recent, check the clock of this computer.",
        ),
        LinkError::UnusableAddress => w(
            "The link has an address that cannot be used.",
            "Ask for a link with an https address that other computers can reach.",
        ),
        LinkError::InvalidValidity => w("The link would work too long.", "Choose at most 30 days."),
        LinkError::Certificate(problem) => certificate(problem),
        LinkError::NotCanaveral => w(
            "Something answers at this address, but it is not a Canaveral cluster.",
            "Ask the cluster's admin for a new link.",
        ),
        LinkError::Unreachable => w(
            "No address in the link answers.",
            "Check that this computer is on a network that can reach the cluster, and that the cluster is running.",
        ),
    }
}

/// The text for an address or certificate the SDK refused.
pub fn config(error: ConfigError) -> Wording {
    match error {
        ConfigError::InvalidOrigin => w(
            "The installation's address cannot be used.",
            "Use an https address, or an http address on this computer, without a path.",
        ),
        ConfigError::InvalidCaCertificate => w(
            "The certificate authority file is not a certificate.",
            "Check the file that CANAVERAL_CORE_CA_CERT names.",
        ),
        ConfigError::Unavailable => w(
            "The Console could not set up a secure connection.",
            "This is a fault in the Console. Report it with what you were doing.",
        ),
    }
}

/// The text for a session file that could not be used. `None` when there is
/// simply no session, which is not a problem.
#[cfg(not(target_arch = "wasm32"))]
pub fn store(error: StoreError) -> Option<Wording> {
    Some(match error {
        StoreError::NotSignedIn | StoreError::WrongOrigin => return None,
        StoreError::UnreadableSession => w(
            "The saved session cannot be read, or other users can read it.",
            "Sign in again with the canaveral command. It writes a file that only you can read.",
        ),
        StoreError::InvalidSession => w(
            "The saved session is damaged.",
            "Sign in again with the canaveral command.",
        ),
        StoreError::NoHome => w(
            "The Console cannot find your home folder.",
            "Start it from your own account, with HOME set.",
        ),
        StoreError::UnreadableCaCertificate => w(
            "The certificate authority file cannot be read.",
            "Check the file that CANAVERAL_CORE_CA_CERT names.",
        ),
        StoreError::UnsafeDirectory => w(
            "Another user can change the folder that holds the saved session.",
            "Make the folder yours alone, then sign in again with the canaveral command.",
        ),
        StoreError::Busy => w(
            "Another program is changing the saved session.",
            "Wait a moment and try again.",
        ),
        StoreError::InvalidProfileName => w(
            "The profile name is not valid.",
            "Use 1 to 64 lowercase letters, digits, hyphens or underscores, starting with a letter or a digit.",
        ),
        StoreError::UnreadableProfile => w(
            "The saved profile cannot be read or is damaged.",
            "Sign in again with the canaveral command.",
        ),
        StoreError::UnwritableSession | StoreError::UnremovableSession => w(
            "The Console could not save the session.",
            "Check that you can write to your home folder, then try again.",
        ),
        StoreError::UnwritableProfile => w(
            "The Console could not save the profile.",
            "Check that you can write to your home folder, then try again.",
        ),
        StoreError::InvalidClusterName => w(
            "The name cannot be used.",
            "Enter a name of 1 to 64 characters.",
        ),
        StoreError::ClusterNameTaken => w(
            "Another saved cluster has this name.",
            "If you expected to find that one, check the link with the cluster's admin. If they are two clusters, give this one another name.",
        ),
        StoreError::ClusterChanged => w(
            "The link gives a saved cluster another address or certificate.",
            "If you did not expect that, ask the cluster's admin before you go on.",
        ),
        // Only reading a credential file reports this, which the Console does not do.
        StoreError::UnreadableCredential => w(
            "The Console could not use its saved session.",
            "Sign in again with the canaveral command.",
        ),
    })
}

/// The text for a refusal of the API.
pub fn code(code: &ErrorCode) -> Wording {
    known(code).unwrap_or_else(|| Wording {
        field: None,
        what: format!("The installation refused the request ({code}).").into(),
        then: "The Console does not know this refusal yet. Check that it is up to date.".into(),
    })
}

/// The wording of every code that this version of the SDK knows. A code
/// without wording fails a test, so none ships without it.
fn known(code: &ErrorCode) -> Option<Wording> {
    use ErrorCode::*;
    Some(match code {
        // Signing in and permissions.
        Unauthenticated => w("Your session has ended.", "Sign in again."),
        InvalidCredentials => w(
            "The installation did not accept these credentials.",
            "Check them, or sign in again.",
        ),
        Forbidden => w(
            "Your account may not do this.",
            "Ask an owner of the organisation or the operator for access.",
        ),
        OriginRejected => w(
            "The installation refused a request from this address.",
            "Use the address the installation is configured with.",
        ),
        NotFound => w(
            "This no longer exists, or your account cannot see it.",
            "Go back and load the list again.",
        ),
        // Requests that the Console should not send.
        InvalidRequest => w(
            "The installation refused the request as invalid.",
            "Check what you entered. If it looks right, report it with what you were doing.",
        ),
        MethodNotAllowed | UnsupportedMediaType | UpgradeRequired | PreconditionRequired => w(
            "The installation refused how the Console sent this request.",
            "Check that the Console and the installation are up to date.",
        ),
        PayloadTooLarge => w(
            "The request is larger than the installation accepts.",
            "Send less at once.",
        ),
        OperationConflict => w(
            "This change was already used for a different request.",
            "Start the change again.",
        ),
        // Edits and lists.
        VersionConflict => w(
            "Someone changed this while you were editing it.",
            "Load it again, then make your change on the new version.",
        ),
        AlreadyExists => w(
            "This already exists.",
            "Use another name or open the existing one.",
        ),
        ParentNotEmpty => w(
            "This still contains other things.",
            "Remove what it contains first.",
        ),
        LastAdmin => LAST_PROJECT_ADMIN,
        LastOperator => w(
            "An installation needs at least one operator.",
            "Invite another operator first.",
        ),
        LastOwner => w(
            "An organisation needs at least one owner.",
            "Make someone else an owner first.",
        ),
        AppLimit => w(
            "This project already shows as many apps as it can.",
            "Stop showing another app first.",
        ),
        AppTargetInvalid => w(
            "The app cannot open that.",
            "Choose a port of this service, or a public address that leads to it.",
        ),
        MembershipFanoutExceeded => w(
            "Your name appears in too many places to change at once.",
            ASK_OPERATOR,
        ),
        FirstOwnerSetupComplete => w(
            "This organisation already has its first owner.",
            "Ask an owner for an invitation instead.",
        ),
        CursorExpired => w(
            "The list changed too much since it was loaded.",
            "Load the list again.",
        ),
        // Busy and unavailable.
        RequestTimeout => w("The installation took too long to answer.", TRY_AGAIN),
        RateLimited => w("Too many requests were sent in a short time.", TRY_AGAIN),
        ReceiptQuotaExceeded => w(
            "Your account has made too many changes in a short time.",
            TRY_AGAIN,
        ),
        Internal => w("The installation ran into a fault.", ASK_OPERATOR),
        Unavailable => w(
            "The installation cannot store changes right now.",
            TRY_AGAIN,
        ),
        ServiceClockUnavailable | EphemeralClockUnavailable => {
            w("The installation's clock is not settled yet.", TRY_AGAIN)
        }
        // The control nodes.
        ControlQuorumUnavailable => w(
            "Too few control nodes are reachable to make changes.",
            "Wait for the control nodes to come back, or ask the operator.",
        ),
        ControlLeaderRequired | VoterRequired | ControlLeaderAddressUnavailable => w(
            "This node cannot take the request: another control node leads the installation.",
            "Connect to the leading control node, or try again in a moment.",
        ),
        RenewalLeaderOff => w(
            "The leading control node has ordinary renewal turned off.",
            "Enable ordinary renewal on that node or transfer control to an enabled voter.",
        ),
        RenewalVoterModeUnknown => w(
            "The installation could not check a control voter's renewal setting.",
            "Upgrade that voter if it runs an older release. Make sure it is online, then retry the voter change.",
        ),
        RenewalPromisesDraining => w(
            "Existing renewal promises still protect running work.",
            "Wait for the promises to expire, then try the voter change again.",
        ),
        LossRetentionFull => w(
            "The installation is holding too much unconfirmed state to accept changes.",
            ASK_OPERATOR,
        ),
        MeshFenceCapacity => w(
            "The installation has reached a limit for mesh fencing records.",
            "Check the control node logs and report the capacity error to the Canaveral maintainers.",
        ),
        ControlMembershipRequired => w(
            "Control authority changes only through the control membership.",
            "Change the control membership instead.",
        ),
        ControlCheckpointRequired => w(
            "This change needs an archived control checkpoint first.",
            "Archive the checkpoint, then apply the change.",
        ),
        ControlLeafKeyInactive => w(
            "The replacement control key is not active yet.",
            "Activate the key, then try again.",
        ),
        LastControlNode => w(
            "An installation needs at least one control node.",
            "Make another node a control node first.",
        ),
        CertificateChangeForbidden => w(
            "Only a control node can change certificates.",
            "Make the change on a control node.",
        ),
        RecoveryKeySignatureInvalid => w(
            "The recovery key signature does not match the registered recovery key.",
            "Sign again with the installation recovery key.",
        ),
        RecoveryKeyNonceUsed => w(
            "This recovery key request was already used.",
            "Create a new request and sign it again.",
        ),
        UntrustedCertificateIssuer => w(
            "The certificate comes from a control node the installation does not trust.",
            ASK_OPERATOR,
        ),
        EnrolmentUnavailable => w(
            "No node offers enrolment right now.",
            "Check that a control node is running and reachable.",
        ),
        // Nodes.
        NodeIdentityInUse => w(
            "Another node already uses this identity.",
            "Give this node an identity of its own.",
        ),
        StaleIncarnation => w(
            "The node restarted while this was being changed.",
            "Load the node again, then try again.",
        ),
        NodeNotActive => w(
            "The node is not active.",
            "Wait until it is active, or choose another node.",
        ),
        NodeDraining => w("The node is being emptied.", "Choose another node."),
        NodeFenced => w(
            "The node is cut off from the cluster until it is confirmed safe.",
            "Choose another node, or ask the operator to recover it.",
        ),
        NoRole => w(
            "The node does not have the role this needs.",
            "Give the node the role, or choose another node.",
        ),
        RoleHasReservations => w(
            "Work still runs in this role on the node.",
            "Move or stop that work first.",
        ),
        NodeHasReservations => w(
            "Work still runs on the node.",
            "Move or stop that work first.",
        ),
        NodeHasDirectReservations => w(
            "Containers still run on the node outside an organisation's virtual machine.",
            "Move or stop those containers first.",
        ),
        ReservationLimitExceeded => w(
            "The node holds as many reservations as it can.",
            "Choose another node, or free a reservation.",
        ),
        AssignmentAlreadyReserved => w(
            "This is already reserved on another node.",
            "Release it there first.",
        ),
        // Placement and capacity.
        ArchitectureMismatch => w(
            "The node has another processor architecture.",
            "Choose a node with the architecture this needs.",
        ),
        PlatformMismatch => w(
            "The node's platform cannot run this.",
            "Choose a node with a platform that can.",
        ),
        NodeAffinityMismatch => w(
            "The node does not match where this must run.",
            "Choose a matching node, or change the requirement.",
        ),
        NodeExcluded => w(
            "The node is excluded from placement.",
            "Choose another node.",
        ),
        NodeTenancyMismatch => w(
            "The node does not serve this organisation or this kind of work.",
            "Choose another node, or change what the node serves.",
        ),
        NoEligibleNode => w(
            "No node can take this right now.",
            "Free capacity, add a node, or ask for less.",
        ),
        InsufficientCpu => w(
            "There is not enough processor capacity.",
            "Ask for less, or free capacity first.",
        ),
        InsufficientMemory => w(
            "There is not enough memory.",
            "Ask for less, or free capacity first.",
        ),
        InsufficientDisk => w(
            "There is not enough disk space.",
            "Ask for less, or free capacity first.",
        ),
        InsufficientGpuMemory => w(
            "There is not enough graphics memory.",
            "Ask for less, or free capacity first.",
        ),
        NodeOverCommitted => w(
            "The node already uses more than its capacity or budgets allow.",
            "Free capacity on the node, or raise its budgets.",
        ),
        MacosGuestLimit => w(
            "This Mac already runs two macOS machines, which is the most it may.",
            "Choose another Mac, or stop one of its macOS machines.",
        ),
        PreemptionRequired => w(
            "Placing this would mean stopping short-lived machines.",
            "Wait for them to end, or choose another node.",
        ),
        InsufficientFailoverReserve => w(
            "Too little capacity is kept free for a node failure.",
            "Free capacity, or lower what is kept in reserve.",
        ),
        FailoverReserveOccupied => w(
            "This would use the capacity kept free for a node failure.",
            "Free capacity elsewhere, or lower the reserve.",
        ),
        InvalidFailoverReserve => w(
            "The failover reserve is larger than the budget for short-lived machines.",
            "Lower the reserve, or raise that budget.",
        ),
        BudgetCpuExceeded => w(
            "The budgets ask for more processor capacity than the node has.",
            "Lower the budgets.",
        ),
        BudgetMemoryExceeded => w(
            "The budgets ask for more memory than the node has.",
            "Lower the budgets.",
        ),
        BudgetDiskExceeded => w(
            "The budgets ask for more disk space than the node has.",
            "Lower the budgets.",
        ),
        BudgetGpuMemoryExceeded => w(
            "The budgets ask for more graphics memory than the node has.",
            "Lower the budgets.",
        ),
        // Permanent resources.
        PermanentQuota => w(
            "This would go over the organisation's limit for permanent resources.",
            "Ask for less, or ask an owner to raise the limit.",
        ),
        PermanentBusy => w(
            "Earlier work on this resource has not finished.",
            "Wait for it to finish, then try again.",
        ),
        PermanentManagementConflict => w(
            "Who manages this resource is not settled.",
            "Settle its management first.",
        ),
        ServiceVersionNotKept => w(
            "This earlier version of the service is no longer kept.",
            "Choose another version.",
        ),
        StackHistoryFull => w(
            "Every recorded stack in this project is still in use.",
            "Remove an app before installing another stack in the project.",
        ),
        VolumeSwapUnsupported => w(
            "A release cannot swap volume writers between services.",
            "Move the volumes in separate releases.",
        ),
        ReleaseNoProgress => w(
            "The release made no progress for ten minutes.",
            "Check service placement and logs before trying the release again.",
        ),
        ReleaseNoRoom => w(
            "No node had room for an extra service copy.",
            "Free room on a node and try the release again.",
        ),
        ServiceReleaseRequiresStop => w(
            "This release needs to stop or remove services.",
            "Review the affected services and confirm the release.",
        ),
        ReleaseServiceUnready => w(
            "A service in this release did not become ready in time.",
            "Check the service's health check and logs before trying again.",
        ),
        ServiceVersionVolumeMissing => w(
            "A volume that this version uses no longer exists.",
            "Choose another version, or change the settings yourself.",
        ),
        PermanentReportAuthority | PermanentReportStale | PermanentPlacementStale => w(
            "The resource moved or changed while this was sent.",
            "Load it again, then try again.",
        ),
        // Images.
        ImageNameInvalid => w(
            "This is not the name of an image.",
            "Check it. It looks like nginx:1.29 or ghcr.io/acme/app:v2.",
        ),
        ImageNotFound => w(
            "The registry has no image with this name.",
            "Check the name and the part after the colon.",
        ),
        ImageAccessDenied => w(
            "This image does not exist, or needs a login.",
            "Check the name. Canaveral only runs public images for now.",
        ),
        ImageUnsupported => w(
            "This image has no version that Canaveral can run.",
            "Choose an image for Linux on x86_64 or aarch64.",
        ),
        ImageRegistryUnavailable => w("The image's registry did not answer.", TRY_AGAIN),
        // Models.
        ModelInUse => w(
            "A node still uses this model.",
            "Stop what uses it there, then try again.",
        ),
        ModelRemoving => w(
            "This model is being removed.",
            "Wait until it is gone, then add it again.",
        ),
        ModelUnresolved => w(
            "This installation does not have the model that the service names.",
            "Add the model first, or choose another one.",
        ),
        ModelNotFound => w(
            "The publisher does not offer this model and revision.",
            "Check the name, including its capitals, and the full commit.",
        ),
        ModelPublisherUnavailable => w(
            "The model publisher did not give a usable answer.",
            TRY_AGAIN,
        ),
        // Volumes.
        VolumeSizeInvalid => w("This is not a valid volume size.", "Choose another size."),
        VolumeNameTaken => w(
            "Another volume in this project has this name.",
            "Choose another name.",
        ),
        VolumeShrink => w(
            "A volume cannot be made smaller.",
            "Choose a size at least as large as now.",
        ),
        VolumeTopologyUnsupported => w(
            "The volume's placement is not supported here.",
            "Choose another placement for the volume.",
        ),
        VolumeQuota => w(
            "This would go over the project's volume limit.",
            "Make it smaller, or ask an owner to raise the limit.",
        ),
        VolumeContribution => w(
            "The node cannot give this much space to volumes.",
            "Choose another node, or make it smaller.",
        ),
        VolumeReferenced => w(
            "A workload still uses this volume.",
            "Remove it from the workload first.",
        ),
        VolumeNotReady => w("A volume this needs is not ready yet.", TRY_AGAIN),
        VolumeWriterBusy => w(
            "Another workload is writing to this volume.",
            "Stop that workload first.",
        ),
        VolumeDetachHeld => w(
            "It is not yet confirmed that the volume was released.",
            "Wait for the confirmation, or clear the hold if the node is gone.",
        ),
        VolumeMoving => w(
            "The volume has a second copy because of a move.",
            "Wait for the move to end, cancel it, or remove the previous copy.",
        ),
        VolumeMoveRefused => w(
            "The volume cannot move to this node now.",
            "Read the reason in the preview of the move, or choose another node.",
        ),
        VolumeMoveFinished => w(
            "The volume is already on its new node.",
            "Start a new move to bring it back.",
        ),
        VolumeSnapshotInProgress => w(
            "A snapshot of the volume is being made.",
            "Wait until it is ready, then try again.",
        ),
        VolumeSnapshotNotReady => w(
            "The snapshot is not complete.",
            "Choose a snapshot that is ready.",
        ),
        VolumeSnapshotInUse => w(
            "Volumes are still being filled from this snapshot.",
            "Wait until they are ready, then try again.",
        ),
        VolumeSnapshotUnsupported => w(
            "The volume's node cannot make snapshots.",
            "Update Canaveral on that node first.",
        ),
        VolumeReportStale | VolumeReportAuthority => w(
            "The volume changed while this was sent.",
            "Load it again, then try again.",
        ),
        // Short-lived machines.
        EphemeralIntentConflict => w(
            "This request was already used for something different.",
            "Start a new request.",
        ),
        EphemeralTransition => w(
            "The request or lease cannot change this way from its current state.",
            "Load it again to see its state.",
        ),
        EphemeralPauseUnsupported => w(
            "This kind of machine cannot be paused.",
            "Release it when you no longer need it.",
        ),
        EphemeralPausedDiskFull => w(
            "The paused machines there already use all the disk space they may use.",
            "Release a paused machine on that node first.",
        ),
        EphemeralQuota => w(
            "This would go over the limit for short-lived machines.",
            "Release one, or ask an owner to raise the limit.",
        ),
        PriorityLevelNotAllowed => w(
            "This project may not choose that priority level.",
            "Choose a lower level, or ask an operator to raise the project's highest level.",
        ),
        EphemeralPolicyDenied => w(
            "This request is outside the policy for short-lived machines.",
            "Change the request, or ask an owner to change the policy.",
        ),
        EphemeralUnsatisfiable => w(
            "No node in the installation could ever fit this request.",
            "Ask for less, or add a node that can.",
        ),
        EphemeralAdmissionChanged => w("The queue changed while this was sent.", TRY_AGAIN),
        LeaseKeyClaimRaced => w(
            "Another request claimed the lease key at the same time.",
            TRY_AGAIN,
        ),
        LeaseKeyAlreadyIssued => w(
            "The key for this lease was already issued, and it is issued only once.",
            "Use the key you received, or start a new request.",
        ),
        // Reaching into a machine.
        CapabilityNotFound => w(
            "The machine has nothing by that name.",
            "Check the name or path.",
        ),
        CapabilityUnsupported => w(
            "The machine cannot do this.",
            "Use a machine that offers it.",
        ),
        CapabilityUnavailable | CapabilityChannelLost => {
            w("The connection to the machine is not available.", TRY_AGAIN)
        }
        CapabilityRemote => w(
            "The machine runs on another node.",
            "Connect through the node that runs it.",
        ),
        CapabilityBusy => w("The machine is handling as much as it can.", TRY_AGAIN),
        CapabilityLeaseEnded => w(
            "The lease on the machine has ended.",
            "Start a new request for a machine.",
        ),
        CapabilityPublishUncertain => w(
            "It is not certain that the upload was saved.",
            "Check the file on the machine, and upload it again if needed.",
        ),
        InvalidPath => w("The path is not valid on the machine.", "Check the path."),
        PermissionDenied => w(
            "The machine does not allow this.",
            "Check the permissions on the machine.",
        ),
        Conflict => w(
            "Something on the machine changed at the same time.",
            "Check the machine, then try again.",
        ),
        LimitExceeded => w("This is over a limit of the machine.", "Ask for less."),
        DisplaySizeExceeded => w(
            "The machine's screen is larger than the Console can show.",
            "Lower the machine's screen resolution.",
        ),
        IntegrityMismatch => w(
            "A file arrived different from how it was sent.",
            "Send it again.",
        ),
        Cancelled => w(
            "The operation on the machine was cancelled.",
            "Start it again if you still need it.",
        ),
        DeadlineExceeded => w(
            "The machine did not finish in time.",
            "Try again, or allow more time.",
        ),
        Io => w(
            "The machine could not read or write.",
            "Check the machine's disk, then try again.",
        ),
        SshHostKeyChanged => w(
            "The machine's SSH key changed since the last connection.",
            "Make sure it is the same machine before you connect again.",
        ),
        // Publishing ports.
        IngressRefreshRateTooLow => w(
            "The publication is refreshed too rarely.",
            "Refresh it at least four times every five seconds on each node.",
        ),
        IngressAlreadyPublished => w(
            "This route is already published.",
            "Change or withdraw the publication instead.",
        ),
        IngressInvalid => w("The publication is not valid.", "Check its settings."),
        IngressWildcardAddress
        | IngressLoopbackAddress
        | IngressMeshAddress
        | IngressProjectAddress
        | IngressAddressDenied => w(
            "A port cannot be published on that address.",
            "Choose another listener address.",
        ),
        IngressPortNotDelegated => w(
            "The project may not use this port.",
            "Choose a port the project was given, or ask the operator.",
        ),
        IngressPortTaken => w(
            "Something else already uses this port.",
            "Choose another port.",
        ),
        IngressRouteLimit => w(
            "The project publishes as many routes as it may.",
            "Withdraw one first, or ask for a higher limit.",
        ),
        IngressListenerLimit => w(
            "The node has as many listeners as it may.",
            "Choose another node, or withdraw a listener.",
        ),
        IngressAttachmentUnavailable | IngressPlatformUnavailable | IngressNodeUnavailable => w(
            "The node that publishes ports cannot take this now.",
            TRY_AGAIN,
        ),
        IngressWithdrawalPending => w(
            "It is not yet confirmed that the earlier listener was removed.",
            "Wait for the confirmation, then try again.",
        ),
        IngressClaimStale => w(
            "The publication changed while this was sent.",
            "Load it again, then try again.",
        ),
        // Project networks.
        HostProjectNetworkLimit => w(
            "The node is on as many project networks as it can be.",
            "Choose another node.",
        ),
        ProjectHostAddressesExhausted | ProjectHostSlicesExhausted => w(
            "The project's network has no free addresses here.",
            "Free addresses in the project, or choose another node.",
        ),
        ProjectNetworkPoolExhausted => w(
            "The installation has no free project networks.",
            ASK_OPERATOR,
        ),
        ProjectNetworkCleanupPending => w(
            "An earlier project network is still being removed.",
            TRY_AGAIN,
        ),
        // Hostnames.
        HostnameInvalid => w(
            "The hostname or listener setting is not valid.",
            "Check what you entered.",
        ),
        HostnameReserved => w(
            "That hostname is reserved.",
            "Use a hostname of your own domain.",
        ),
        HostnameVerificationLimited => w(
            "Hostnames were checked too often in a short time.",
            TRY_AGAIN,
        ),
        HostnameAlreadyClaimed => w(
            "This route or project already claims that hostname.",
            "Use the existing claim.",
        ),
        HostnameUnavailable => w("That hostname is not available.", "Use another hostname."),
        TunnelHostnameNotDelegated => w(
            "The project has not been given this hostname.",
            "Choose a hostname the project was given, or ask the installation operator.",
        ),
        TunnelDelegationConflict => w(
            "Another project publishes this hostname or holds its exact delegation.",
            "Wait for that project to release the hostname, or choose another name.",
        ),
        TunnelOrganisationInactive => w(
            "The project's organisation is inactive.",
            "Ask an installation operator to reactivate the organisation.",
        ),
        TunnelNoEligibleNode => w(
            "No eligible Linux ingress node can serve this organisation.",
            "Ask an installation operator to make an ingress node available to the organisation.",
        ),
        TunnelConnectorConflict => w(
            "The connector nodes cannot serve this project alongside the published hostnames.",
            "Ask an installation operator to make the connector nodes eligible for all affected projects.",
        ),
        TunnelProviderConfigurationInvalid => w(
            "The tunnel provider account or zone could not be verified.",
            "Check the account and zone for the provider key.",
        ),
        TunnelProviderInUse => w(
            "The tunnel provider still has hostnames or cleanup in progress.",
            "Withdraw any remaining hostnames and wait for cleanup to finish.",
        ),
        TunnelProviderKeyDenied => w(
            "The tunnel provider rejected this key.",
            "Use an active key with tunnel edit, DNS edit, and zone read access.",
        ),
        TunnelProviderMissing => w(
            "The installation has no tunnel provider configured.",
            "Ask the installation operator to configure a tunnel provider.",
        ),
        TunnelScopeChanged => w(
            "The replacement key is for a different provider account or zone.",
            "Use a key for the account and zone already configured.",
        ),
        HostnameProofStale => w(
            "The DNS proof for this hostname is out of date.",
            "Check the DNS record, then verify the hostname again.",
        ),
        HostnameLimit => w(
            "The project has as many hostnames as it may.",
            "Remove one first, or ask for a higher limit.",
        ),
        HostnameConnectionLimit => w(
            "The hostname allows more connections than the project or node may have.",
            "Lower its connection limit.",
        ),
        HostnameProjectOrderLimit | HostnameInstallationOrderLimit => w(
            "Too many certificates are being ordered at once.",
            "Wait for current orders to finish.",
        ),
        HostnameOrderNotDue => w(
            "The certificate does not need renewing yet.",
            "Nothing needs to be done now.",
        ),
        HostnameOrderTransition | HostnameOrderPending => w(
            "An earlier certificate order has not finished.",
            "Wait for it to finish, then try again.",
        ),
        HostnameWrappingKeyUnavailable => w(
            "The key that protects certificates is not available.",
            ASK_OPERATOR,
        ),
        SystemImageQuota => w(
            "The project has as many system images of its own as it may.",
            "Remove one that no virtual machine uses.",
        ),
        SystemImageInUse => w(
            "A virtual machine still uses this system image.",
            "Remove that virtual machine first.",
        ),
        SecretQuota => w(
            "The project has as many secrets as it may.",
            "Delete one that no service uses.",
        ),
        SecretInUse => w(
            "A service still uses this secret.",
            "Remove it from the service first.",
        ),
        SecretUnresolved => w(
            "The service names a secret that this project does not have.",
            "Choose a secret of this project.",
        ),
        SecretsSingleControl => w(
            "Too few control nodes answered. Most of them must have the key for secrets first.",
            ASK_OPERATOR,
        ),
        SecretsKeyUnavailable => w(
            "A control node does not have the key that protects secrets.",
            ASK_OPERATOR,
        ),
        SecretsKeyChanging => w(
            "The installation is replacing the key that protects project secrets.",
            "Check the replacement status and try again.",
        ),
        SharedWebListenerRequired => w(
            "The node needs a shared web listener for this.",
            "Reserve a shared web listener on the node first.",
        ),
        SharedWebListenerInUse => w(
            "Hostnames still use this shared web listener.",
            "Move or remove them first.",
        ),
        HostnameAddressSourceUnconfirmed => w(
            "The source node may still serve this address.",
            "Remove the source node first.",
        ),
        HostnameAddressSourceMismatch => w(
            "The source needs the hostname and a reservation for this single address on ports 80 and 443.",
            "If the reservation changed, withdraw the hostname, then claim it on the replacement.",
        ),
        HostnameAddressTargetUnavailable => w(
            "The replacement cannot serve this address for this organisation.",
            "Choose an active Linux ingress node that accepts this organisation and can reserve ports 80 and 443 for this address.",
        ),
        HostnameAddressTunnel => w(
            "A tunnel hostname has no host address to move.",
            "Manage the hostname through its tunnel.",
        ),
        HostnameAddressInUse => w(
            "A third node already holds or uses this address.",
            "Check where this address is configured and which routes use it.",
        ),
        // Settings.
        SettingUnknown => w(
            "The installation does not know this setting.",
            "Load the settings again. If it is still there, check that the Console and the installation are up to date.",
        ),
        SettingLevel => w(
            "This setting cannot be changed here.",
            "Change it for the whole cluster instead.",
        ),
        SettingType => w(
            "This is not the kind of value that the setting takes.",
            "Read what is allowed, then enter it again.",
        ),
        SettingOutOfRange => w(
            "The value is outside what the setting allows.",
            "Read what is allowed, then enter a value within it.",
        ),
        SettingOutsideLimits => w(
            "The value is outside what the cluster allows here.",
            "Choose a value within the limits, or ask the operator to change them.",
        ),
        // Connecting to a service from this computer.
        ClientDeviceRequired => w(
            "This connection requires a client device.",
            "Update the Console and try again.",
        ),
        ClientDeviceLimit => w(
            "This account has reached its client device limit.",
            "Remove a device first.",
        ),
        ClientDeviceSignIn => w(
            "This device needs a fresh sign-in.",
            "Sign in again before connecting.",
        ),
        ClientDeviceRevoked => w(
            "This device can no longer connect.",
            "Sign in again to enrol this device.",
        ),
        ClientHistoryUnavailable => w(
            "The control node cannot record this connection.",
            "Try again or ask an operator to check the connection journal.",
        ),
        ClientPortClosed => w(
            "This port is not open to computers outside the cluster.",
            "Ask an admin of the project to open it in the service's ports.",
        ),
        ClientNoHealthyCopy => w(
            "No copy of the service is ready.",
            "Look at the service to see why, or try again when it runs.",
        ),
        ClientHostUnreachable => w(
            "The machine that runs the service did not answer.",
            TRY_AGAIN,
        ),
        ClientCopyLost => w("The connection to the service was lost.", TRY_AGAIN),
        ClientConnectionRefused => w(
            "The service did not accept the connection.",
            "Check that it listens on this port.",
        ),
        ClientConnectionLimit => w(
            "Too many connections to services are open.",
            "Close some that you no longer need, or try again in a moment.",
        ),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sentences(wording: &Wording) {
        for text in [&wording.what, &wording.then] {
            assert!(
                text.ends_with('.') && text.chars().next().unwrap().is_uppercase(),
                "{wording:?}"
            );
        }
    }

    /// One case per code that the SDK knows. A new code fails here until it
    /// has words of its own.
    #[test]
    fn every_known_code_has_wording() {
        let missing: Vec<_> = ErrorCode::KNOWN
            .iter()
            .filter(|code| known(code).is_none())
            .map(ErrorCode::as_str)
            .collect();
        assert_eq!(missing, Vec::<&str>::new(), "codes without wording");
        for code in ErrorCode::KNOWN {
            sentences(&code_text(code));
        }
    }

    fn code_text(error: &ErrorCode) -> Wording {
        code(error)
    }

    #[test]
    fn an_unknown_code_is_named_and_still_readable() {
        let wording = code(&ErrorCode::from("future_refusal"));
        assert!(wording.what.contains("future_refusal"));
        sentences(&wording);
    }

    #[test]
    fn store_and_address_problems_have_wording() {
        for error in [
            ConfigError::InvalidOrigin,
            ConfigError::InvalidCaCertificate,
            ConfigError::Unavailable,
        ] {
            sentences(&config(error));
        }
        assert_eq!(store(StoreError::NotSignedIn), None);
        assert_eq!(store(StoreError::WrongOrigin), None);
        for error in [
            StoreError::UnreadableSession,
            StoreError::InvalidSession,
            StoreError::NoHome,
            StoreError::UnreadableCaCertificate,
            StoreError::UnwritableSession,
            StoreError::UnremovableSession,
            StoreError::UnreadableCredential,
            StoreError::UnsafeDirectory,
            StoreError::Busy,
            StoreError::InvalidProfileName,
            StoreError::UnreadableProfile,
            StoreError::UnwritableProfile,
            StoreError::InvalidClusterName,
            StoreError::ClusterNameTaken,
            StoreError::ClusterChanged,
        ] {
            sentences(&store(error).unwrap());
        }
        for wording in [
            certificate(CertificateProblem::Untrusted),
            certificate(CertificateProblem::OtherAddress),
            certificate(CertificateProblem::OutOfDate),
            link(LinkError::NotALink),
            link(LinkError::NewerVersion),
            link(LinkError::Damaged),
            link(LinkError::Expired),
            link(LinkError::UnusableAddress),
            link(LinkError::InvalidValidity),
            link(LinkError::NotCanaveral),
            link(LinkError::Unreachable),
            LINK_LOCAL_ADDRESS,
            LINK_NEEDS_OPERATOR,
            SESSION_FILE_AND_PROFILE,
            ACCOUNT_ID_INVALID,
            DISPLAY_NAME_MISSING,
            PASSWORD_MISSING,
            PASSWORDS_DIFFER,
            PROFILE_EXISTS,
            PROFILE_CA_UNREADABLE,
            PROFILE_CA_INVALID,
            PROFILE_BUSY,
            NOT_SIGNED_IN,
            NOT_LOADED,
            NAME_MISSING,
            INVITATION_REFUSED,
            CHANGED_MEANWHILE,
            SERVICE_MOVED,
            IMAGE_MISSING,
            IMAGE_RENAMED,
            SERVICE_NAME_INVALID,
            CPUS_INVALID,
            MEMORY_INVALID,
            COMMAND_INVALID,
            COMMAND_MISSING,
            VARIABLES_TOO_LARGE,
            variable_name(""),
            variable_name("A B"),
            variable_twice("A"),
            variable_value("A"),
            CHANGE_UNCERTAIN,
            SERVICE_MAY_EXIST,
            PLANNED_MAY_EXIST,
            NO_MACHINE_FITS,
            PORT_NOT_ADDED,
            IMAGE_BLOCKED,
            IMAGE_NOT_LOOKED_UP,
            CHOICE_MISSING,
            CREDENTIAL_UNAVAILABLE,
            PROJECT_NOT_EMPTY,
            LAST_OWNER,
            setup_uncertain("0b7d6c1e-3f2a-4c5d-8e9f-a0b1c2d3e4f5"),
        ] {
            sentences(&wording);
        }
    }
}

#[cfg(test)]
mod other_failures {
    use canaveral_sdk::InvalidResponseError;

    use super::*;

    #[test]
    fn failures_without_a_code_have_wording() {
        for error in [
            Error::InvalidResponse(InvalidResponseError {
                status: 502,
                retry_after: None,
            }),
            Error::ResponseTooLarge { limit: 1 },
            Error::IntegrityMismatch,
            Error::Closed { code: None },
            Error::InvalidRequest { reason: "test" },
        ] {
            let wording = describe(&error);
            assert!(wording.what.ends_with('.') && wording.then.ends_with('.'));
        }
    }

    fn refused(status: u16, code: ErrorCode, retry_after: &str) -> Error {
        Error::Api(Box::new(canaveral_sdk::ApiError {
            status,
            problem: canaveral_sdk::Problem {
                code,
                title: None,
                field: None,
                detail: None,
            },
            retry_after: Some(retry_after.into()),
            version: None,
            leader: None,
        }))
    }

    #[test]
    fn a_rate_limit_says_how_long_to_wait() {
        let wording = describe(&refused(429, ErrorCode::RateLimited, "30"));
        assert_eq!(wording.then, "Try again in 30 seconds.");
        let wording = describe(&refused(429, ErrorCode::RateLimited, "1"));
        assert_eq!(wording.then, "Try again in a second.");
    }

    #[test]
    fn other_refusals_keep_their_advice_with_retry_after() {
        for (status, code) in [
            (503, ErrorCode::Unavailable),
            (503, ErrorCode::ControlLeaderRequired),
            (503, ErrorCode::ControlQuorumUnavailable),
        ] {
            let wording = describe(&refused(status, code.clone(), "5"));
            assert_eq!(wording, super::code(&code), "{code}");
        }
    }
}
