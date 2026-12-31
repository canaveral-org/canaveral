use flate2::bufread::GzDecoder;
use rustix::fs::{Mode, OFlags, open};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    fmt::Write,
    fs::File,
    io::{self, Read},
    path::Path,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const ENGINE: [&str; 3] = ["bin/containerd", "bin/ctr", "bin/containerd-shim-runc-v2"];

#[derive(Deserialize)]
struct Catalog {
    aarch64: [Pin; 2],
    x86_64: [Pin; 2],
}

#[derive(Deserialize)]
struct Pin {
    name: String,
    bytes: u64,
    sha256: String,
}

impl Pin {
    // Hash and inspect the same bounded snapshot. Never reopen the path or
    // feed unverified bytes to gzip or tar.
    fn read(&self, path: &Path) -> Result<Vec<u8>> {
        let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
        let file = File::from(
            open(path, flags, Mode::empty())
                .map_err(|error| format!("cannot open {} input: {error}", self.name))?,
        );
        let meta = file.metadata()?;
        if !meta.is_file() || meta.len() != self.bytes {
            return Err(format!(
                "expected {} bytes in a regular {} file",
                self.bytes, self.name
            )
            .into());
        }
        let mut bytes = Vec::with_capacity(self.bytes.try_into()?);
        file.take(self.bytes + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 != self.bytes
            || format!("{:x}", Sha256::digest(&bytes)) != self.sha256
        {
            return Err(format!("{} does not match the pinned SHA-256", self.name).into());
        }
        Ok(bytes)
    }
}

// Inspect the target even when cross-building. Never execute the input.
fn elf_header(name: &str, machine: u16, mut input: impl Read) -> Result<[u8; 64]> {
    let mut header = [0; 64];
    input
        .read_exact(&mut header)
        .map_err(|error| format!("cannot read {name} ELF header: {error}"))?;
    if &header[..7] != b"\x7fELF\x02\x01\x01"
        || !matches!(u16::from_le_bytes([header[16], header[17]]), 2 | 3)
        || header[18..20] != machine.to_le_bytes()
        || header[20..24] != 1_u32.to_le_bytes()
        || header[52..54] != 64_u16.to_le_bytes()
    {
        return Err(format!("{name} has the wrong ELF header for the target").into());
    }
    Ok(header)
}

pub(crate) fn receipt(catalog: &str, args: &[OsString]) -> Result<String> {
    let [arch, engine_path, runc_path] = args else {
        return Err("usage: verify-runtime-inputs <aarch64|x86_64> CONTAINERD.tar.gz RUNC".into());
    };
    let pins: Catalog = serde_json::from_str(catalog)?;
    let (machine, [engine, runc]) = match arch.to_str() {
        Some("aarch64") => (183, pins.aarch64),
        Some("x86_64") => (62, pins.x86_64),
        _ => return Err("expected target architecture aarch64 or x86_64".into()),
    };
    if engine.name != "containerd" || runc.name != "runc" {
        return Err("expected containerd and runc pins in that order".into());
    }
    let archive = engine.read(Path::new(engine_path))?;
    let runtime = runc.read(Path::new(runc_path))?;
    elf_header("bin/runc", machine, &*runtime)?;

    // The upstream archive includes other programs. Only the exact three
    // members used by the worker enter the receipt, in fixed order.
    let mut digests = [None, None, None];
    let mut tar = tar::Archive::new(GzDecoder::new(&*archive));
    for entry in tar.entries()? {
        let mut entry = entry?;
        let path = entry.path_bytes();
        let Some(i) = ENGINE.iter().position(|name| path == name.as_bytes()) else {
            continue;
        };
        let name = ENGINE[i];
        if digests[i].is_some() || !entry.header().entry_type().is_file() {
            return Err(format!("expected a single regular {name}").into());
        }
        let mut hash = Sha256::new();
        let header = elf_header(name, machine, &mut entry)?;
        hash.update(header);
        if io::copy(&mut entry, &mut hash)? + header.len() as u64 != entry.size() {
            return Err(format!("incomplete {name}").into());
        }
        digests[i] = Some(format!("{:x}", hash.finalize()));
    }
    // tar stops at its first zero block. Consume the remaining padding to
    // check the gzip trailer, and refuse a second archive or hidden entries.
    let mut gzip = tar.into_inner();
    let mut padding = [0; 4096];
    loop {
        let n = gzip.read(&mut padding)?;
        if n == 0 {
            break;
        }
        if padding[..n].iter().any(|byte| *byte != 0) {
            return Err("unexpected data after the containerd tar".into());
        }
    }
    if !gzip.into_inner().is_empty() {
        return Err("unexpected data after the containerd gzip stream".into());
    }

    let mut result = String::new();
    for (name, digest) in ENGINE.into_iter().zip(digests) {
        let digest = digest.ok_or_else(|| format!("missing {name}"))?;
        writeln!(result, "{digest}  {name}")?;
    }
    writeln!(result, "{}  bin/runc", runc.sha256)?;
    Ok(result)
}
