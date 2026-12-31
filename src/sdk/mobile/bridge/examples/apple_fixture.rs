#[path = "../../../../apps/console/tests/common/daemon/process.rs"]
mod daemon;

use std::io::{self, Write as _};

use canaveral_sdk::{
    types::{AppIcon, AppTarget, AppTargetPort, AppTile, ProjectPut},
    ApiOrigin, Body, CanaveralClient, ClientOptions, Credentials, Secret, Uuid,
};
use serde_json::json;

#[path = "support/tls.rs"]
mod tls;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let directory = tempfile::tempdir().expect("create the fixture directory");
    let (daemon, address) = daemon::Daemon::start(directory.path());
    let origin = format!("http://{address}");
    let client = CanaveralClient::new(ClientOptions::new(
        ApiOrigin::new(origin.parse().unwrap()).unwrap(),
        Credentials::anonymous(),
    ))
    .unwrap();
    let setup = Secret::new(
        std::fs::read_to_string(directory.path().join("state/operator-setup.token")).unwrap(),
    );
    let (account, token) =
        daemon::set_up_account(&client, setup.expose(), "Fixture operator").await;
    let client = client.with_credentials(Credentials::bearer(token.expose().to_owned()).unwrap());
    let organisation = daemon::create_organisation(&client, account, "Fixture organisation").await;
    let project = Uuid::new_v4();
    client
        .create_project(
            organisation,
            project,
            ProjectPut {
                first_owner_id: account,
                name: "Fixture project".into(),
            },
        )
        .await
        .expect("create the fixture project");
    let service = Uuid::new_v4();
    client.create_service(organisation, project, service, Body::raw(json!({
        "spec": {
            "schemaVersion": 1, "name": "board",
            "workload": { "kind": "service", "config": {
                "architecture": "aarch64", "replicas": 1,
                "containers": [{
                    "name": "web", "image": {"id": Uuid::from_u128(0xa1_0022)},
                    "resources": {"cpuMillicores": 100, "memoryBytes": 0, "diskBytes": 0, "gpuMemoryBytes": 0},
                    "ports": [{"name": "http", "port": 8080, "clients": true}], "restartPolicy": "never",
                    "volumes": [], "secrets": []
                }],
                "stopped": false, "internetAccess": false
            }}
        }
    }))).await.expect("create the fixture service");
    client
        .show_app(
            organisation,
            project,
            service,
            AppTile {
                name: "Fixture board".into(),
                description: "A private project app".into(),
                icon: AppIcon::App,
                opens: AppTarget::Port(AppTargetPort {
                    kind: "port".into(),
                    port: "http".into(),
                }),
            },
        )
        .await
        .expect("show the fixture app");
    let tls = if let Ok(ip) = std::env::var("CANAVERAL_FIXTURE_TLS_IP") {
        Some(tls::fixture(address, ip.parse().expect("fixture listener IP")).await)
    } else {
        None
    };
    let (tls_origin, link) = tls.as_ref().map_or_else(
        || (String::new(), String::new()),
        |(address, link, _)| (address.clone(), link.to_string()),
    );
    println!("{origin} {account} {organisation} {project} {service} {tls_origin} {link}");
    io::stdout().flush().unwrap();
    let mut stop = String::new();
    tokio::task::spawn_blocking(move || {
        let _ = io::stdin().read_line(&mut stop);
    })
    .await
    .unwrap();
    if let Some((_, _, proxy)) = tls {
        proxy.abort();
    }
    drop(daemon);
}
