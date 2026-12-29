//! One real simulator through the driver, on a Mac whose owner agreed to it. It uses the
//! installed Xcode, idb and iOS, makes its own device set in a temporary directory and
//! leaves nothing behind. Run it by hand, with memory to spare:
//!
//! `cargo test -p canaveral-mobile-native --test real_simulator -- --ignored --nocapture`
#![cfg(target_os = "macos")]
use canaveral_mobile::*;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command as Process;
use std::time::{Duration, Instant};
use uuid::Uuid;

fn variable(name: &str, otherwise: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| otherwise.into())
}

/// Every simulator the account itself has, with its state.
fn own_simulators() -> String {
    let listed = Process::new("/usr/bin/xcrun")
        .args(["simctl", "list", "devices"])
        .output()
        .unwrap();
    String::from_utf8(listed.stdout).unwrap()
}

/// A busy Mac answers late. The worker waits for the same errors.
fn passing(error: &MobileError) -> bool {
    error.retryable() || matches!(error.code, Code::CommandUnknown | Code::Storage)
}

const REMOVAL: Duration = Duration::from_secs(300);

/// Stops and deletes the simulator also when an assertion fails.
struct Lent<'a> {
    driver: &'a IosDriver,
    machine: &'a Assignment<IosDevice>,
    root: PathBuf,
    removed: bool,
}

impl Lent<'_> {
    fn remove(&mut self) -> Result<Duration> {
        let began = Instant::now();
        loop {
            match self
                .driver
                .remove(self.machine, self.machine.lease, Ended::Released)
            {
                Ok(()) => break,
                Err(error) if passing(&error) && began.elapsed() < REMOVAL => {
                    std::thread::sleep(Duration::from_millis(500));
                }
                Err(error) => return Err(error),
            }
        }
        self.removed = true;
        Ok(began.elapsed())
    }
}

impl Drop for Lent<'_> {
    fn drop(&mut self) {
        if !self.removed {
            if let Err(error) = self.remove() {
                println!("NOT REMOVED, look in {}: {error}", self.root.display());
                return;
            }
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
#[ignore = "boots a real simulator"]
fn a_real_simulator_starts_clean_and_leaves_nothing_behind() {
    let before = own_simulators();
    let name = format!("cvr-{}", &Uuid::new_v4().simple().to_string()[..8]);
    let root = std::fs::canonicalize("/tmp").unwrap().join(name);
    std::fs::create_dir(&root).unwrap();
    let device = IosDevice {
        runtime: variable(
            "CANAVERAL_TEST_RUNTIME",
            "com.apple.CoreSimulator.SimRuntime.iOS-27-3",
        ),
        device_type: variable(
            "CANAVERAL_TEST_DEVICE",
            "com.apple.CoreSimulator.SimDeviceType.iPhone-17e",
        ),
    };
    let environment = ["HOME", "USER", "TMPDIR"]
        .into_iter()
        .filter_map(|name| Some((name.to_owned(), std::env::var(name).ok()?)))
        .chain([(
            "PATH".to_owned(),
            "/usr/bin:/bin:/usr/sbin:/sbin".to_owned(),
        )])
        .collect::<BTreeMap<_, _>>();
    let driver = IosDriver::native(
        IosConfig {
            storage: root.join("d"),
            journals: root.join("j"),
            xcrun: "/usr/bin/xcrun".into(),
            idb: variable("CANAVERAL_TEST_IDB", "/opt/homebrew/bin/idb").into(),
            idb_companion: variable(
                "CANAVERAL_TEST_IDB_COMPANION",
                "/opt/homebrew/bin/idb_companion",
            )
            .into(),
            environment,
            images: vec![IosImage {
                device: device.clone(),
                arch: Arch::Arm64,
                shared_host: true,
            }],
        },
        env!("CARGO_BIN_EXE_canaveral-mobile-native").into(),
    )
    .unwrap();
    let lease = Uuid::new_v4();
    let machine = Assignment {
        machine_id: lease,
        lease,
        context: "real simulator test".into(),
        arch: Arch::Arm64,
        device: device.clone(),
        resources: Resources {
            cpu: 2,
            memory_mib: 2048,
            disk_gib: 8,
        },
    };
    println!("offers: {:?}", driver.offers().unwrap());
    driver.select(&device, Arch::Arm64).unwrap();
    let mut lent = Lent {
        driver: &driver,
        machine: &machine,
        root: root.clone(),
        removed: false,
    };
    let began = Instant::now();
    let end = began + Duration::from_secs(300);
    let grant = || Grant {
        lease,
        revision: 1,
        remaining_seconds: end.saturating_duration_since(Instant::now()).as_secs_f64(),
        fenced: false,
    };
    let mut last = String::new();
    loop {
        let report = match driver.reconcile(&machine, Desired::Running, &grant) {
            Ok(report) => report,
            Err(error) if passing(&error) && Instant::now() < end => {
                println!("{:>6.1?} waits: {error}", began.elapsed());
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
            Err(error) => panic!("{error}"),
        };
        if report.detail != last {
            println!(
                "{:>6.1?} {:?}: {}",
                began.elapsed(),
                report.phase,
                report.detail
            );
            last.clone_from(&report.detail);
        }
        match report.phase {
            Phase::Ready => break,
            Phase::Starting => std::thread::sleep(Duration::from_millis(500)),
            other => panic!("{other:?}: {}", report.detail),
        }
    }
    println!("ready after {:.1?}", began.elapsed());
    let target = loop {
        match driver.target(&machine) {
            Ok(target) => break target,
            Err(error) if passing(&error) && Instant::now() < end => {
                println!("{:>6.1?} waits: {error}", began.elapsed());
                std::thread::sleep(Duration::from_secs(1));
            }
            Err(error) => panic!("{error}"),
        }
    };
    assert!(target.device_set.starts_with(&root));
    assert!(!own_simulators().contains(&target.udid));

    println!("removed after {:.1?}", lent.remove().unwrap());
    assert!(!root.join("d").join(lease.to_string()).exists());
    let processes = Process::new("/bin/ps")
        .args(["-axww", "-o", "command="])
        .output()
        .unwrap();
    assert!(!String::from_utf8_lossy(&processes.stdout).contains(&*root.to_string_lossy()));
    assert_eq!(own_simulators(), before);
}
