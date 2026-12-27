//! The release catalog and the offline build check for container runtime inputs.

#![cfg(any(target_os = "linux", target_os = "macos"))]

#[path = "../examples/verify-runtime-inputs/inputs.rs"]
mod inputs;

use flate2::{write::GzEncoder, Compression};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{ffi::OsString, fs, os::unix::fs::symlink};

#[test]
fn pins_name_containerd_then_runc_with_verifiable_release_assets() {
    let catalog: Value = serde_json::from_str(include_str!("../runtime-pins.json")).unwrap();
    for (arch, asset) in [("x86_64", "amd64"), ("aarch64", "arm64")] {
        let pins = catalog[arch].as_array().unwrap();
        let names: Vec<_> = pins.iter().map(|pin| pin["name"].as_str()).collect();
        assert_eq!(names, [Some("containerd"), Some("runc")], "{arch}");
        for pin in pins {
            let name = pin["name"].as_str().unwrap();
            let version = pin["version"].as_str().unwrap();
            let url = match name {
                "containerd" => format!(
                    "https://github.com/containerd/containerd/releases/download/v{version}/containerd-static-{version}-linux-{asset}.tar.gz"
                ),
                _ => format!(
                    "https://github.com/opencontainers/runc/releases/download/v{version}/runc.{asset}"
                ),
            };
            assert_eq!(pin["url"].as_str(), Some(url.as_str()), "{arch} {name}");
            assert!(pin["bytes"].as_u64().unwrap() > 0, "{arch} {name}");
            let digest = pin["sha256"].as_str().unwrap();
            assert!(
                digest.len() == 64
                    && digest
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
                "{arch} {name}"
            );
        }
    }
}

const ENGINE: [&str; 3] = ["bin/containerd", "bin/ctr", "bin/containerd-shim-runc-v2"];

fn elf(machine: u16, tag: u8) -> Vec<u8> {
    let mut bytes = vec![0; 64];
    bytes[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    bytes[16..18].copy_from_slice(&2_u16.to_le_bytes());
    bytes[18..20].copy_from_slice(&machine.to_le_bytes());
    bytes[20..24].copy_from_slice(&1_u32.to_le_bytes());
    bytes[52..54].copy_from_slice(&64_u16.to_le_bytes());
    bytes.push(tag);
    bytes
}

fn archive(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut tar = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    for (name, data) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o755);
        header.set_size(data.len() as u64);
        header.set_cksum();
        tar.append_data(&mut header, name, data.as_slice()).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn inputs_for(
    dir: &std::path::Path,
    arch: &str,
    engine: &[u8],
    runc: &[u8],
) -> (String, [OsString; 3]) {
    // Replace the selected pins in memory only. The command always embeds the real catalog.
    let mut catalog: Value = serde_json::from_str(include_str!("../runtime-pins.json")).unwrap();
    for (i, data) in [engine, runc].into_iter().enumerate() {
        catalog[arch][i]["bytes"] = json!(data.len());
        catalog[arch][i]["sha256"] = json!(sha(data));
    }
    let containerd = dir.join("containerd.tar.gz");
    let runtime = dir.join("runc");
    fs::write(&containerd, engine).unwrap();
    fs::write(&runtime, runc).unwrap();
    (
        catalog.to_string(),
        [arch.into(), containerd.into(), runtime.into()],
    )
}

#[test]
fn offline_receipt_matches_the_four_binaries_on_both_targets() {
    for (arch, machine) in [("aarch64", 183), ("x86_64", 62)] {
        let dir = tempfile::tempdir().unwrap();
        let mut entries = vec![
            (ENGINE[2], elf(machine, 2)),
            ("bin/containerd-stress", vec![0]),
            (ENGINE[0], elf(machine, 0)),
            (ENGINE[1], elf(machine, 1)),
        ];
        let runc = elf(machine, 3);
        let expected = [
            format!("{}  bin/containerd\n", sha(&elf(machine, 0))),
            format!("{}  bin/ctr\n", sha(&elf(machine, 1))),
            format!("{}  bin/containerd-shim-runc-v2\n", sha(&elf(machine, 2))),
            format!("{}  bin/runc\n", sha(&runc)),
        ]
        .concat();
        for _ in 0..2 {
            let (catalog, args) = inputs_for(dir.path(), arch, &archive(&entries), &runc);
            assert_eq!(inputs::receipt(&catalog, &args).unwrap(), expected);
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
            entries.reverse();
        }
    }
}

#[test]
fn offline_receipt_requires_both_pins_and_regular_files() {
    let dir = tempfile::tempdir().unwrap();
    let engine = archive(&ENGINE.map(|name| (name, elf(183, 0))));
    let runc = elf(183, 1);
    for (i, bytes) in [(1, &engine), (2, &runc)] {
        let (catalog, args) = inputs_for(dir.path(), "aarch64", &engine, &runc);
        let path = &args[i];
        fs::write(path, &bytes[..bytes.len() - 1]).unwrap();
        let error = inputs::receipt(&catalog, &args).unwrap_err();
        assert!(error.to_string().contains("bytes"), "{error}");
        let mut altered = bytes.clone();
        *altered.last_mut().unwrap() ^= 1;
        fs::write(path, altered).unwrap();
        let error = inputs::receipt(&catalog, &args).unwrap_err();
        assert!(error.to_string().contains("SHA-256"), "{error}");
        let moved = dir.path().join(format!("moved-{i}"));
        fs::write(path, bytes).unwrap();
        fs::rename(path, &moved).unwrap();
        symlink(moved, path).unwrap();
        assert!(inputs::receipt(&catalog, &args).is_err());
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn offline_receipt_checks_the_end_of_the_pinned_archive() {
    let dir = tempfile::tempdir().unwrap();
    let engine = archive(&ENGINE.map(|name| (name, elf(183, 0))));
    let mut broken = engine.clone();
    broken.pop();
    let mut duplicate = engine.clone();
    duplicate.extend(archive(&[("bin/ctr", elf(183, 1))]));
    for data in [broken, duplicate] {
        let (catalog, args) = inputs_for(dir.path(), "aarch64", &data, &elf(183, 2));
        assert!(inputs::receipt(&catalog, &args).is_err());
    }
}

#[test]
fn offline_receipt_refuses_incomplete_ambiguous_or_foreign_executables() {
    let dir = tempfile::tempdir().unwrap();
    let entries = ENGINE.map(|name| (name, elf(183, 0)));
    let runc = elf(183, 1);
    let refuses = |files: &[(&str, Vec<u8>)], runtime: &[u8]| {
        let (catalog, args) = inputs_for(dir.path(), "aarch64", &archive(files), runtime);
        assert!(inputs::receipt(&catalog, &args).is_err());
    };
    refuses(&entries[..2], &runc);
    let mut duplicate = entries.to_vec();
    duplicate.push(entries[1].clone());
    refuses(&duplicate, &runc);
    let mut wrong = entries.clone();
    wrong[1].1 = elf(62, 1);
    refuses(&wrong, &runc);
    refuses(&entries, &elf(62, 3));
    refuses(&entries, b"not an ELF");
    let (catalog, mut args) = inputs_for(dir.path(), "aarch64", &archive(&entries), &runc);
    assert!(inputs::receipt(&catalog, &args[..2]).is_err());
    args[0] = "x86_64".into();
    assert!(inputs::receipt(&catalog, &args).is_err());
    args[0] = "unknown".into();
    assert!(inputs::receipt(&catalog, &args).is_err());
}
