//! The only module that reaches the API, and the only one that names the SDK's
//! client, calls, credentials and session file. Everything else asks this
//! module, and gets plain data and [`canaveral_sdk::Error`] back.

#[path = "../dashboard/api/apps.rs"]
mod apps;
#[cfg(target_arch = "wasm32")]
#[path = "../access/api/browser.rs"]
mod browser;
mod changes;
#[path = "../update/api/compatibility.rs"]
mod compatibility;
#[path = "../storage/api/databases.rs"]
mod databases;
pub(crate) mod displayed;
#[path = "../compute/api/ephemeral.rs"]
mod ephemeral;
pub(crate) mod followers;
#[path = "../compute/api/images.rs"]
mod images;
#[path = "../networking/api/ingress.rs"]
mod ingress;
#[path = "../access/api/links.rs"]
#[cfg(not(target_arch = "wasm32"))]
mod links;
pub mod live;
#[cfg_attr(not(target_arch = "wasm32"), path = "../networking/api/local_ports.rs")]
#[cfg_attr(target_arch = "wasm32", path = "../networking/api/local_ports_web.rs")]
mod local_ports;
#[path = "../cluster/api/map.rs"]
mod map;
mod mutations;
#[path = "../cluster/api/nodes.rs"]
mod nodes;
#[path = "../project_canvas/api/outlines.rs"]
mod outlines;
mod pacing;
#[path = "../compute/api/permanent.rs"]
mod permanent;
#[path = "../access/api/places.rs"]
mod places;
#[path = "../access/api/profiles.rs"]
#[cfg(not(target_arch = "wasm32"))]
mod profiles;
#[path = "../project_canvas/api/write.rs"]
mod project_canvas;
mod revisions;
#[path = "../storage/api/secrets.rs"]
mod secrets;
pub(crate) mod service_logs;
mod shared_reads;
#[path = "../access/api/sign_in.rs"]
#[cfg(not(target_arch = "wasm32"))]
mod sign_in;
#[path = "../compute/api/simulator_screen.rs"]
#[cfg(not(target_arch = "wasm32"))]
mod simulator_screen;
#[path = "../storage/api/volumes.rs"]
mod volumes;

use std::time::Duration;
#[cfg(not(target_arch = "wasm32"))]
use std::{ffi::OsString, fmt, path::PathBuf, sync::Arc};

use canaveral_sdk::{
    ApiOrigin, CanaveralClient, ClientOptions, Credentials, Error, ErrorCode,
    types::{Id, Me},
};
#[cfg(not(target_arch = "wasm32"))]
use canaveral_sdk::{
    ConfigError, Url,
    stored::{Profile, ProfileName, ProfileStore, SessionStore, StoreError, read_ca_certificate},
};
use gpui_kit::{App, AppContext as _, Context, Entity, Global, Task};

pub use apps::{
    clear_app_report, hide_app, project_apps, report_app, set_app_favourite, show_app, shown_apps,
};
#[cfg(target_arch = "wasm32")]
pub use browser::Connection;
pub use changes::{
    accept_invitation, add_member, change_access_role, change_member_role, create_key,
    create_organisation, create_project, delete_project, edit_me, grant_access,
    issue_first_owner_setup, issue_setup, remove_access, remove_member, rename_installation,
    rename_project, revoke_key,
};
pub use databases::{bind_database, create_database, delete_database, set_database_running};
pub use ephemeral::{cancel_ephemeral, release_ephemeral, renew_ephemeral};
pub use images::lookup_image;
pub use ingress::{
    Published, claim_hostname, publish, published, verify_hostname, withdraw_hostname,
    withdraw_publication,
};
pub use live::{LastRead, Live, WithSpec, change_setting};
pub(crate) use local_ports::open_app_port;
#[cfg(not(target_arch = "wasm32"))]
pub use local_ports::open_local_port;
pub use local_ports::{LocalPortState, LocalPorts, OPENS_PORTS, close_local_port};
pub use map::{all_work, cluster_work, machine_hour, node_metrics, node_usages, service_uses};
pub use mutations::{MutationId, MutationState, Mutations};
pub use nodes::{
    Membership, choose_runtimes, create_join_token, edit_node, manage_control, remove_node,
    revoke_join_token, rotate_identity, set_draining, set_node_defaults,
};
pub use outlines::{Look, ProjectLists, project_picture};
pub(crate) use permanent::change_canvas_service;
pub(crate) use permanent::link_canvas_address;
pub use permanent::{
    Kind, Place, change_volumes, create_from_json, create_route, create_service, create_vm, delete,
    edit_container, edit_from_json, edit_route, edit_secrets, edit_size, edit_vm, edit_volumes,
    manage, new_id, restart, roll_back_service, set_internet, set_stopped, spec_text,
};
pub use project_canvas::place_blocks;
pub use revisions::Revision;
pub use secrets::{create_secret, delete_secret, replace_secret};
#[cfg(not(target_arch = "wasm32"))]
pub use simulator_screen::{SimulatorPicture, SimulatorScreen, SimulatorState};
pub(crate) use volumes::manage_volume;
pub use volumes::{create_volume, delete_volume, edit_volume};

#[cfg(not(target_arch = "wasm32"))]
use crate::model::{errors::Wording, session::ProfileRow};
use crate::{
    bridge,
    model::{
        compatibility::Compatibility,
        errors,
        session::{self as model, Attempt, SignedOut},
    },
};

/// The address the command line tool uses when none is set.
#[cfg(not(target_arch = "wasm32"))]
const DEFAULT_API: &str = "http://127.0.0.1:8080";

/// How often an open Console looks for a sign-in or sign-out by another
/// program.
#[cfg(not(target_arch = "wasm32"))]
const POLL: Duration = Duration::from_secs(1);

/// The settings of the command line tool that choose the installation and the
/// session. Every one is optional.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug, Default)]
pub struct Settings {
    /// `CANAVERAL_CORE_API`: the installation's address.
    pub api: Option<OsString>,
    /// `CANAVERAL_CORE_CA_CERT`: the certificate authority to trust.
    pub ca_certificate: Option<PathBuf>,
    /// `CANAVERAL_CORE_SESSION_FILE`: a lone session file, without a profile.
    pub session_file: Option<PathBuf>,
    /// `CANAVERAL_CORE_PROFILE`: the profile to use. If neither this nor
    /// another setting is there, it is the one that the Console used last, or
    /// the only one, or `default`.
    pub profile: Option<OsString>,
    /// Where the profiles are kept. `None` is the folder that the command
    /// line tool shares; tests use a folder of their own.
    pub profiles_root: Option<PathBuf>,
}

/// Makes the client for an address, a certificate authority and credentials.
/// The application uses [`CanaveralClient::new`]; a test can hand out clients
/// of a fake API.
#[cfg(not(target_arch = "wasm32"))]
pub type Clients = Arc<dyn Fn(ClientOptions) -> Result<CanaveralClient, ConfigError> + Send + Sync>;

/// Where the installation is, and where the session is kept.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
pub struct Connection {
    source: Source,
    clients: Clients,
    /// The person or the Console itself chose the profile, not a setting.
    picked: bool,
    /// Opening it records the profile as the one used last.
    remember: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl fmt::Debug for Connection {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.debug_struct("Connection").finish_non_exhaustive()
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
enum Source {
    /// Settings, resolved when the session starts.
    Settings(Settings),
    Given {
        client: Box<CanaveralClient>,
        store: SessionStore,
        profile: Option<(ProfileStore, ProfileName)>,
    },
}

/// What opening a connection found.
#[cfg(not(target_arch = "wasm32"))]
struct Opening {
    /// The profiles in use, and the profile.
    profile: Option<(ProfileStore, ProfileName)>,
    /// The number of changes to the profiles when they were read. `None`
    /// when it could not be read.
    generation: Option<u64>,
    opened: Result<Opened, Wording>,
}

#[cfg(not(target_arch = "wasm32"))]
struct Opened {
    client: CanaveralClient,
    store: SessionStore,
    /// The installation's address, as it is shown.
    address: String,
    /// The certificate authority that the client trusts, when it was read
    /// from a file or a profile.
    ca_certificate: Option<Vec<u8>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Connection {
    /// The installation and session of the command line tool:
    /// `CANAVERAL_CORE_API`, `CANAVERAL_CORE_CA_CERT`,
    /// `CANAVERAL_CORE_SESSION_FILE` and `CANAVERAL_CORE_PROFILE`, with their
    /// defaults.
    pub fn from_environment() -> Self {
        Self::from_settings(Settings {
            api: std::env::var_os("CANAVERAL_CORE_API"),
            ca_certificate: std::env::var_os("CANAVERAL_CORE_CA_CERT").map(PathBuf::from),
            session_file: std::env::var_os("CANAVERAL_CORE_SESSION_FILE").map(PathBuf::from),
            profile: std::env::var_os("CANAVERAL_CORE_PROFILE"),
            profiles_root: None,
        })
    }

    pub fn from_settings(settings: Settings) -> Self {
        Self::with_source(Source::Settings(settings))
    }

    /// A client and a lone session file of your own, such as a fake API's in
    /// tests. There are no profile changes to poll.
    pub fn new(client: CanaveralClient, store: SessionStore) -> Self {
        Self::with_source(Source::Given {
            client: Box::new(client),
            store,
            profile: None,
        })
    }

    /// A client of your own and the session of a profile, whose changes the
    /// Console follows.
    pub fn profile(client: CanaveralClient, profiles: ProfileStore, name: ProfileName) -> Self {
        Self::with_source(Source::Given {
            client: Box::new(client),
            store: profiles.session(&name),
            profile: Some((profiles, name)),
        })
    }

    fn with_source(source: Source) -> Self {
        Self {
            source,
            clients: Arc::new(CanaveralClient::new),
            picked: false,
            remember: true,
        }
    }

    /// Makes the clients for the profiles that the person switches to, and
    /// for the settings, with `clients` instead of [`CanaveralClient::new`].
    pub fn with_clients(
        mut self,
        clients: impl Fn(ClientOptions) -> Result<CanaveralClient, ConfigError> + Send + Sync + 'static,
    ) -> Self {
        self.clients = Arc::new(clients);
        self
    }

    /// The saved profile `name`, with its own address, certificate authority
    /// and session. The settings no longer apply: the person chose.
    fn switch_to(&self, profiles: &ProfileStore, name: &ProfileName) -> Self {
        Self {
            source: Source::Settings(Settings {
                profile: Some(name.as_str().into()),
                profiles_root: Some(profiles.root().to_owned()),
                ..Settings::default()
            }),
            clients: self.clients.clone(),
            picked: true,
            remember: true,
        }
    }

    /// Whether no setting says which cluster to use.
    fn is_free(&self) -> bool {
        match &self.source {
            Source::Settings(settings) => {
                settings.api.is_none()
                    && settings.ca_certificate.is_none()
                    && settings.session_file.is_none()
                    && (self.picked || settings.profile.is_none())
            }
            Source::Given { .. } => false,
        }
    }

    /// Stays with the profile that the first opening found, whatever another
    /// program does meanwhile.
    fn keep_to(&mut self, name: &ProfileName) {
        if self.is_free() {
            if let Source::Settings(settings) = &mut self.source {
                settings.profile = Some(name.as_str().into());
                self.picked = true;
            }
        }
    }

    /// Where this person's size of text is kept: beside the profiles, not
    /// with one of them. `None` where no profiles are in use.
    pub fn text_size_file(&self) -> Option<PathBuf> {
        let profiles = match &self.source {
            Source::Settings(settings) => match &settings.profiles_root {
                Some(root) => root.clone(),
                None => ProfileStore::shared().ok()?.root().to_owned(),
            },
            Source::Given { profile, .. } => profile.as_ref()?.0.root().to_owned(),
        };
        Some(profiles.parent()?.join("console-text-size"))
    }

    /// Appearance belongs to the person, alongside the size of the text.
    pub fn appearance_file(&self) -> Option<PathBuf> {
        Some(
            self.text_size_file()?
                .with_file_name("console-appearance")
                .join("themes.json"),
        )
    }

    /// The address as it is shown, before it is checked.
    fn address(&self) -> String {
        match &self.source {
            Source::Settings(settings) => settings
                .api
                .as_ref()
                .map_or(DEFAULT_API.into(), |api| api.to_string_lossy().into_owned()),
            Source::Given { client, .. } => client.origin().to_string(),
        }
    }

    /// Whether only the profile says where the cluster is.
    fn asks_the_profile(&self) -> bool {
        matches!(&self.source, Source::Settings(settings) if settings.api.is_none())
    }

    /// Builds the client and finds the session. This reads files, so it runs
    /// off the UI thread.
    fn open(self) -> Opening {
        let free = self.is_free();
        let remember = free && self.remember;
        let clients = self.clients;
        let settings = match self.source {
            Source::Given {
                client,
                store,
                profile,
            } => {
                let generation = generation(profile.as_ref());
                let address = client.origin().to_string();
                return Opening {
                    profile,
                    generation,
                    opened: Ok(Opened {
                        client: *client,
                        store,
                        address,
                        ca_certificate: None,
                    }),
                };
            }
            Source::Settings(settings) => settings,
        };
        let failed = |wording| Opening {
            profile: None,
            generation: None,
            opened: Err(wording),
        };
        let Settings {
            api,
            ca_certificate,
            session_file,
            profile,
            profiles_root,
        } = settings;
        if session_file.is_some() && profile.is_some() {
            return failed(errors::SESSION_FILE_AND_PROFILE);
        }
        if let Some(path) = session_file {
            return Opening {
                profile: None,
                generation: None,
                opened: open_client(&clients, api, ca_certificate, None).map(
                    |(client, address, ca_certificate)| Opened {
                        client,
                        store: SessionStore::new(path),
                        address,
                        ca_certificate,
                    },
                ),
            };
        }
        let name = match profile {
            None => None,
            Some(name) => match name.to_str().map(ProfileName::new) {
                Some(Ok(name)) => Some(name),
                _ => return failed(store_wording(StoreError::InvalidProfileName)),
            },
        };
        let profiles = match profiles_root {
            Some(root) => ProfileStore::new(root),
            None => match ProfileStore::shared() {
                Ok(profiles) => profiles,
                Err(error) => return failed(store_wording(error)),
            },
        };
        let name = name
            .or_else(|| free.then(|| used_before(&profiles)).flatten())
            .unwrap_or_else(ProfileName::default_profile);
        let profile = Some((profiles, name));
        // Read before the profile, so that a change after it is noticed.
        let generation = generation(profile.as_ref());
        let opened = (|| {
            let (profiles, name) = profile.as_ref().expect("a profile");
            let saved = profiles.get(name).map_err(store_wording)?;
            if remember && saved.is_some() && profiles.last_used().as_ref() != Some(name) {
                // Without it the next start asks again, which is no failure.
                let _ = profiles.set_last_used(name);
            }
            let (client, address, ca_certificate) =
                open_client(&clients, api, ca_certificate, saved)?;
            Ok(Opened {
                client,
                store: profiles.session(name),
                address,
                ca_certificate,
            })
        })();
        Opening {
            profile,
            generation,
            opened,
        }
    }
}

/// The profile to start with when no setting names one: the one used last, or
/// the only one.
#[cfg(not(target_arch = "wasm32"))]
fn used_before(profiles: &ProfileStore) -> Option<ProfileName> {
    profiles
        .last_used()
        .or_else(|| match profiles.list().ok()?.as_slice() {
            [only] => Some(only.name.clone()),
            _ => None,
        })
}

/// The client for the settings and the saved profile, if any, with the address
/// to show and the certificate authority it trusts. The settings come first,
/// then the profile, then the defaults.
#[cfg(not(target_arch = "wasm32"))]
fn open_client(
    clients: &Clients,
    api: Option<OsString>,
    ca_certificate: Option<PathBuf>,
    saved: Option<Profile>,
) -> Result<(CanaveralClient, String, Option<Vec<u8>>), Wording> {
    let address = match (api, &saved) {
        (Some(api), _) => api.to_string_lossy().into_owned(),
        (None, Some(saved)) => saved.origin.to_string(),
        (None, None) => DEFAULT_API.into(),
    };
    let url: Url = address
        .parse()
        .map_err(|_| errors::config(canaveral_sdk::ConfigError::InvalidOrigin))?;
    let origin = ApiOrigin::new(url).map_err(errors::config)?;
    let mut options = client_options(origin, Credentials::anonymous());
    if options.origin.is_https() {
        // Without either the cluster has a certificate of a public authority.
        options.ca_certificate = match ca_certificate {
            Some(path) => Some(read_ca_certificate(&path).map_err(store_wording)?),
            None => saved.and_then(|profile| profile.ca_certificate),
        };
    }
    let trusted = options.ca_certificate.clone();
    let client = clients(options).map_err(errors::config)?;
    Ok((client, address, trusted))
}

/// The options of every client of the Console.
fn client_options(origin: ApiOrigin, credentials: Credentials) -> ClientOptions {
    let mut options = ClientOptions::new(origin, credentials);
    // The live read lifecycle schedules retries and displays failures.
    options.read_retries = 0;
    options
}

#[cfg(not(target_arch = "wasm32"))]
fn generation(profile: Option<&(ProfileStore, ProfileName)>) -> Option<u64> {
    profile.and_then(|(profiles, _)| profiles.generation().ok())
}

#[cfg(not(target_arch = "wasm32"))]
fn store_wording(error: StoreError) -> Wording {
    errors::store(error).expect("a problem with the file")
}

/// The session as a GPUI entity, which every screen observes.
pub struct Session {
    state: model::Session,
    address: String,
    connection: Connection,
    /// The profile in use; `None` for a lone session file.
    #[cfg(not(target_arch = "wasm32"))]
    profile: Option<ProfileName>,
    /// The number of changes to the profiles at the latest reading.
    #[cfg(not(target_arch = "wasm32"))]
    generation: Option<u64>,
    /// The authenticated client, retained during a recoverable connection loss.
    client: Option<CanaveralClient>,
    shared_reads: shared_reads::SharedReads,
    /// Separates reads across sign-ins and recovered connections.
    epoch: u64,
    /// The confirmed sign-in, which stays the same during a connection loss.
    confirmed_sign_in: Option<(Id, u64)>,
    read_permissions_version: u64,
    /// Permissions to compare with the next answer after a recoverable loss.
    disconnected_me: Option<Me>,
    ending_sign_in: bool,
    /// Reads who is signed in again, or waits before the next check.
    refreshing: Option<Task<()>>,
    reload_organisations_after_me: bool,
    refresh: pacing::Refresh,
    /// The session's credentials, while signed in.
    #[cfg(not(target_arch = "wasm32"))]
    credentials: Option<Credentials>,
    /// The client without credentials and the session file, once the address
    /// could be used: what signing in needs.
    #[cfg(not(target_arch = "wasm32"))]
    signing: Option<Signing>,
    /// The profiles in use. `None` for a lone session file.
    #[cfg(not(target_arch = "wasm32"))]
    profiles: Option<ProfileStore>,
    /// The saved profiles, at the latest reading.
    #[cfg(not(target_arch = "wasm32"))]
    rows: Vec<ProfileRow>,
    /// What the person started on the Connection screen.
    attempt: Attempt,
    /// Sends it. Dropping the session ends it.
    working: Option<Task<()>>,
    /// The account that the person set up in this run, until they sign out or
    /// switch profiles.
    #[cfg(not(target_arch = "wasm32"))]
    new_account: Option<Id>,
    /// Whether to keep where the person is for the next start.
    keeps_places: bool,
    /// The sign-in of the browser that this tab shows.
    #[cfg(target_arch = "wasm32")]
    sign_in: Option<String>,
    /// A pasted link, until the person decides about it.
    #[cfg(not(target_arch = "wasm32"))]
    reviewing: Option<links::Reviewing>,
    /// The link that the person made for someone else.
    #[cfg(not(target_arch = "wasm32"))]
    made_link: Option<model::MadeLink>,
    #[cfg(not(target_arch = "wasm32"))]
    connecting: Option<Task<()>>,
    /// Looks for changes by other programs while profiles are in use.
    /// Dropping the session ends it.
    #[cfg(not(target_arch = "wasm32"))]
    poll: Option<Task<()>>,
    /// How the installation differs from this Console, once it was compared.
    compatibility: Option<Compatibility>,
    /// Whether it was compared since the person signed in.
    compared: bool,
    /// How often a difference went away or became another one.
    changes: u64,
    comparing: Option<Task<()>>,
}

struct SessionGlobal(Entity<Session>);

impl Global for SessionGlobal {}

/// Starts the runtime, the session and the store of changes.
pub fn init(connection: Connection, cx: &mut App) {
    bridge::init(cx);
    #[cfg(target_arch = "wasm32")]
    Session::follow_other_tabs();
    let session = cx.new(|cx| {
        let mut session = Session {
            state: model::Session::Connecting,
            address: connection.address(),
            connection,
            #[cfg(not(target_arch = "wasm32"))]
            profile: None,
            #[cfg(not(target_arch = "wasm32"))]
            generation: None,
            client: None,
            shared_reads: Default::default(),
            epoch: 0,
            confirmed_sign_in: None,
            read_permissions_version: 0,
            disconnected_me: None,
            ending_sign_in: false,
            refreshing: None,
            reload_organisations_after_me: false,
            refresh: pacing::Refresh::default(),
            #[cfg(not(target_arch = "wasm32"))]
            credentials: None,
            #[cfg(not(target_arch = "wasm32"))]
            signing: None,
            #[cfg(not(target_arch = "wasm32"))]
            profiles: None,
            #[cfg(not(target_arch = "wasm32"))]
            rows: Vec::new(),
            attempt: Attempt::Idle,
            working: None,
            #[cfg(not(target_arch = "wasm32"))]
            new_account: None,
            keeps_places: false,
            #[cfg(target_arch = "wasm32")]
            sign_in: None,
            #[cfg(not(target_arch = "wasm32"))]
            reviewing: None,
            #[cfg(not(target_arch = "wasm32"))]
            made_link: None,
            #[cfg(not(target_arch = "wasm32"))]
            connecting: None,
            #[cfg(not(target_arch = "wasm32"))]
            poll: None,
            compatibility: None,
            compared: false,
            changes: 0,
            comparing: None,
        };
        session.connect(cx);
        session
    });
    cx.set_global(SessionGlobal(session));
    mutations::init(cx);
    local_ports::init(cx);
}

impl Session {
    pub fn global(cx: &App) -> Entity<Self> {
        cx.global::<SessionGlobal>().0.clone()
    }

    pub fn state(&self) -> &model::Session {
        &self.state
    }

    /// The installation's address, as the person set it or the profile
    /// recorded it. Empty if the profile cannot be read.
    pub fn address(&self) -> &str {
        &self.address
    }

    /// The person's name for the cluster in use, if they gave it one.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn cluster_name(&self) -> Option<&str> {
        self.rows
            .iter()
            .find(|row| row.current)
            .and_then(|row| row.cluster_name.as_deref())
    }

    /// What the cluster in use is called: the person's name for it, or else
    /// where it is.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn title(&self) -> &str {
        match self.rows.iter().find(|row| row.current) {
            Some(row) => row.title(),
            None if self.address.is_empty() => self.profile().unwrap_or_default(),
            None if self.is_this_computer() => model::THIS_COMPUTER,
            None => &self.address,
        }
    }

    /// The saved cluster that a sign-in would replace: a setting gives its
    /// profile another address.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn replaced(&self) -> Option<&ProfileRow> {
        let name = self.profile()?;
        self.rows
            .iter()
            .find(|row| row.name == name && !row.current)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn is_this_computer(&self) -> bool {
        let address = self.address.parse().ok().map(ApiOrigin::new);
        matches!(address, Some(Ok(address)) if address.is_this_computer())
    }

    /// The name of the profile in use, once it is known. `None` for a lone
    /// session file.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn profile(&self) -> Option<&str> {
        self.profile.as_ref().map(ProfileName::as_str)
    }

    /// What the person started on the Connection screen, and how it went.
    pub fn attempt(&self) -> &Attempt {
        &self.attempt
    }

    /// The saved profiles, by name. Empty for a lone session file.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn profiles(&self) -> &[ProfileRow] {
        &self.rows
    }

    /// Whether the Console uses profiles, which the person can then choose,
    /// add and remove.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn uses_profiles(&self) -> bool {
        self.profiles.is_some()
    }

    /// The ID of the account that the person set up in this run.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn new_account(&self) -> Option<String> {
        self.new_account.map(|id| id.to_string())
    }

    /// Reads the shared session and asks the API whose it is. The command line
    /// tool or the Console itself may have saved it.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn connect(&mut self, cx: &mut Context<Self>) {
        self.client = None;
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.credentials = None;
        }
        self.refreshing = None;
        self.reload_organisations_after_me = false;
        self.refresh = pacing::Refresh::default();
        self.set(model::Session::Connecting, cx);
        let connection = self.connection.clone();
        self.connection.remember = false;
        let opened = bridge::run_blocking(cx, move || {
            let asks_the_profile = connection.asks_the_profile();
            let opening = connection.open();
            let lost = asks_the_profile
                && opening.opened.is_err()
                && matches!(&opening.profile, Some((profiles, name)) if profiles.get(name).is_err());
            let opened = opening.opened.as_ref().ok();
            let origin = opened.map(|opened| opened.client.origin());
            let rows = opening
                .profile
                .as_ref()
                .map(|(profiles, name)| profiles::rows(profiles, Some((name, origin))));
            let loaded = opening.opened.map(|opened| {
                let credentials = opened.store.load(opened.client.origin());
                (opened, credentials)
            });
            (opening.profile, opening.generation, rows, loaded, lost)
        });
        self.connecting = Some(cx.spawn(async move |this, cx| {
            let (profile, generation, rows, loaded, lost) = opened.await;
            let loaded = this.update(cx, |this, cx| {
                this.generation = generation;
                this.signing = None;
                if let Some(rows) = rows {
                    this.rows = rows;
                }
                if let Some((profiles, name)) = profile {
                    this.connection.keep_to(&name);
                    this.profile = Some(name);
                    if this.poll.is_none() {
                        this.poll = Some(poll(profiles.clone(), cx));
                    }
                    this.profiles = Some(profiles);
                }
                let (opened, credentials) = match loaded {
                    Ok(loaded) => loaded,
                    Err(wording) => {
                        if lost {
                            // Not the address of the cluster before it.
                            this.address = String::new();
                        }
                        this.set(model::Session::SignedOut(SignedOut::Unusable(wording)), cx);
                        return None;
                    }
                };
                this.address = opened.address;
                let client = opened
                    .client
                    .clone()
                    .with_client_device_store(opened.store.clone());
                this.signing = Some(Signing {
                    client: opened.client,
                    store: opened.store,
                    ca_certificate: opened.ca_certificate,
                });
                match credentials {
                    Ok(credentials) => {
                        Some((client.with_credentials(credentials.clone()), credentials))
                    }
                    Err(error) => {
                        let state =
                            model::Session::SignedOut(match (error, errors::store(error)) {
                                (StoreError::WrongOrigin, _) => SignedOut::OtherInstallation,
                                (_, Some(wording)) => SignedOut::Unusable(wording),
                                (_, None) => SignedOut::NotSignedIn,
                            });
                        this.set(state, cx);
                        None
                    }
                }
            });
            if let Ok(Some((client, credentials))) = loaded {
                let _ = this.update(cx, |this, cx| {
                    this.client = Some(client);
                    this.credentials = Some(credentials);
                    // Ports of an earlier sign-in close now: the API may answer
                    // late, and `report` only then.
                    cx.notify();
                    this.read_me(cx);
                });
            }
        }));
    }

    /// Records what a failed request says about the session. Only an expired
    /// session ends it: a screen shows its own failures.
    pub fn report(&mut self, error: &Error, cx: &mut Context<Self>) {
        if self.client.is_some() && expired(error) {
            self.failed(error, cx);
        } else {
            let _ = self.suspect(error, false, cx);
        }
    }

    /// The active session generation, available while the account is confirmed.
    pub fn epoch(&self) -> Option<u64> {
        self.state.me().map(|_| self.epoch)
    }

    pub(crate) fn confirmed_sign_in(&self) -> Option<(Id, u64)> {
        self.confirmed_sign_in.filter(|_| !self.ending_sign_in)
    }

    /// Whether the API only stopped answering. The same person goes on when it
    /// answers again, so a screen may keep what they saw until then.
    pub fn is_reconnecting(&self) -> bool {
        self.client.is_some() && matches!(self.state, model::Session::ConnectionLost(_))
    }

    /// Retry the retained session, or reread saved credentials if it ended.
    pub fn retry_connection(&mut self, cx: &mut Context<Self>) {
        if self.client.is_some() {
            self.refresh_me(cx);
        } else {
            self.connect(cx);
        }
    }

    /// Asks the API again who is signed in, including after a local change
    /// to the account or its memberships.
    pub fn refresh_me(&mut self, cx: &mut Context<Self>) {
        if self.refresh.can_reload(cx.background_executor().now()) {
            self.read_me(cx);
        }
    }

    fn refresh_memberships(&mut self, cx: &mut Context<Self>) {
        live::invalidate_organisations(cx);
        self.reload_organisations_after_me = true;
        self.refresh_me(cx);
    }

    fn schedule_me(&mut self, delay: Duration, cx: &mut Context<Self>) {
        self.refreshing = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |this, cx| this.read_me(cx));
        }));
    }

    fn read_me(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let call = client.get_me();
        let epoch = self.epoch;
        let answer = bridge::run(
            cx,
            async move { Ok::<_, Error>(call.await?.value()?.value) },
        );
        self.refreshing = Some(cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                if this.client.is_none() || this.epoch != epoch {
                    return;
                }
                let delay = this.refresh.next(&answer, cx.background_executor().now());
                match answer {
                    Ok(me) => {
                        let permissions = this.read_permissions_version;
                        if this
                            .state
                            .me()
                            .is_none_or(|before| before.account.id != me.account.id)
                        {
                            this.epoch += 1;
                            #[cfg(target_arch = "wasm32")]
                            this.confirm_account(me.account.id);
                        }
                        let state = model::Session::SignedIn(me);
                        if this.state != state {
                            this.set(state, cx);
                        }
                        // A new sign-in or new permissions already cause a
                        // fresh read of the shared organisations.
                        if std::mem::take(&mut this.reload_organisations_after_me)
                            && this.epoch == epoch
                            && this.read_permissions_version == permissions
                        {
                            cx.defer(live::reload_organisations);
                        }
                    }
                    Err(error) if delay.is_some() => {
                        let state = model::Session::ConnectionLost(errors::describe(&error));
                        if this.state != state {
                            this.set(state, cx);
                        }
                    }
                    Err(error) => this.failed(&error, cx),
                }
                if let Some(delay) = delay {
                    this.schedule_me(delay, cx);
                }
            });
        }));
    }

    fn failed(&mut self, error: &Error, cx: &mut Context<Self>) {
        let state = if expired(error) {
            // A page only learns from the API that nobody is signed in.
            if cfg!(target_arch = "wasm32") && self.state == model::Session::Connecting {
                model::Session::SignedOut(SignedOut::NotSignedIn)
            } else {
                model::Session::Expired
            }
        } else {
            model::Session::ConnectionLost(errors::describe(error))
        };
        self.end_connection(state, cx);
    }

    fn end_connection(&mut self, state: model::Session, cx: &mut Context<Self>) {
        self.client = None;
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.credentials = None;
        }
        self.refreshing = None;
        self.reload_organisations_after_me = false;
        self.set(state, cx);
    }

    fn set(&mut self, state: model::Session, cx: &mut Context<Self>) {
        let changed = |old: Option<&Me>, new: Option<&Me>| match (old, new) {
            (Some(old), Some(new)) => {
                old.account.id != new.account.id
                    || old.account.operator != new.account.operator
                    || old.memberships != new.memberships
            }
            (None, None) => false,
            _ => true,
        };
        let disconnected =
            self.client.is_some() && matches!(state, model::Session::ConnectionLost(_));
        if disconnected {
            if self.disconnected_me.is_none() {
                // Each screen drops what it read, and reads again once the
                // account is confirmed.
                self.disconnected_me = self.state.me().cloned();
            }
        } else {
            let before = self.disconnected_me.as_ref().or_else(|| self.state.me());
            if changed(before, state.me()) {
                self.shared_reads = Default::default();
                self.read_permissions_version += 1;
            }
            self.disconnected_me = None;
        }
        if let Some(me) = state.me() {
            let account = me.account.id;
            if self.confirmed_sign_in.is_none_or(|(id, _)| id != account) {
                self.confirmed_sign_in = Some((account, self.epoch));
            }
        } else if !disconnected {
            self.confirmed_sign_in = None;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if state != model::Session::Connecting {
            self.connecting = None;
        }
        if state.me().is_none() {
            // The next sign-in can be to another installation.
            self.forget_comparison();
        }
        self.state = state;
        cx.notify();
    }
}

/// What signing in needs: a client without credentials, the session file to
/// save to, and the certificate authority that the client trusts.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
struct Signing {
    client: CanaveralClient,
    store: SessionStore,
    ca_certificate: Option<Vec<u8>>,
}

/// Reads the number of changes to the profiles once a second, and connects
/// again when another program has changed them, such as `canaveral login` or
/// `canaveral logout` in a terminal.
#[cfg(not(target_arch = "wasm32"))]
fn poll(profiles: ProfileStore, cx: &mut Context<Session>) -> Task<()> {
    cx.spawn(async move |this, cx| {
        loop {
            cx.background_executor().timer(POLL).await;
            let profiles = profiles.clone();
            let read = cx.update(|cx| bridge::run_blocking(cx, move || profiles.generation().ok()));
            let generation = read.await;
            let changed = this.update(cx, |this, cx| {
                if this.generation != generation && this.state != model::Session::Connecting {
                    this.connect(cx);
                }
            });
            if changed.is_err() {
                return;
            }
        }
    })
}

/// The session is no longer valid.
fn expired(error: &Error) -> bool {
    matches!(
        error.code(),
        Some(ErrorCode::Unauthenticated | ErrorCode::InvalidCredentials)
    )
}

#[cfg(test)]
mod session_error_tests {
    use super::*;
    use canaveral_sdk::Problem;

    #[test]
    fn only_a_session_error_ends_the_console_session() {
        for (code, ends_session) in [
            (ErrorCode::Unauthenticated, true),
            (ErrorCode::InvalidCredentials, true),
            (ErrorCode::ClientDeviceSignIn, false),
            (ErrorCode::ClientDeviceRevoked, false),
        ] {
            let error = Error::Api(Box::new(canaveral_sdk::ApiError {
                status: 401,
                problem: Problem {
                    code,
                    title: None,
                    field: None,
                    detail: None,
                },
                retry_after: None,
                version: None,
                leader: None,
            }));
            assert_eq!(expired(&error), ends_session);
        }
    }
}
