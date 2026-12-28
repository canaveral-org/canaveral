//! Downloads of release files that Canaveral pins by digest.

use crate::Error;
use reqwest::{redirect::Policy, Client, Response, StatusCode};
use std::{fs::File, io::Write};

/// Release hosts send a client on to their storage.
const MAX_REDIRECTS: usize = 3;

/// Download at most `limit` bytes into `file`. The caller checks the digest.
pub async fn download(url: &str, limit: u64, file: &mut File) -> Result<(), Error> {
    let client = Client::builder()
        .use_rustls_tls()
        .tls_built_in_root_certs(false)
        .tls_built_in_native_certs(true)
        .https_only(true)
        .redirect(Policy::limited(MAX_REDIRECTS))
        .no_proxy()
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .build()
        .map_err(|_| Error::Origin)?;
    let response = client.get(url).send().await.map_err(|_| Error::Origin)?;
    save(response, limit, file).await
}

async fn save(mut response: Response, limit: u64, file: &mut File) -> Result<(), Error> {
    if response.status() != StatusCode::OK {
        return Err(Error::Origin);
    }
    let mut left = limit;
    while let Some(chunk) = response.chunk().await.map_err(|_| Error::Origin)? {
        left = left
            .checked_sub(chunk.len() as u64)
            .ok_or(Error::Oversize)?;
        file.write_all(&chunk)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Seek};

    #[tokio::test]
    async fn a_release_file_is_saved_only_within_its_limit() {
        for (status, limit, expected) in [
            (StatusCode::OK, 3, Ok(())),
            (StatusCode::OK, 2, Err(Error::Oversize)),
            (StatusCode::NOT_FOUND, 3, Err(Error::Origin)),
        ] {
            let response = http::Response::builder()
                .status(status)
                .body(&b"abc"[..])
                .unwrap();
            let mut file = tempfile::tempfile().unwrap();
            assert_eq!(save(response.into(), limit, &mut file).await, expected);
            let mut saved = String::new();
            file.rewind().unwrap();
            file.read_to_string(&mut saved).unwrap();
            assert_eq!(saved, if expected.is_ok() { "abc" } else { "" });
        }
    }
}
