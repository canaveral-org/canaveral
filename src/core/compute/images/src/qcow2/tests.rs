use super::*;
use flate2::{Compression, write::DeflateEncoder};
use std::io::Write;

const CLUSTER: usize = 1 << 16;

pub(crate) enum Cluster<'a> {
    Absent,
    Zero,
    Plain(&'a [u8]),
    Packed(&'a [u8]),
}

/// Writes a small qcow2 file, version 3 with 64 KiB clusters, the way
/// publishers do. The last cluster may be shorter than the rest.
pub(crate) fn build(size: u64, clusters: &[Cluster<'_>]) -> Vec<u8> {
    let mut head = vec![0; CLUSTER];
    head[..4].copy_from_slice(&MAGIC);
    head[4..8].copy_from_slice(&3_u32.to_be_bytes());
    head[20..24].copy_from_slice(&16_u32.to_be_bytes());
    head[24..32].copy_from_slice(&size.to_be_bytes());
    head[36..40].copy_from_slice(&1_u32.to_be_bytes());
    head[40..48].copy_from_slice(&(CLUSTER as u64).to_be_bytes());
    head[100..104].copy_from_slice(&112_u32.to_be_bytes());
    let mut l1 = vec![0; CLUSTER];
    l1[..8].copy_from_slice(&((1 << 63) | (2 * CLUSTER as u64)).to_be_bytes());
    let mut l2 = vec![0; CLUSTER];
    let mut data = Vec::new();
    for (index, cluster) in clusters.iter().enumerate() {
        let offset = (3 * CLUSTER + data.len()) as u64;
        let entry = match cluster {
            Cluster::Absent => 0,
            Cluster::Zero => ZERO,
            Cluster::Plain(bytes) => {
                data.extend_from_slice(bytes);
                data.resize(data.len().next_multiple_of(CLUSTER), 0);
                (1 << 63) | offset
            }
            Cluster::Packed(bytes) => {
                let mut packer = DeflateEncoder::new(Vec::new(), Compression::best());
                packer.write_all(bytes).unwrap();
                packer.write_all(&vec![0; CLUSTER - bytes.len()]).unwrap();
                let packed = packer.finish().unwrap();
                let sectors = (packed.len() as u64).div_ceil(512) - 1;
                data.extend_from_slice(&packed);
                data.resize(data.len().next_multiple_of(CLUSTER), 0);
                COMPRESSED | (sectors << 54) | offset
            }
        };
        l2[index * 8..][..8].copy_from_slice(&entry.to_be_bytes());
    }
    [head, l1, l2, data].concat()
}

fn open(bytes: &[u8]) -> io::Result<Disk> {
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(bytes).unwrap();
    Disk::open(file, 1 << 30)
}

fn noise(seed: u32) -> Vec<u8> {
    (0..CLUSTER as u32 / 4)
        .flat_map(|at| (at.wrapping_mul(2_654_435_761) ^ seed).to_le_bytes())
        .collect()
}

#[test]
fn a_disk_comes_out_exactly_as_it_was_packed() {
    let (first, second) = (noise(1), noise(2));
    let size = (4 * CLUSTER + 1024) as u64;
    let bytes = build(
        size,
        &[
            Cluster::Plain(&first),
            Cluster::Absent,
            Cluster::Packed(&second),
            Cluster::Zero,
            Cluster::Packed(&first[..1024]),
        ],
    );
    let mut disk = open(&bytes).unwrap();
    let mut out = Vec::new();
    disk.read_to_end(&mut out).unwrap();
    let zero = vec![0; CLUSTER];
    assert_eq!(
        out,
        [(&*first), &zero, &second, &zero, &first[..1024]].concat()
    );
}

#[test]
fn a_file_that_names_other_files_or_unknown_features_is_refused() {
    let good = build(CLUSTER as u64, &[Cluster::Absent]);
    let refused = |at: usize, bytes: &[u8]| {
        let mut bad = good.clone();
        bad[at..at + bytes.len()].copy_from_slice(bytes);
        reason(&open(&bad).err().expect("refused"))
    };
    assert!(open(&good).is_ok());
    assert_eq!(
        refused(8, &4096_u64.to_be_bytes()),
        "it depends on another file"
    );
    assert_eq!(
        refused(72, &EXTERNAL_DATA.to_be_bytes()),
        "it depends on another file"
    );
    assert_eq!(
        refused(72, &CORRUPT.to_be_bytes()),
        "it is marked as damaged"
    );
    assert_eq!(
        refused(72, &(1_u64 << 4).to_be_bytes()),
        "it uses a qcow2 feature that is not supported"
    );
    assert_eq!(refused(32, &1_u32.to_be_bytes()), "it is encrypted");
    assert_eq!(
        refused(24, &(1_u64 << 40).to_be_bytes()),
        "its disk is larger than the limit"
    );
    assert_eq!(
        refused(24, &(1_u64 << 30).to_be_bytes()),
        "its tables do not cover the disk"
    );
    assert_eq!(
        refused(20, &30_u32.to_be_bytes()),
        "its cluster size is not valid"
    );
}

#[test]
fn a_damaged_part_is_an_error_and_not_zeros() {
    let first = noise(1);
    let mut bytes = build(CLUSTER as u64, &[Cluster::Packed(&first)]);
    bytes[3 * CLUSTER..][..64].fill(0xff);
    let mut disk = open(&bytes).unwrap();
    // Reading on after the error gives the error again.
    for _ in 0..2 {
        let error = disk.read_to_end(&mut Vec::new()).unwrap_err();
        assert_eq!(reason(&error), "part of it cannot be unpacked");
    }

    let bytes = build(CLUSTER as u64, &[Cluster::Plain(&first)]);
    let error = open(&bytes[..bytes.len() - 1])
        .unwrap()
        .read_to_end(&mut Vec::new())
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
}
