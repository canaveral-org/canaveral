//! The daemon alone, without the Console, so that the fixture of the phone SDK
//! can start it too. `CANAVERAL_CONSOLE_TEST_DAEMON` is its binary.

use std::{
    collections::VecDeque,
    fs,
    io::{BufRead, BufReader},
    net::SocketAddr,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{mpsc, Arc, Mutex},
    thread::{self, JoinHandle},
    time::Duration,
};

use canaveral_sdk::{
    types::{
        Account, Id, OrganisationPut, SessionCreated, SessionPut, SessionPutDelivery, SetupRedeem,
        SetupRedeemNewAccount,
    },
    CanaveralClient, Secret, Uuid,
};
use serde_json::Value;

const PASSWORD: &str = "Local Console integration fixture password";

/// A disposable control node on a loopback address, with its state in `work`.
/// Dropping it stops it.
pub struct Daemon {
    child: Child,
    output: Option<JoinHandle<()>>,
    recent: Arc<Mutex<VecDeque<String>>>,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(output) = self.output.take() {
            let _ = output.join();
        }
        if thread::panicking() {
            eprintln!("Recent daemon output:\n{}", self.diagnostics());
        }
    }
}

impl Daemon {
    pub fn start(work: &Path) -> (Self, SocketAddr) {
        Self::start_with(work, &[])
    }

    pub fn start_with(work: &Path, args: &[&str]) -> (Self, SocketAddr) {
        let binary = PathBuf::from(
            std::env::var_os("CANAVERAL_CONSOLE_TEST_DAEMON")
                .expect("daemon-integration requires CANAVERAL_CONSOLE_TEST_DAEMON"),
        );
        assert!(
            binary.is_absolute() && binary.is_file(),
            "expected an absolute path to the built canaverald"
        );
        fs::write(work.join("config.json"), "{}").unwrap();
        let child = Command::new(binary)
            .current_dir(work)
            .env_clear()
            // User-mode paths are computed before the explicit paths are applied.
            .env(
                "HOME",
                std::env::var_os("HOME").expect("the daemon requires HOME"),
            )
            .args([
                "--output=json",
                "serve",
                "--bind=127.0.0.1:0",
                "--config=config.json",
                "--state-dir=state",
                "--runtime-dir=run",
                "--control=true",
                "--host=false",
            ])
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start the test daemon");
        let mut daemon = Self {
            child,
            output: None,
            recent: Arc::default(),
        };
        let output = BufReader::new(daemon.child.stderr.take().unwrap());
        let recent = Arc::clone(&daemon.recent);
        let (ready, listener) = mpsc::channel();
        daemon.output = Some(thread::spawn(move || {
            let mut ready = Some(ready);
            for line in output.lines().map_while(Result::ok) {
                let mut recent = recent.lock().unwrap();
                if recent.len() == 12 {
                    recent.pop_front();
                }
                let record = serde_json::from_str::<Value>(&line).unwrap_or_default();
                recent.push_back(diagnostic(&record));
                let fields = &record["fields"];
                if fields["message"] == "control role listening" {
                    if let (Some(ready), Some(address)) = (
                        ready.take(),
                        fields["address"]
                            .as_str()
                            .and_then(|address| address.parse::<SocketAddr>().ok()),
                    ) {
                        let _ = ready.send(address);
                    }
                }
            }
        }));
        let address = listener
            .recv_timeout(Duration::from_secs(30))
            .unwrap_or_else(|error| {
                panic!(
                    "test daemon did not report its listener ({error})\n{}",
                    daemon.diagnostics()
                );
            });
        assert!(address.ip().is_loopback());
        (daemon, address)
    }

    pub fn diagnostics(&self) -> String {
        self.recent
            .lock()
            .unwrap()
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    }
}

// Only fixed messages and log levels can leave the pipe. Other messages
// and structured fields may contain credentials, including future fields.
fn diagnostic(record: &Value) -> String {
    if let Some(code) = record["code"].as_str() {
        let code = canaveral_sdk::ErrorCode::from(code);
        let code = match &code {
            canaveral_sdk::ErrorCode::Unknown(other) if other == "local_error" => "local_error",
            canaveral_sdk::ErrorCode::Unknown(other) if other == "network_error" => "network_error",
            canaveral_sdk::ErrorCode::Unknown(_) => "[unknown code]",
            known => known.as_str(),
        };
        return format!("EXIT {code}");
    }
    let level = match record["level"].as_str() {
        Some("ERROR") => "ERROR",
        Some("WARN") => "WARN",
        Some("INFO") => "INFO",
        Some("DEBUG") => "DEBUG",
        Some("TRACE") => "TRACE",
        _ => "OUTPUT",
    };
    let message = match record["fields"]["message"].as_str() {
        Some("control role listening") => "control role listening",
        Some("node enrolment listening") => "node enrolment listening",
        Some("could not write the operator setup credential file") => {
            "could not write the operator setup credential file"
        }
        Some("local mesh supervision stopped") => "local mesh supervision stopped",
        _ => "[message omitted]",
    };
    format!("{level} {message}")
}

/// Sets up an account with a one-time credential, and signs it in.
pub async fn set_up_account(client: &CanaveralClient, setup: &str, name: &str) -> (Id, Secret) {
    let account: Account = client
        .redeem_setup(SetupRedeem::SetupRedeemNewAccount(SetupRedeemNewAccount {
            token: setup.to_owned(),
            password: PASSWORD.into(),
            display_name: name.into(),
        }))
        .await
        .unwrap_or_else(|_| panic!("set up the fixture account"))
        .decode()
        .unwrap();
    let response: SessionCreated = client
        .sign_in(
            Uuid::new_v4(),
            SessionPut {
                account_id: account.id,
                password: PASSWORD.into(),
                delivery: SessionPutDelivery::Bearer,
            },
        )
        .await
        .unwrap_or_else(|_| panic!("sign in the fixture account"))
        .decode()
        .unwrap();
    let SessionCreated::BearerSession(session) = response else {
        panic!("expected a bearer session for the fixture account");
    };
    (account.id, Secret::new(session.token))
}

pub async fn create_organisation(operator: &CanaveralClient, owner: Id, name: &str) -> Id {
    let id = Uuid::new_v4();
    operator
        .create_organisation(
            id,
            OrganisationPut {
                first_owner_id: owner,
                name: name.into(),
                setup: None,
            },
        )
        .await
        .expect("create the fixture organisation");
    id
}
