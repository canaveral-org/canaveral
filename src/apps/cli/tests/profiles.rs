//! Profiles and the shared sign-in, through the built command.

use axum::{
    http::{HeaderMap, StatusCode},
    routing::{delete, get, put},
    Json, Router,
};
use canaveral_sdk::{
    generate_credential,
    stored::{ProfileName, ProfileStore, SessionStore},
    ApiOrigin, CredentialKind,
};
use serde_json::{json, Value};
use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::{Arc, Mutex},
};

/// The state directory below a home directory, as the SDK finds it.
fn state(home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Canaveral Core/state")
    } else {
        home.join(".local/state/canaveral-core")
    }
}

fn token() -> String {
    generate_credential(CredentialKind::Session)
        .unwrap()
        .expose()
        .to_owned()
}

/// An API that signs in with `TOKEN` and knows only the latest session.
async fn serve(sessions: Arc<Mutex<Vec<String>>>) -> String {
    let issued = sessions.clone();
    let current = sessions;
    let signed_in = |headers: &HeaderMap, sessions: &Mutex<Vec<String>>| {
        let bearer = headers
            .get("authorization")?
            .to_str()
            .ok()?
            .strip_prefix("Bearer ")?;
        sessions
            .lock()
            .unwrap()
            .iter()
            .any(|token| token == bearer)
            .then_some(())
    };
    let routes = Router::new()
        .route(
            "/api/v1/auth/sessions/{id}",
            put(move || async move {
                let token = token();
                issued.lock().unwrap().push(token.clone());
                Json(json!({"token": token, "session": {"accountId": "a"}}))
            }),
        )
        .route(
            "/api/v1/me",
            get(move |headers: HeaderMap| async move {
                match signed_in(&headers, &current) {
                    Some(()) => (StatusCode::OK, Json(json!({"me": true}))),
                    None => (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({"code": "unauthenticated", "status": 401})),
                    ),
                }
            }),
        )
        .route(
            "/api/v1/auth/sessions/current",
            delete(|| async { StatusCode::NO_CONTENT }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    format!("http://{address}")
}

async fn canaveral(home: &Path, args: &[&str]) -> Output {
    let home = home.to_owned();
    let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_canaveral"))
            .args(["--output", "json"])
            .args(args)
            .env_clear()
            .env("HOME", home)
            .output()
            .unwrap()
    })
    .await
    .unwrap()
}

fn json(output: &Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn profiles_keep_a_sign_in_per_installation() {
    let home = tempfile::tempdir().unwrap();
    let sessions = Arc::new(Mutex::new(Vec::new()));
    let api = serve(sessions.clone()).await;
    let origin = ApiOrigin::new(api.parse().unwrap()).unwrap();
    let password = home.path().join("password");
    std::fs::write(&password, "secret\n").unwrap();
    std::fs::set_permissions(&password, std::fs::Permissions::from_mode(0o600)).unwrap();
    let password = password.to_str().unwrap();
    let account = "00000000-0000-0000-0000-000000000007";

    // The single session file of an earlier version moves into `default`.
    let legacy = token();
    sessions.lock().unwrap().push(legacy.clone());
    SessionStore::new(state(home.path()).join("session.json"))
        .save(&origin, &legacy)
        .unwrap();
    let whoami = canaveral(home.path(), &["--api", &api, "whoami"]).await;
    assert_eq!(json(&whoami), json!({"me": true}));
    assert!(!state(home.path()).join("session.json").exists());

    // Without a profile and without --api the CLI keeps its old default.
    let unnamed = canaveral(home.path(), &["whoami"]).await;
    assert_eq!(
        unnamed.status.code(),
        Some(2),
        "a session of another origin"
    );

    // A named profile keeps the origin and account of its sign-in.
    let login = [
        "--profile",
        "lab",
        "--api",
        &api,
        "login",
        account,
        "--password-file",
        password,
    ];
    json(&canaveral(home.path(), &login).await);
    let whoami = canaveral(home.path(), &["--profile", "lab", "whoami"]).await;
    assert_eq!(json(&whoami), json!({"me": true}));
    let profiles = ProfileStore::new(state(home.path()).join("profiles"));
    let names: Vec<_> = profiles
        .list()
        .unwrap()
        .into_iter()
        .map(|p| p.name)
        .collect();
    assert_eq!(
        names,
        [
            ProfileName::default_profile(),
            ProfileName::new("lab").unwrap()
        ]
    );
    let lab = profiles
        .get(&ProfileName::new("lab").unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(
        (lab.origin, lab.account.map(|id| id.to_string())),
        (origin.clone(), Some(account.into()))
    );

    // A sign-out forgets only the session it signed out, so another
    // program's newer sign-in to `lab` stays; the CLI then signs that out.
    let before = profiles.generation().unwrap();
    let lab = ProfileName::new("lab").unwrap();
    let newer = token();
    sessions.lock().unwrap().push(newer.clone());
    let signed_out = profiles.session(&lab).load(&origin).unwrap();
    profiles.session(&lab).save(&origin, &newer).unwrap();
    assert!(profiles.generation().unwrap() > before);
    assert!(!profiles.session(&lab).forget(&signed_out).unwrap());
    json(&canaveral(home.path(), &["--profile", "lab", "logout"]).await);
    assert!(profiles.session(&lab).load(&origin).is_err());

    // The profile itself stays, signed out, and other profiles are untouched.
    let whoami = canaveral(home.path(), &["--profile", "lab", "whoami"]).await;
    assert_eq!(whoami.status.code(), Some(3));
    let default = canaveral(home.path(), &["--api", &api, "whoami"]).await;
    assert_eq!(json(&default), json!({"me": true}));

    let invalid = canaveral(home.path(), &["--profile", "Lab", "whoami"]).await;
    assert_eq!(invalid.status.code(), Some(2));
    let both = canaveral(
        home.path(),
        &["--profile", "lab", "--session-file", "x", "whoami"],
    )
    .await;
    assert_eq!(both.status.code(), Some(2));
}

/// An API with one organisation and one project that keeps the paths it got.
async fn serve_places(paths: Arc<Mutex<Vec<String>>>) -> String {
    let routes = Router::new()
        .route(
            "/api/v1/auth/sessions/{id}",
            put(|| async { Json(json!({"token": token(), "session": {"accountId": "a"}})) }),
        )
        .fallback(move |uri: axum::http::Uri| async move {
            let path = uri.path().trim_start_matches("/api/v1").to_owned();
            let items = match path.as_str() {
                "/organisations" => json!([{"id": ORGANISATION, "name": "Acme"}]),
                path if path.ends_with("/projects") => json!([{"id": PROJECT, "name": "Shop"}]),
                _ => json!([]),
            };
            paths.lock().unwrap().push(path);
            Json(json!({"items": items, "nextCursor": null, "watchCursor": null}))
        });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    format!("http://{address}")
}

const ORGANISATION: &str = "00000000-0000-4000-8000-000000000001";
const PROJECT: &str = "00000000-0000-4000-8000-000000000002";

#[tokio::test(flavor = "multi_thread")]
async fn a_remembered_project_never_changes_what_member_and_work_are_about() {
    let home = tempfile::tempdir().unwrap();
    let paths = Arc::new(Mutex::new(Vec::new()));
    let api = serve_places(paths.clone()).await;
    let password = home.path().join("password");
    std::fs::write(&password, "secret\n").unwrap();
    std::fs::set_permissions(&password, std::fs::Permissions::from_mode(0o600)).unwrap();
    let password = password.to_str().unwrap();
    let run =
        async |words: &[&str]| canaveral(home.path(), &[&["--api", &api], words].concat()).await;
    let sign_in = async |account: &str| {
        let words = ["login", account, "--password-file", password];
        json(&run(&words).await);
    };

    sign_in("00000000-0000-4000-8000-000000000007").await;
    json(&run(&["use", "acme", "shop"]).await);
    let project = format!("/organisations/{ORGANISATION}/projects/{PROJECT}");
    for (words, about) in [
        (&["volume", "list"][..], format!("{project}/volumes")),
        // Without --project these are about more than one project.
        (
            &["member", "list"][..],
            format!("/organisations/{ORGANISATION}/members"),
        ),
    ] {
        json(&run(words).await);
        assert_eq!(paths.lock().unwrap().last(), Some(&about));
    }
    json(&run(&["work"]).await);
    let about = paths.lock().unwrap().last().unwrap().clone();
    assert!(!about.contains("organisations"), "{about}");

    // Another account on the same profile starts without a choice.
    sign_in("00000000-0000-4000-8000-000000000008").await;
    let refused = run(&["volume", "list"]).await;
    assert_eq!(refused.status.code(), Some(2));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shell_completes_commands_and_the_names_of_the_cluster() {
    let home = tempfile::tempdir().unwrap();
    let api = serve_places(Arc::default()).await;
    let password = home.path().join("password");
    std::fs::write(&password, "secret\n").unwrap();
    std::fs::set_permissions(&password, std::fs::Permissions::from_mode(0o600)).unwrap();
    let account = "00000000-0000-4000-8000-000000000007";
    let login = ["--api", &api, "login", account, "--password-file"];
    let login = [&login[..], &[password.to_str().unwrap()]].concat();
    json(&canaveral(home.path(), &login).await);

    // The script calls the program by its name, so it has to be on the PATH.
    let program = Path::new(env!("CARGO_BIN_EXE_canaveral"));
    let programs = home.path().join("bin");
    std::fs::create_dir(&programs).unwrap();
    std::os::unix::fs::symlink(program, programs.join("cvl")).unwrap();
    std::os::unix::fs::symlink(program, programs.join("canaveral")).unwrap();
    let path = format!("{}:/usr/bin:/bin", programs.display());
    // What bash gives a completion function when a person presses Tab. It
    // splits an address at its colons.
    let tab = |program: &str, words: &str| {
        let script = format!(
            r#"eval "$(canaveral completion bash)" || exit 1
               COMP_WORDS=({program} {words} "$1"); COMP_CWORD=$((${{#COMP_WORDS[@]}} - 1))
               COMP_TYPE=9
               _clap_complete_{program} {program} "$1"
               printf '%s\n' "${{COMPREPLY[@]}}""#
        );
        let (home, path, api) = (home.path().to_owned(), path.clone(), api.clone());
        async move |typed: &str| {
            let typed = typed.to_owned();
            let output = tokio::task::spawn_blocking(move || {
                Command::new("bash")
                    .args(["--norc", "-c", &script, "bash", &typed])
                    .env_clear()
                    .env("HOME", home)
                    .env("PATH", path)
                    .env("CANAVERAL_CORE_API", api)
                    .output()
                    .unwrap()
            });
            let output = output.await.unwrap();
            assert!(output.stderr.is_empty(), "{output:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        }
    };
    assert_eq!(tab("canaveral", "service")("del").await, "delete");
    assert_eq!(tab("cvl", "use")("").await, "Acme");
    assert_eq!(tab("cvl", "use Acme")("S").await, "Shop");
    assert_eq!(tab("cvl", "service -o Acme -p")("").await, "Shop");
    let options = tab("cvl", "service delete")("--v").await;
    assert_eq!(options, "--version");
    // Bash splits an option from its value at the `=`.
    assert_eq!(tab("cvl", "use --profile = default")("").await, "Acme");
    assert_eq!(
        tab("cvl", "service --organisation = Acme --project =")("S").await,
        "Shop"
    );
    // Signed out at that address, so there is no name and no error. The
    // options are what is left.
    let elsewhere = "--api http : //127.0.0.1 : 9 use";
    let left = tab("cvl", elsewhere)("").await;
    assert!(left.lines().all(|word| word.starts_with("--")), "{left}");
}

#[tokio::test(flavor = "multi_thread")]
async fn each_shell_gets_a_script_for_both_names() {
    let home = tempfile::tempdir().unwrap();
    for shell in ["bash", "zsh", "fish"] {
        let output = canaveral(home.path(), &["completion", shell]).await;
        assert!(output.status.success());
        let script = String::from_utf8(output.stdout).unwrap();
        for name in ["canaveral", "cvl"] {
            let call = format!("{name} -- ");
            let quoted = format!("\"{name}\" -- ");
            assert!(
                script.contains(&call) || script.contains(&quoted),
                "{script}"
            );
        }
        assert!(
            script.contains(&format!("CANAVERAL_COMPLETE=\"{shell}\""))
                || script.contains(&format!("CANAVERAL_COMPLETE={shell}"))
        );
    }
    let output = canaveral(home.path(), &["completion", "tcsh"]).await;
    assert_eq!(output.status.code(), Some(2));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_login_needs_no_account_id() {
    let home = tempfile::tempdir().unwrap();
    let sessions = Arc::new(Mutex::new(Vec::new()));
    let api = serve(sessions.clone()).await;
    let password = home.path().join("password");
    std::fs::write(&password, "secret\n").unwrap();
    std::fs::set_permissions(&password, std::fs::Permissions::from_mode(0o600)).unwrap();
    let password = password.to_str().unwrap();
    let login = async |api: &str, account: &[&str]| {
        let words = [
            &["--api", api, "login"],
            account,
            &["--password-file", password],
        ];
        canaveral(home.path(), &words.concat()).await
    };

    // Nobody signed in yet, so there is no account to choose, and nothing is sent.
    let refused = login(&api, &[]).await;
    assert_eq!(refused.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("account ID"));
    assert!(sessions.lock().unwrap().is_empty());

    json(&login(&api, &["00000000-0000-0000-0000-000000000007"]).await);
    json(&canaveral(home.path(), &["--api", &api, "logout"]).await);
    json(&login(&api, &[]).await);
    assert_eq!(sessions.lock().unwrap().len(), 2);
    let profiles = ProfileStore::new(state(home.path()).join("profiles"));
    let saved = profiles.get(&ProfileName::default_profile()).unwrap();
    let account = saved.unwrap().account.unwrap().to_string();
    assert_eq!(account, "00000000-0000-0000-0000-000000000007");

    // Another address is another cluster.
    let other = serve(sessions.clone()).await;
    assert_eq!(login(&other, &[]).await.status.code(), Some(2));
    assert_eq!(sessions.lock().unwrap().len(), 2);
}
