//! A worker's simulators without CoreSimulator: the real driver and records
//! against a simulated Mac.

#[path = "../../../../../core/compute/backends/mobile/tests/common/mod.rs"]
mod common;

use super::*;
use canaveral_domain::{
    EphemeralLease, EphemeralRequest, EphemeralSpec, ImageSource, SIMULATOR_RESOURCES,
};
use canaveral_mobile::TreeState;
use common::{memory_pages, World};
use std::path::PathBuf;

const PHONE: &str = "iPhone-17e@iOS-27-2";
const NODE: NodeActor = NodeActor {
    node_id: Uuid::from_u128(1),
    incarnation: 1,
};

struct Mac {
    world: Arc<World>,
    state: tempfile::TempDir,
    settings: Settings,
    host: Host,
}

impl Mac {
    fn new() -> Self {
        let world = World::new();
        let state = private_scratch();
        let settings = Settings {
            enabled: true,
            storage: world.root.clone(),
            idb: world.root.join("idb"),
            idb_companion: world.root.join("idb_companion"),
            devices: [PHONE.to_owned()].into(),
        };
        let host = Self::open(&world, state.path(), &settings);
        Self {
            world,
            state,
            settings,
            host,
        }
    }

    fn open(world: &Arc<World>, state: &Path, settings: &Settings) -> Host {
        Host::open(state, NODE, settings, world.clone(), world.clone()).unwrap()
    }

    /// The daemon starts again, perhaps with other settings.
    fn restart(&mut self) {
        self.host = Self::open(&self.world, self.state.path(), &self.settings);
    }

    fn device_set(&self, request: &EphemeralRequest) -> PathBuf {
        let lease = request.lease.unwrap().id.to_string();
        self.world
            .root
            .join("devices")
            .join(lease)
            .join("device-set")
    }

    fn boots(&self, request: &EphemeralRequest) {
        let set = self.device_set(request);
        for device in self.world.state().simulators.get_mut(&set).unwrap() {
            device["state"] = "Booted".into();
        }
        self.world.state().tree = TreeState::Present;
    }

    fn step(&self, request: &EphemeralRequest) -> Option<LeaseOutcome> {
        self.host.step(request, 100, host::continuous())
    }

    fn ready(&self, request: &EphemeralRequest) {
        assert_eq!(self.step(request), None);
        self.boots(request);
        assert_eq!(self.step(request), Some(LeaseOutcome::Ready));
    }

    /// Repeats a step while the simulator stops.
    fn settled(&self, request: &EphemeralRequest) -> LeaseOutcome {
        for _ in 0..20 {
            if let Some(outcome) = self.step(request) {
                return outcome;
            }
            self.world.advance(2.5);
        }
        panic!("the lease never settled");
    }

    fn assert_nothing_left(&self, request: &EphemeralRequest) {
        assert!(!self.device_set(request).parent().unwrap().exists());
        assert!(self.host.leases().is_empty());
        let removals = std::fs::read_dir(self.world.root.join("removals")).unwrap();
        let removals: Vec<_> = removals
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.is_dir())
            .collect();
        assert_eq!(removals, Vec::<PathBuf>::new());
    }
}

fn request() -> EphemeralRequest {
    EphemeralRequest {
        id: Uuid::new_v4(),
        generation: 1,
        project: ProjectScope {
            organisation_id: Uuid::from_u128(2),
            project_id: Uuid::from_u128(3),
        },
        spec: EphemeralSpec {
            kind: EphemeralKind::MobileDevice,
            image: PHONE.into(),
            image_source: ImageSource::Installation,
            architecture: "aarch64".into(),
            workload_kind: WorkloadKind::IosSimulator,
            resources: SIMULATOR_RESOURCES,
            duration_seconds: 600,
            access: [NetworkAccess::Internet].into(),
            priority: 1,
            preemptible: false,
            queue_deadline: 500,
        },
        created_at: 90,
        sequence: 1,
        submitted_turn: 0,
        version: 2,
        state: EphemeralState::Admitted,
        refusal: None,
        lease: Some(EphemeralLease {
            id: Uuid::new_v4(),
            node: NODE,
            admitted_at: 100,
            deadline: 700,
            max_deadline: 700,
            notice_deadline: None,
            notice_from: None,
            notice_hold: None,
            ended_as: None,
            fenced: false,
        }),
    }
}

fn becomes(mut request: EphemeralRequest, state: EphemeralState) -> EphemeralRequest {
    request.state = state;
    request.version += 1;
    if !state.running() {
        let lease = request.lease.as_mut().unwrap();
        lease.ended_as = Some(state);
        lease.fenced = true;
    }
    request
}

#[test]
fn a_borrowed_simulator_goes_with_everything_in_it() {
    for ended in [EphemeralState::Released, EphemeralState::Expired] {
        let mac = Mac::new();
        let lease = request();
        mac.ready(&lease);
        let lease = becomes(lease, EphemeralState::Ready);
        assert_eq!(mac.step(&lease), None);

        let app = mac.device_set(&lease).join("app-data");
        std::fs::write(&app, "private").unwrap();
        let lease = becomes(lease, ended);
        assert_eq!(mac.settled(&lease), LeaseOutcome::Removed);
        assert!(!app.exists());
        // The answer to this report may get lost, so it can come again.
        assert_eq!(mac.step(&lease), Some(LeaseOutcome::Removed));
        mac.host.forget(lease.lease.unwrap().id);
        mac.assert_nothing_left(&lease);
    }
}

#[test]
fn a_restarted_daemon_finds_or_removes_every_simulator_it_started() {
    let mut mac = Mac::new();
    let (kept, forgotten) = (request(), request());
    mac.ready(&kept);
    mac.ready(&forgotten);
    let boots = mac.world.boots();
    mac.restart();
    assert_eq!(mac.host.leases().len(), 2);
    assert_eq!(
        mac.step(&becomes(kept.clone(), EphemeralState::Ready)),
        None
    );
    assert_eq!(mac.world.boots(), boots);

    // Control no longer knows the second one.
    let id = forgotten.lease.unwrap().id;
    for _ in 0..20 {
        mac.host.forget(id);
        mac.world.advance(2.5);
    }
    assert_eq!(mac.host.leases(), [kept.lease.unwrap().id]);
    assert!(!mac.device_set(&forgotten).exists());
    assert!(mac.device_set(&kept).exists());
}

#[test]
fn a_simulator_waits_for_memory_but_not_for_ever() {
    let mac = Mac::new();
    let lease = request();
    mac.world.state().vm_stat = memory_pages(1000, 0, 0);
    assert!(mac.host.free_memory() < SIMULATOR_RESOURCES.memory_bytes >> 20);
    assert_eq!(mac.step(&lease), None);
    assert!(!mac.device_set(&lease).exists());
    let late = 100 + 5 * 60 + 1;
    let now = host::continuous();
    assert_eq!(mac.host.step(&lease, late, now), Some(LeaseOutcome::Failed));

    mac.world.state().vm_stat = memory_pages(524_288, 0, 0);
    assert!(mac.host.free_memory() >= SIMULATOR_RESOURCES.memory_bytes >> 20);
    mac.world.state().memory_pressure = "2";
    assert_eq!(mac.host.free_memory(), 0);
    let next = request();
    assert_eq!(mac.step(&next), None);
    assert!(!mac.device_set(&next).exists());
    mac.world.state().memory_pressure = "1";
    mac.ready(&next);
}

#[test]
fn turning_simulators_off_ends_the_borrowed_ones() {
    let mut mac = Mac::new();
    assert_eq!(mac.host.devices().unwrap(), mac.settings.devices);
    let lease = request();
    mac.ready(&lease);
    let lease = becomes(lease, EphemeralState::Ready);
    mac.settings.enabled = false;
    mac.restart();
    assert_eq!(mac.host.devices().unwrap(), BTreeSet::new());
    assert_eq!(mac.settled(&lease), LeaseOutcome::Failed);
    assert!(!mac.device_set(&lease).exists());
    // A lease that was granted a moment before starts nothing.
    let next = request();
    assert_eq!(mac.settled(&next), LeaseOutcome::Failed);
    assert!(!mac.device_set(&next).exists());
}

#[test]
fn a_lease_in_its_last_moments_is_left_to_control() {
    let mac = Mac::new();
    let lease = request();
    mac.ready(&lease);
    let lease = becomes(lease, EphemeralState::Ready);
    let now = host::continuous();
    assert_eq!(mac.host.step(&lease, 699, now), None);
    assert_eq!(mac.host.step(&lease, 800, now), None);
    assert!(mac.device_set(&lease).exists());
}

#[test]
fn a_lease_without_its_simulator_or_a_known_device_fails() {
    let mac = Mac::new();
    let lost = becomes(request(), EphemeralState::Ready);
    assert_eq!(mac.step(&lost), Some(LeaseOutcome::Failed));
    let mut unknown = request();
    unknown.spec.image = "small".into();
    assert_eq!(mac.step(&unknown), Some(LeaseOutcome::Failed));
    let never_started = becomes(request(), EphemeralState::Released);
    assert_eq!(mac.step(&never_started), Some(LeaseOutcome::Removed));
    assert!(mac.host.leases().is_empty());
}

#[test]
fn simulators_are_off_until_the_owner_turns_them_on() {
    let mac = Mac::new();
    let state = mac.state.path();
    assert!(Settings::read(state).unwrap().is_none());
    mac.settings.write(state).unwrap();
    assert_eq!(Settings::read(state).unwrap().unwrap(), mac.settings);
    // Settings that another account could have written are refused.
    use std::os::unix::fs::PermissionsExt;
    let file = state.join("simulators.json");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o666)).unwrap();
    assert!(Settings::read(state).is_err());
}

#[test]
fn a_full_list_of_devices_fits_one_poll() {
    let name = |index| format!("iPad-Pro-13-inch-M5-16GB@iOS-27-{index:03}");
    let report = Report {
        project: request().project,
        request_id: Uuid::nil(),
        generation: u64::MAX,
        lease_id: Uuid::nil(),
        outcome: LeaseOutcome::Removed,
    };
    let request = Request::SimulatorsV1 {
        poll: Poll {
            architecture: "aarch64".into(),
            devices: (0..MAX_DEVICES).map(name).collect(),
            memory_mib: u64::MAX,
            reports: vec![report; MAX_REPORTS],
        },
    };
    assert!(serde_json::to_vec(&request).unwrap().len() <= REQUEST_LIMIT);
}

#[test]
fn one_offer_starts_one_simulator() {
    let offers = Offers::default();
    let devices = BTreeSet::from([PHONE.to_owned()]);
    let spec = request().spec;
    let project = request().project;
    let covers = || offers.current()[0].covers(project, &spec);
    offers.record(offer(NODE, "aarch64".into(), devices, 16 * 1024));
    assert!(covers());
    offers.spend(NODE.node_id);
    // The device still shows as one that can be borrowed, after a wait.
    assert!(!covers());
    assert_eq!(offers.current()[0].images.len(), 1);
}
