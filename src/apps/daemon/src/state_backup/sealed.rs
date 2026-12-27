//! The encrypted backup file.
//!
//! ```text
//! magic (8) | header length (4, big endian) | header JSON | chunks
//! ```
//!
//! The header is readable without a key: it names the installation, the time
//! and the recovery key the backup is for. Every chunk authenticates it. Each
//! holds 64 KiB of the content, except the last, encrypted with
//! ChaCha20-Poly1305 under a key no other file uses. Its nonce counts the
//! chunks and marks the last one, so a file that was cut short, reordered or
//! changed does not open.

use canaveral_domain::BackupKeyRequest;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, CHACHA20_POLY1305};
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};
use zeroize::Zeroizing;

const MAGIC: &[u8; 8] = b"CNVBAK01";
const HEADER_LIMIT: u32 = 4096;
const CHUNK: usize = 64 * 1024;
const TAG: usize = 16;

/// What anybody holding the file can read.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Header {
    #[serde(with = "request")]
    pub(crate) request: BackupKeyRequest,
    /// The state format of the version that wrote it. An older version cannot
    /// restore it.
    pub(crate) state_format: u32,
}

mod request {
    use super::*;
    use serde::{de::Error, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(
        value: &BackupKeyRequest,
        out: S,
    ) -> Result<S::Ok, S::Error> {
        out.serialize_str(&value.encode())
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        input: D,
    ) -> Result<BackupKeyRequest, D::Error> {
        BackupKeyRequest::parse(&String::deserialize(input)?)
            .ok_or_else(|| D::Error::custom("invalid backup key request"))
    }
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

struct Cipher {
    key: LessSafeKey,
    header: Vec<u8>,
    chunk: u64,
}

impl Cipher {
    fn new(key: &[u8; 32], header: Vec<u8>) -> Self {
        Self {
            key: LessSafeKey::new(
                UnboundKey::new(&CHACHA20_POLY1305, key).expect("a 32-byte ChaCha20 key"),
            ),
            header,
            chunk: 0,
        }
    }

    fn nonce(&mut self, last: bool) -> Nonce {
        let mut nonce = [0; 12];
        nonce[..8].copy_from_slice(&self.chunk.to_be_bytes());
        nonce[11] = last.into();
        self.chunk += 1;
        Nonce::assume_unique_for_key(nonce)
    }
}

/// Encrypts what is written to it. Nothing is complete before [`Self::finish`].
pub(crate) struct Sealer<W> {
    out: W,
    cipher: Cipher,
    pending: Zeroizing<Vec<u8>>,
}

impl<W: Write> Sealer<W> {
    pub(crate) fn new(mut out: W, header: &Header, key: &[u8; 32]) -> io::Result<Self> {
        let json = serde_json::to_vec(header)?;
        let mut bytes = MAGIC.to_vec();
        bytes.extend((json.len() as u32).to_be_bytes());
        bytes.extend(json);
        out.write_all(&bytes)?;
        Ok(Self {
            out,
            cipher: Cipher::new(key, bytes),
            pending: Zeroizing::new(Vec::with_capacity(CHUNK + TAG)),
        })
    }

    fn seal(&mut self, last: bool) -> io::Result<()> {
        let nonce = self.cipher.nonce(last);
        let tag = self
            .cipher
            .key
            .seal_in_place_separate_tag(nonce, Aad::from(&self.cipher.header), &mut self.pending)
            .map_err(|_| io::Error::other("could not encrypt the backup"))?;
        self.out.write_all(&self.pending)?;
        self.out.write_all(tag.as_ref())?;
        self.pending.clear();
        Ok(())
    }

    pub(crate) fn finish(mut self) -> io::Result<W> {
        self.seal(true)?;
        self.out.flush()?;
        Ok(self.out)
    }
}

impl<W: Write> Write for Sealer<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        // A full chunk waits for more, because the last one is marked.
        if self.pending.len() == CHUNK {
            self.seal(false)?;
        }
        let count = bytes.len().min(CHUNK - self.pending.len());
        self.pending.extend_from_slice(&bytes[..count]);
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Read the header of a backup and leave `input` at its first chunk.
pub(crate) fn read_header(input: &mut impl Read) -> io::Result<(Header, Vec<u8>)> {
    let mut bytes = vec![0; MAGIC.len() + 4];
    input
        .read_exact(&mut bytes)
        .map_err(|_| invalid("this is not a Canaveral backup"))?;
    if !bytes.starts_with(MAGIC) {
        return Err(invalid("this is not a Canaveral backup"));
    }
    let size = u32::from_be_bytes(bytes[MAGIC.len()..].try_into().expect("four bytes"));
    if size > HEADER_LIMIT {
        return Err(invalid("the backup is damaged"));
    }
    let start = bytes.len();
    bytes.resize(start + size as usize, 0);
    input
        .read_exact(&mut bytes[start..])
        .map_err(|_| invalid("the backup is damaged"))?;
    let header =
        serde_json::from_slice(&bytes[start..]).map_err(|_| invalid("the backup is damaged"))?;
    Ok((header, bytes))
}

/// Decrypts a backup. Every byte it returns was authenticated, and it ends
/// without an error only at the true end of the file.
pub(crate) struct Opener<R> {
    input: R,
    cipher: Cipher,
    /// Read from the file, not yet decrypted. One byte more than a chunk
    /// tells whether another one follows.
    ahead: Vec<u8>,
    plain: Zeroizing<Vec<u8>>,
    at: usize,
    ended: bool,
}

impl<R: Read> Opener<R> {
    pub(crate) fn new(input: R, header: Vec<u8>, key: &[u8; 32]) -> Self {
        Self {
            input,
            cipher: Cipher::new(key, header),
            ahead: Vec::with_capacity(CHUNK + TAG + 1),
            plain: Zeroizing::new(Vec::new()),
            at: 0,
            ended: false,
        }
    }

    fn open(&mut self) -> io::Result<()> {
        let wanted = (CHUNK + TAG + 1 - self.ahead.len()) as u64;
        (&mut self.input)
            .take(wanted)
            .read_to_end(&mut self.ahead)?;
        let last = self.ahead.len() <= CHUNK + TAG;
        let rest = self.ahead.split_off(self.ahead.len().min(CHUNK + TAG));
        self.plain = Zeroizing::new(std::mem::replace(&mut self.ahead, rest));
        let nonce = self.cipher.nonce(last);
        let size = self
            .cipher
            .key
            .open_in_place(nonce, Aad::from(&self.cipher.header), &mut self.plain)
            .map_err(|_| {
                invalid(if self.cipher.chunk == 1 {
                    "the unlock code does not open this backup, or the backup is damaged"
                } else {
                    "the backup is damaged"
                })
            })?
            .len();
        self.plain.truncate(size);
        self.at = 0;
        self.ended = last;
        Ok(())
    }
}

impl<R: Read> Read for Opener<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.at == self.plain.len() {
            if self.ended {
                return Ok(0);
            }
            self.open()?;
        }
        let count = out.len().min(self.plain.len() - self.at);
        out[..count].copy_from_slice(&self.plain[self.at..self.at + count]);
        self.at += count;
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: [u8; 32] = [3; 32];

    fn header() -> Header {
        Header {
            request: BackupKeyRequest {
                installation_id: uuid::Uuid::from_u128(1),
                created_at: 2,
                ephemeral: [3; 32],
                recipient: [4; 32],
            },
            state_format: 5,
        }
    }

    fn seal(content: &[u8]) -> Vec<u8> {
        let mut sealer = Sealer::new(Vec::new(), &header(), &KEY).unwrap();
        sealer.write_all(content).unwrap();
        sealer.finish().unwrap()
    }

    fn open(mut file: &[u8], key: &[u8; 32]) -> io::Result<Vec<u8>> {
        let (found, bytes) = read_header(&mut file)?;
        assert_eq!(found, header());
        let mut content = Vec::new();
        Opener::new(file, bytes, key).read_to_end(&mut content)?;
        Ok(content)
    }

    #[test]
    fn opens_with_its_key_at_every_length_around_a_chunk() {
        for size in [0, 1, CHUNK - 1, CHUNK, CHUNK + 1, 2 * CHUNK, 2 * CHUNK + 7] {
            let content: Vec<u8> = (0..size).map(|at| at as u8).collect();
            let file = seal(&content);
            assert_eq!(open(&file, &KEY).unwrap(), content, "{size}");
            assert!(open(&file, &[9; 32]).is_err());
        }
    }

    #[test]
    fn a_changed_cut_or_reordered_file_does_not_open() {
        let content = vec![7; 2 * CHUNK + 7];
        let file = seal(&content);
        let start = file.len() - (2 * (CHUNK + TAG) + 7 + TAG);
        // The header is authenticated, so the time a restore uses is too.
        let mut dated = file.clone();
        let format = file.windows(3).position(|at| at == b":5}").unwrap();
        dated[format + 1] = b'6';
        let (_, bytes) = read_header(&mut dated.as_slice()).unwrap();
        let mut opener = Opener::new(&dated[start..], bytes, &KEY);
        assert!(opener.read_to_end(&mut Vec::new()).is_err());

        for cut in [
            file.len() - 1,
            // Exactly between two chunks, where only the mark tells.
            start + 2 * (CHUNK + TAG),
            start + CHUNK + TAG,
            start,
        ] {
            assert!(open(&file[..cut], &KEY).is_err(), "{cut}");
        }
        let mut longer = file.clone();
        longer.push(0);
        assert!(open(&longer, &KEY).is_err());
        let mut swapped = file[..start].to_vec();
        swapped.extend(&file[start + CHUNK + TAG..start + 2 * (CHUNK + TAG)]);
        swapped.extend(&file[start..start + CHUNK + TAG]);
        swapped.extend(&file[start + 2 * (CHUNK + TAG)..]);
        assert!(open(&swapped, &KEY).is_err());
        assert!(!file.windows(16).any(|bytes| bytes == [7; 16]));
        assert!(read_header(&mut b"something else entirely".as_slice()).is_err());
    }
}
