#![cfg(all(target_os = "linux", feature = "lab-acme-authority"))]

/// Runs a script of the HTTPS lab with this build of the daemon.
fn fixture(script: &str) {
    let status = std::process::Command::new("bash")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../tools/lab/https/").to_owned() + script)
        .arg(env!("CARGO_BIN_EXE_canaverald"))
        .status()
        .expect("start the HTTPS fixture");
    assert!(status.success(), "HTTPS fixture failed");
}

#[test]
#[ignore = "requires root, containers, disposable Linux namespaces, WireGuard and TCX"]
fn a_verified_hostname_serves_https_from_claim_to_withdrawal() {
    fixture("test-linux.sh");
}

#[test]
#[ignore = "requires root, containers, disposable Linux namespaces, WireGuard and TCX"]
fn a_public_app_keeps_answering_when_a_host_loses_power() {
    fixture("test-host-loss.sh");
}
