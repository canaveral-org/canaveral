//! Whether the server takes connections.

use canaveral_plugin::State;

/// The startup packet for a user that must give a password. The server
/// answers with its request for one, and logs nothing when the connection
/// ends there.
pub(crate) fn hello() -> Vec<u8> {
    let mut body = 196_608_u32.to_be_bytes().to_vec();
    body.extend(b"user\0health\0database\0postgres\0\0");
    let length = u32::try_from(body.len() + 4).expect("short packet");
    [length.to_be_bytes().to_vec(), body].concat()
}

/// `pg_isready`'s rule: any answer but "starting up", "shutting down" or
/// "recovering" counts, also a refusal of this user.
pub(crate) fn state(reply: &[u8]) -> Option<State> {
    const MAX_REPLY: usize = 4096;
    let (kind, rest) = reply.split_first()?;
    match kind {
        b'R' => Some(State::Healthy),
        b'E' => {
            let length = u32::from_be_bytes(rest.get(..4)?.try_into().ok()?) as usize;
            if !(4..=MAX_REPLY).contains(&length) {
                return Some(State::Failed);
            }
            let fields = rest.get(4..length)?;
            let code = fields
                .split(|byte| *byte == 0)
                .find_map(|field| field.strip_prefix(b"C"));
            Some(match code {
                // Starting, stopping and recovering share one code.
                Some(b"57P03") => State::Starting,
                Some(_) => State::Healthy,
                None => State::Failed,
            })
        }
        _ => Some(State::Failed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_is_ready_only_when_it_takes_connections() {
        let error = |code: &str| {
            let fields = format!("SFATAL\0VFATAL\0C{code}\0Mtext\0\0");
            let length = u32::try_from(fields.len() + 4).unwrap().to_be_bytes();
            [b"E".as_slice(), &length, fields.as_bytes()].concat()
        };
        assert_eq!(state(b"R\0\0\0\x17"), Some(State::Healthy));
        assert_eq!(state(&error("57P03")), Some(State::Starting));
        assert_eq!(state(&error("28000")), Some(State::Healthy));
        assert_eq!(state(b"HTTP/1.1 400"), Some(State::Failed));
        assert_eq!(state(b"E\xff\xff\xff\xff"), Some(State::Failed));
        let whole = error("57P03");
        for cut in 0..whole.len() {
            assert_eq!(state(&whole[..cut]), None, "{cut}");
        }
        let hello = hello();
        assert_eq!(
            hello[..4],
            u32::try_from(hello.len()).unwrap().to_be_bytes()
        );
        assert!(hello.ends_with(b"\0\0"));
    }
}
