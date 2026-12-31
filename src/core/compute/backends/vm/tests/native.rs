#![cfg(target_os = "linux")]

use canaveral_vm::{
    Architecture, Boot, BootDisk, Driver, DriverError, ErrorCode, InstanceHandle, LastingBoot,
    Limits, NamespaceLink, Network, Observation, ReservedRun, RunRef, StopOutcome, SupervisorToken,
    VmSpec, VmState,
    first_boot::FirstBoot,
    qemu::{Config, Firmware, LastingDisk, QemuDriver},
};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::Read,
    net::Ipv4Addr,
    os::unix::{
        fs::{MetadataExt, PermissionsExt},
        net::UnixStream,
    },
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

struct Running<'a>(&'a dyn Driver, InstanceHandle, Option<RunRef>);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        if let Some(run) = &self.2 {
            let _ = self.0.force_stop(run);
        }
        let _ = self.0.destroy(&self.1);
    }
}

fn path(name: &str) -> PathBuf {
    env::var_os(name)
        .unwrap_or_else(|| panic!("set {name}"))
        .into()
}

fn architecture() -> Architecture {
    match std::env::consts::ARCH {
        "x86_64" => Architecture::X86_64,
        "aarch64" => Architecture::Aarch64,
        _ => panic!("unsupported Linux test architecture"),
    }
}

fn checksum(name: &str) -> [u8; 32] {
    let sha256 = env::var(name).unwrap_or_else(|_| panic!("set {name}"));
    assert_eq!(sha256.len(), 64);
    assert!(sha256.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let mut checksum = [0; 32];
    for (index, byte) in checksum.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&sha256[index * 2..index * 2 + 2], 16).unwrap();
    }
    checksum
}

#[test]
#[ignore = "requires an operator-approved Linux KVM host and pinned boot artifacts"]
fn real_qemu_kvm_boot() {
    let root = tempfile::Builder::new()
        .prefix("cvl-kvm-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")
        .unwrap();
    let delegated = env::var_os("CNV_QEMU_CGROUP").map(PathBuf::from);
    let driver = QemuDriver::new(Config {
        installation: Uuid::new_v4(),
        root: root.path().to_path_buf(),
        qemu_system: path("CNV_QEMU_SYSTEM"),
        qemu_img: path("CNV_QEMU_IMG"),
        qemu_bundle: None,
        helper: path("CNV_QEMU_HELPER"),
        firmware: None,
        cgroup_subtree: delegated.clone(),
        limits: Limits {
            vcpus: 2,
            memory_mib: 2048,
        },
    })
    .unwrap()
    .with_unscoped_fixture();
    let probe = driver.probe().unwrap();
    assert!(probe.accelerator_present, "the current user needs /dev/kvm");
    let architecture = architecture();
    assert!(probe.architectures.contains(&architecture));
    let checksum = checksum("CNV_QEMU_BASE_SHA256");
    let id = Uuid::new_v4();
    let spec = VmSpec {
        architecture,
        vcpus: 1,
        memory_mib: 1024,
        disk: BootDisk {
            base: path("CNV_QEMU_BASE"),
            sha256: checksum,
        },
        boot: Boot::Kernel {
            kernel: path("CNV_QEMU_KERNEL"),
            initrd: env::var_os("CNV_QEMU_INITRD").map(PathBuf::from),
            command_line: env::var("CNV_QEMU_CMDLINE").expect("set CNV_QEMU_CMDLINE"),
        },
        network: Network::None,
        serial_log: true,
        agent_channel: true,
        additional_devices: Vec::new(),
    };
    let prepared = driver.prepare(id, &spec).unwrap();
    let serial = prepared.serial_log.unwrap();
    let mut vm = Running(&driver, prepared.instance, None);
    vm.2 = Some(driver.start(&vm.1).unwrap());
    let run = vm.2.as_ref().unwrap();
    if let Some(subtree) = delegated {
        assert_cgroup_layout(&driver, run, subtree);
    }
    let marker = env::var("CNV_QEMU_SERIAL_MARKER").expect("set CNV_QEMU_SERIAL_MARKER");
    assert!(!marker.is_empty());
    wait_for_marker(&serial, &marker);
    driver.pause(run).unwrap();
    assert_eq!(driver.observe(&vm.1).unwrap().state, VmState::Paused);
    driver.resume(run).unwrap();
    assert_eq!(driver.observe(&vm.1).unwrap().state, VmState::Running);
    driver.force_stop(run).unwrap();
    assert_eq!(driver.observe(&vm.1).unwrap().state, VmState::Stopped);
    drop(vm);

    let supervisor = driver.for_supervisor(&SupervisorToken::issue());
    let prepared = supervisor.prepare(Uuid::new_v4(), &spec).unwrap();
    let reserved_serial = prepared.serial_log.unwrap();
    let reserved = ReservedRun::new(prepared.instance.clone());
    let expected = reserved.reference().clone();
    let vm = Running(
        supervisor.as_ref(),
        prepared.instance,
        Some(expected.clone()),
    );
    assert_eq!(
        supervisor.start_reserved_paused(reserved),
        Ok(expected.clone())
    );
    assert_eq!(
        supervisor.observe(&vm.1).unwrap(),
        Observation::new(VmState::Paused, Some(expected.generation))
    );
    assert_eq!(
        supervisor.start_reserved_paused(ReservedRun::new(vm.1.clone())),
        Err(DriverError::Refused(ErrorCode::InstanceAlreadyRunning))
    );
    assert_eq!(
        supervisor.resume(&expected),
        Err(DriverError::Refused(ErrorCode::DeadlineRequired))
    );
    let due = supervisor
        .continuous_now()
        .unwrap()
        .checked_add(Duration::from_secs(40))
        .unwrap();
    supervisor.arm_deadline(&expected, due, 1).unwrap();
    supervisor.resume(&expected).unwrap();
    wait_for_marker(&reserved_serial, &marker);
    assert_eq!(
        supervisor.observe(&vm.1).unwrap(),
        Observation::new(VmState::Running, Some(expected.generation))
    );
    assert_eq!(supervisor.force_stop(&expected), Ok(StopOutcome::Stopped));
    assert_eq!(
        supervisor.observe(&vm.1).unwrap(),
        Observation::new(VmState::Stopped, Some(expected.generation))
    );
}

fn wait_for_marker(serial: &std::path::Path, marker: &str) {
    let limit = Instant::now() + Duration::from_secs(30);
    while !String::from_utf8_lossy(&fs::read(serial).unwrap()).contains(marker) {
        assert!(Instant::now() < limit, "serial boot marker did not arrive");
        thread::sleep(Duration::from_millis(100));
    }
}

fn assert_cgroup_layout(driver: &QemuDriver, run: &RunRef, subtree: PathBuf) {
    let dir = driver.instance_directory(run.instance.id);
    let bytes = fs::read(dir.join("run.json")).unwrap();
    let record: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let pid = record["identity"]["pid"].as_u64().unwrap();
    let status = fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    let watchdog: u64 = status
        .lines()
        .find_map(|line| line.strip_prefix("PPid:"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(watchdog > 1);
    let path = |pid| {
        let cgroup = fs::read_to_string(format!("/proc/{pid}/cgroup")).unwrap();
        let relative = cgroup
            .lines()
            .find_map(|line| line.strip_prefix("0::/"))
            .unwrap();
        PathBuf::from("/sys/fs/cgroup")
            .join(relative)
            .canonicalize()
            .unwrap()
    };
    let workload_path = path(pid);
    let watchdog_path = path(watchdog);
    let caller_path = path(std::process::id().into());
    let subtree = subtree.canonicalize().unwrap();
    assert_eq!(workload_path.parent(), Some(subtree.as_path()));
    assert_eq!(watchdog_path.parent(), Some(subtree.as_path()));
    assert_ne!(workload_path, watchdog_path);
    assert!(!watchdog_path.starts_with(caller_path));
}

const GATEWAY: Ipv4Addr = Ipv4Addr::new(10, 99, 0, 1);
const MAC: [u8; 6] = [2, 0, 0, 0, 7, 2];

fn run(program: &str, arguments: &[&str]) -> String {
    let output = Command::new(program).args(arguments).output().unwrap();
    assert!(
        output.status.success(),
        "{program} {arguments:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

/// A project side and a workload namespace, linked the way the host links a
/// guest: every frame passes between the workload's port and its tap device.
struct Link {
    project: String,
    workload: String,
}

impl Link {
    fn new() -> Self {
        let id = std::process::id();
        let link = Self {
            project: format!("cvl-test-p{id}"),
            workload: format!("cvl-test-w{id}"),
        };
        let (project, workload) = (link.project.as_str(), link.workload.as_str());
        for name in [project, workload] {
            run("ip", &["netns", "add", name]);
        }
        let ip = |arguments: &str| run("ip", &arguments.split(' ').collect::<Vec<_>>());
        ip(&format!(
            "-n {project} link add port type veth peer name att0 netns {workload}"
        ));
        ip(&format!("-n {project} addr add {GATEWAY}/24 dev port"));
        ip(&format!("-n {project} link set port up"));
        ip(&format!(
            "-n {workload} link set att0 address {}",
            canaveral_vm::first_boot::mac_text(MAC)
        ));
        ip(&format!("-n {workload} tuntap add dev tap0 mode tap"));
        for device in ["att0", "tap0"] {
            ip(&format!("-n {workload} link set {device} up"));
        }
        for rule in [
            "add table netdev guest",
            "add chain netdev guest out { type filter hook ingress device tap0 priority 0; }",
            "add chain netdev guest in { type filter hook ingress device att0 priority 0; }",
            "add rule netdev guest out fwd to att0",
            "add rule netdev guest in fwd to tap0",
        ] {
            run("ip", &["netns", "exec", workload, "nft", rule]);
        }
        link
    }

    fn ssh(&self, key: &Path, address: Ipv4Addr, command: &str) -> Option<String> {
        let output = Command::new("ip")
            .args(["netns", "exec", &self.project, "ssh", "-n", "-i"])
            .arg(key)
            .args(["-o", "StrictHostKeyChecking=no"])
            .args(["-o", "UserKnownHostsFile=/dev/null"])
            .args(["-o", "LogLevel=ERROR", "-o", "ConnectTimeout=15"])
            .args([&format!("ubuntu@{address}"), command])
            .output()
            .unwrap();
        output
            .status
            .success()
            .then(|| String::from_utf8(output.stdout).unwrap().trim().to_owned())
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        for name in [&self.project, &self.workload] {
            let _ = Command::new("ip").args(["netns", "del", name]).status();
        }
    }
}

/// Private state, an empty volume and a driver with firmware.
fn lasting_host() -> (tempfile::TempDir, PathBuf, QemuDriver) {
    let root = tempfile::Builder::new()
        .prefix("cvl-kvm-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(env::var_os("CNV_QEMU_SCRATCH").unwrap_or_else(|| "/var/tmp".into()))
        .unwrap();
    let (state, volume) = (root.path().join("vms"), root.path().join("volume"));
    for directory in [&state, &volume] {
        fs::create_dir(directory).unwrap();
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let driver = QemuDriver::new(Config {
        installation: Uuid::new_v4(),
        root: state,
        qemu_system: path("CNV_QEMU_SYSTEM"),
        qemu_img: path("CNV_QEMU_IMG"),
        qemu_bundle: None,
        helper: path("CNV_QEMU_HELPER"),
        firmware: Some(Firmware {
            code: path("CNV_QEMU_FIRMWARE_CODE"),
            variables_template: path("CNV_QEMU_FIRMWARE_VARS"),
        }),
        cgroup_subtree: None,
        limits: Limits {
            vcpus: 2,
            memory_mib: 2048,
        },
    })
    .unwrap();
    (root, volume, driver)
}

/// Write `contents` as a pinned read-only disk.
fn pinned(path: PathBuf, contents: &[u8]) -> BootDisk {
    fs::write(&path, contents).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
    BootDisk {
        base: path,
        sha256: Sha256::digest(contents).into(),
    }
}

/// Two guests writing one disk would destroy it. The second one is refused
/// even if every check above the driver failed to keep it away.
#[test]
#[ignore = "requires an operator-approved Linux KVM host"]
fn real_second_guest_cannot_open_a_disk_in_use() {
    let (root, volume, driver) = lasting_host();
    let empty = root.path().join("empty.raw");
    fs::write(&empty, [0; 1 << 20]).unwrap();
    let boot = LastingBoot { directory: volume };
    let image = || fs::File::open(&empty);
    driver.provision(&boot, 16 << 20, image).unwrap();
    let spec = VmSpec {
        architecture: architecture(),
        vcpus: 1,
        memory_mib: 256,
        disk: pinned(root.path().join("settings.img"), &[0; 512]),
        boot: Boot::Lasting(boot),
        network: Network::None,
        serial_log: false,
        agent_channel: false,
        additional_devices: Vec::new(),
    };
    let prepare = || driver.prepare(Uuid::new_v4(), &spec).unwrap().instance;
    let mut first = Running(&driver, prepare(), None);
    first.2 = Some(driver.start(&first.1).unwrap());
    let mut second = Running(&driver, prepare(), None);
    assert!(driver.start(&second.1).is_err());
    assert_eq!(driver.observe(&first.1).unwrap().state, VmState::Running);
    // The same guest starts once the disk is free, so only its use stood in
    // the way.
    driver.force_stop(first.2.as_ref().unwrap()).unwrap();
    first.2 = None;
    drop(first);
    let refused = driver.observe(&second.1).unwrap();
    if refused.state == VmState::ExitedUnverified {
        driver
            .acknowledge_exit(&RunRef {
                instance: second.1.clone(),
                generation: refused.generation.unwrap(),
            })
            .unwrap();
    }
    second.2 = Some(driver.start(&second.1).unwrap());
    assert_eq!(driver.observe(&second.1).unwrap().state, VmState::Running);
}

/// An Ubuntu cloud image is installed on a disk it keeps. It answers over SSH
/// in its own network namespace and shows a screen from the firmware on.
/// Removing the instance and starting another one with a new address and a
/// larger disk finds the same guest with its data.
#[test]
#[ignore = "requires root on an operator-approved Linux KVM host and a pinned Ubuntu cloud image"]
fn real_ubuntu_keeps_its_disk_across_instances() {
    let (root, volume, driver) = lasting_host();
    let link = Link::new();
    let key = root.path().join("key");
    run(
        "ssh-keygen",
        &["-q", "-t", "ed25519", "-N", "", "-f", key.to_str().unwrap()],
    );
    let public = fs::read_to_string(key.with_extension("pub")).unwrap();
    let boot = LastingBoot { directory: volume };
    // The host keeps images with the plain contents of a disk.
    let published = path("CNV_QEMU_CLOUD_IMAGE");
    let expected = checksum("CNV_QEMU_CLOUD_IMAGE_SHA256");
    let actual: [u8; 32] = Sha256::digest(fs::read(&published).unwrap()).into();
    assert_eq!(actual, expected);
    let plain = root.path().join("image.raw");
    run(
        path("CNV_QEMU_IMG").to_str().unwrap(),
        &[
            "convert",
            "-f",
            "qcow2",
            "-O",
            "raw",
            published.to_str().unwrap(),
            plain.to_str().unwrap(),
        ],
    );
    let guest = Uuid::new_v4();
    let mut identity = None;
    let mut last = 0;
    for (round, address, gibibytes) in [(0, 9, 4), (1, 23, 5)] {
        let address = Ipv4Addr::new(10, 99, 0, address);
        let image = || fs::File::open(&plain);
        let provisioned = driver.provision(&boot, gibibytes << 30, image).unwrap();
        let expected = [LastingDisk::Created, LastingDisk::Kept][round];
        assert_eq!(provisioned, expected);
        // Only a new disk needs the image, and a host has little room.
        let _ = fs::remove_file(&plain);
        let settings = FirstBoot {
            instance: guest,
            host_name: "lasting".into(),
            ssh_keys: vec![public.trim().into()],
            mac: MAC,
            address,
            prefix: 24,
            gateway: GATEWAY,
            routes: Vec::new(),
            search: "cvl".into(),
        }
        .disk()
        .unwrap();
        let spec = VmSpec {
            architecture: architecture(),
            vcpus: 2,
            memory_mib: 2048,
            disk: pinned(root.path().join(format!("settings-{round}.img")), &settings),
            boot: Boot::Lasting(boot.clone()),
            network: Network::Namespace(NamespaceLink {
                namespace: Path::new("/run/netns").join(&link.workload),
                tap: "tap0".into(),
                mac: MAC,
            }),
            serial_log: true,
            agent_channel: false,
            additional_devices: Vec::new(),
        };
        let prepared = driver.prepare(Uuid::new_v4(), &spec).unwrap();
        let serial = prepared.serial_log.unwrap();
        let mut vm = Running(&driver, prepared.instance, None);
        vm.2 = Some(driver.start(&vm.1).unwrap());
        let started = vm.2.clone().unwrap();

        let mut greeting = [0; 12];
        let mut screen = UnixStream::connect(driver.screen_socket(&vm.1)).unwrap();
        screen
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        screen.read_exact(&mut greeting).unwrap();
        assert_eq!(&greeting, b"RFB 003.008\n");
        let record = fs::read(driver.instance_directory(vm.1.id).join("run.json")).unwrap();
        let record: serde_json::Value = serde_json::from_slice(&record).unwrap();
        let network = |path: &str| fs::metadata(path).unwrap().ino();
        assert_eq!(
            network(&format!("/proc/{}/ns/net", record["identity"]["pid"])),
            network(&format!("/run/netns/{}", link.workload))
        );

        let limit = Instant::now() + Duration::from_secs(900);
        while link.ssh(&key, address, "true").is_none() {
            assert!(
                Instant::now() < limit,
                "no SSH: {}",
                String::from_utf8_lossy(&fs::read(&serial).unwrap())
            );
            thread::sleep(Duration::from_secs(1));
        }
        let ssh = |command: &str| link.ssh(&key, address, command).unwrap();
        let size: u64 = ssh("df --output=size -B1 / | tail -1").parse().unwrap();
        assert!(
            size > last + (512 << 20),
            "root file system: {size}, was {last}"
        );
        assert!(size > (gibibytes - 2) << 30, "root file system: {size}");
        last = size;
        assert_eq!(ssh("hostname"), "lasting");
        assert!(ssh("resolvectl dns").contains(&GATEWAY.to_string()));
        let seen = ssh("cat /etc/machine-id; cat /etc/ssh/ssh_host_ed25519_key.pub");
        match &identity {
            None => {
                ssh("echo kept > note && sync");
                identity = Some(seen);
            }
            Some(first) => {
                assert_eq!(ssh("cat note"), "kept");
                assert_eq!(&seen, first);
            }
        }

        driver.system_powerdown(&started).unwrap();
        let limit = Instant::now() + Duration::from_secs(180);
        loop {
            match driver.observe(&vm.1) {
                // A process that is ending may not answer. Look again.
                Err(DriverError::OutcomeUnknown(_)) => {}
                seen if seen.as_ref().unwrap().state == VmState::Running => {}
                _ => break,
            }
            assert!(Instant::now() < limit, "the guest did not power off");
            thread::sleep(Duration::from_millis(250));
        }
        driver.acknowledge_exit(&started).unwrap();
        vm.2 = None;
        drop(vm);
    }
}
