//! Builds the launcher, a program of its own that runs inside containers. It
//! has to be static and without a C library, so it cannot be a target of this
//! package: Cargo gives all of those the same link arguments and profile.
use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=launcher/main.rs");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return;
    }
    let set = |name| env::var_os(name).unwrap_or_else(|| panic!("Cargo sets {name}"));
    let mut rustc = Command::new(set("RUSTC"));
    rustc
        .args(["--edition=2021", "--crate-name=launch", "--crate-type=bin"])
        .arg("--target")
        .arg(set("TARGET"))
        .args([
            "-Dwarnings",
            "-Copt-level=s",
            "-Cpanic=abort",
            "-Cstrip=symbols",
        ])
        .args(["-Crelocation-model=static", "-Ctarget-feature=+crt-static"])
        .args(
            [
                "-nostartfiles",
                "-nostdlib",
                "-static",
                "-Wl,--build-id=none",
            ]
            .map(|argument| format!("-Clink-arg={argument}")),
        )
        .arg("-o")
        .arg(PathBuf::from(set("OUT_DIR")).join("launch"))
        .arg("launcher/main.rs");
    if let Some(linker) = env::var_os("RUSTC_LINKER") {
        let mut argument = std::ffi::OsString::from("-Clinker=");
        argument.push(linker);
        rustc.arg(argument);
    }
    let status = rustc.status().expect("rustc starts");
    assert!(status.success(), "the container launcher does not build");
}
