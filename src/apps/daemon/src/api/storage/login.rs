//! Makes the login of an application that is connected to a PostgreSQL
//! database. The password exists here only until it is sealed.

use super::*;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use canaveral_domain::{Database, DatabaseCredentials, NewSecret, DATABASE_USER};
use ring::{digest, hmac, pbkdf2, rand::SecureRandom};
use std::num::NonZeroU32;

const PASSWORD_BYTES: usize = 32;
const SALT_BYTES: usize = 16;
/// PostgreSQL's own default. More would not help: nobody guesses a random
/// password of this length.
const ITERATIONS: u32 = 4096;

fn random<const N: usize>() -> Result<Zeroizing<[u8; N]>, ErrorCode> {
    let mut bytes = Zeroizing::new([0; N]);
    ring::rand::SystemRandom::new()
        .fill(bytes.as_mut())
        .map_err(|_| ErrorCode::Internal)?;
    Ok(bytes)
}

/// What PostgreSQL stores for a SCRAM-SHA-256 password (RFC 5803).
fn verifier(password: &str, salt: &[u8]) -> String {
    let mut salted = Zeroizing::new([0; digest::SHA256_OUTPUT_LEN]);
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA256,
        NonZeroU32::new(ITERATIONS).expect("a fixed count above zero"),
        salt,
        password.as_bytes(),
        salted.as_mut(),
    );
    let key = hmac::Key::new(hmac::HMAC_SHA256, salted.as_ref());
    let client = hmac::sign(&key, b"Client Key");
    let stored = digest::digest(&digest::SHA256, client.as_ref());
    let server = hmac::sign(&key, b"Server Key");
    format!(
        "SCRAM-SHA-256${ITERATIONS}:{}${}:{}",
        STANDARD.encode(salt),
        STANDARD.encode(stored),
        STANDARD.encode(server)
    )
}

/// A new random login for the application that `database` is given to.
pub async fn database_credentials(
    custody: &dyn SecretCustody,
    database: &Database,
    operation_id: Uuid,
) -> Result<DatabaseCredentials, ErrorCode> {
    let launch = postgresql_launch();
    let port = launch.port.port;
    let password = Zeroizing::new(URL_SAFE_NO_PAD.encode(random::<PASSWORD_BYTES>()?.as_ref()));
    let verifier = verifier(&password, random::<SALT_BYTES>()?.as_ref());
    // The password has only characters that a URL takes as they are.
    let url = Zeroizing::new(format!(
        "postgresql://{DATABASE_USER}:{}@{}:{port}/{DATABASE_USER}",
        password.as_str(),
        canaveral_domain::database_address(&database.spec.name)
    ));
    let seal = async |value: &str| -> Result<NewSecret, ErrorCode> {
        let id = Uuid::new_v4();
        let intent = SecretIntent {
            project: database.project,
            secret_id: id,
            operation_id,
            revision: 1,
            name: None,
            value: value.as_bytes(),
        };
        // The fingerprint of the request comes from what the caller asked.
        let (sealed, _) = custody.seal(intent).await?;
        Ok(NewSecret { id, sealed })
    };
    Ok(DatabaseCredentials {
        user: DATABASE_USER.into(),
        database: DATABASE_USER.into(),
        password: seal(&password).await?,
        url: seal(&url).await?,
        verifier,
        launch,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The password and salt of the example in RFC 7677. The keys were
    /// calculated from them with another implementation.
    #[test]
    fn the_verifier_is_the_one_postgresql_expects() {
        let salt = STANDARD.decode("W22ZaJ0SNY7soEsUEjb6gQ==").unwrap();
        assert_eq!(
            verifier("pencil", &salt),
            "SCRAM-SHA-256$4096:W22ZaJ0SNY7soEsUEjb6gQ==\
             $WG5d8oPm3OtcPnkdi4Uo7BkeZkBFzpcXkuLmtbsT4qY=\
             :wfPLwcE6nTWhTAmQ7tl2KeoiWGPlZqQxSrmfPwDl2dU="
        );
    }

    #[test]
    fn a_password_is_new_every_time() {
        assert_ne!(
            *random::<PASSWORD_BYTES>().unwrap(),
            *random::<PASSWORD_BYTES>().unwrap()
        );
    }
}
