#![cfg(all(target_os = "linux", feature = "lab-acme-authority"))]

#[test]
#[ignore = "requires root, containers, disposable Linux namespaces, WireGuard and TCX"]
fn a_verified_hostname_serves_https_from_claim_to_withdrawal() {
    let status = std::process::Command::new("bash")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../tools/lab/https/test-linux.sh"
        ))
        .arg(env!("CARGO_BIN_EXE_canaverald"))
        .status()
        .expect("start the HTTPS fixture");
    assert!(status.success(), "HTTPS fixture failed");
}
