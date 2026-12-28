#![cfg(target_os = "linux")]

fn fixture(script: &str) {
    let status = std::process::Command::new("bash")
        .arg(format!(
            "{}/../../../tools/lab/mesh/{script}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .arg(env!("CARGO_BIN_EXE_canaverald"))
        .status()
        .expect("start the daemon mesh fixture");
    assert!(status.success(), "daemon mesh fixture failed");
}

#[test]
#[ignore = "requires disposable Linux namespaces, WireGuard and TCX"]
fn enrolled_daemons_enforce_mesh_on_the_wire() {
    fixture("test-daemon-linux.sh");
}

#[test]
#[ignore = "requires disposable Linux namespaces, WireGuard and TCX"]
fn enrolled_daemons_mesh_over_their_hosts_own_sockets() {
    fixture("test-daemon-host-socket.sh");
}
