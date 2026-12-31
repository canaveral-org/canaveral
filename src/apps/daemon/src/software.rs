//! What this process runs, as it reports it to the cluster: its version, the
//! program file, the stored state it works with and when it started.

use canaveral_domain::{RunningProgram, Timestamp};
use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

/// When this process last read its own copy of the stored state as new as the
/// leader's. A process without such a copy keeps the largest value.
static STATE_READ: AtomicU64 = AtomicU64::new(u64::MAX);

/// Notes that this process read its copy of the stored state at `at`, or with
/// zero that it has one and did not read it yet.
pub(crate) fn read_state(at: Timestamp) {
    STATE_READ.store(at, Ordering::Relaxed);
}

/// The names this process reports for itself in `role`. The first call reads
/// the whole program file once.
pub fn feature_names(role: &str) -> Vec<String> {
    static PROGRAM: OnceLock<RunningProgram> = OnceLock::new();
    let state_read_at = STATE_READ.load(Ordering::Relaxed);
    let program = PROGRAM.get_or_init(|| RunningProgram {
        version: env!("CARGO_PKG_VERSION").into(),
        build: program_file().and_then(|path| build(&path).ok()),
        state_format: Some(canaveral_store::STATE_FORMAT_VERSION),
        started_at: crate::now(),
        state_read_at: None,
    });
    let names = RunningProgram {
        state_read_at: (state_read_at != u64::MAX).then_some(state_read_at),
        ..program.clone()
    }
    .feature_names(role);
    #[cfg(feature = "installer")]
    if role == canaveral_domain::NodeSoftware::DAEMON && canaveral_install::installation_pending() {
        return names
            .into_iter()
            .chain(["installer_pending".into()])
            .collect();
    }
    names
}

/// The file this process was started from. An update replaces the file at
/// its path while the old program still runs; Linux keeps the old one here.
fn program_file() -> Option<PathBuf> {
    if cfg!(target_os = "linux") {
        return Some("/proc/self/exe".into());
    }
    std::env::current_exe().ok()
}

/// The first 16 hexadecimal digits of the file's SHA-256.
fn build(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buffer = vec![0; 1 << 20];
    loop {
        match file.read(&mut buffer)? {
            0 => break,
            read => digest.update(&buffer[..read]),
        }
    }
    Ok(digest.finish().as_ref()[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_domain::NodeSoftware;

    #[test]
    fn a_process_says_which_file_it_runs_and_keeps_one_start_time() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("program");
        std::fs::write(&file, b"abc").unwrap();
        // The published SHA-256 of "abc".
        assert_eq!(build(&file).unwrap(), "ba7816bf8f01cfea");

        let names = feature_names(NodeSoftware::DAEMON);
        assert_eq!(names, feature_names(NodeSoftware::DAEMON));
        let features = names.into_iter().collect();
        let daemon = NodeSoftware::from_features(&features).daemon.unwrap();
        assert_eq!(daemon.version, env!("CARGO_PKG_VERSION"));
        assert_eq!(
            daemon.state_format,
            Some(canaveral_store::STATE_FORMAT_VERSION)
        );
        assert_eq!(daemon.build, build(&std::env::current_exe().unwrap()).ok());
        assert!(crate::now().abs_diff(daemon.started_at) < 600);
    }
}
