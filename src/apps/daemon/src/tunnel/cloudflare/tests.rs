use super::*;
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::State,
    http::Request,
    response::IntoResponse,
};
use hyper::StatusCode;
use std::sync::{Arc, Mutex};
use tokio::{net::TcpListener, task::JoinHandle};
use transport::Client;

pub(crate) const ACCOUNT: &str = "11111111111111111111111111111111";
pub(crate) const ZONE: &str = "22222222222222222222222222222222";
const RECORD: &str = "33333333333333333333333333333333";
const HOST: &str = "app.example.com";
pub(crate) const KEY: &str = "fixture-provider-key";
const TOKEN: &str = "fixture-connector-token";

#[derive(Default)]
struct StandIn {
    tunnel: Option<Value>,
    record: Option<Value>,
    other_records: Vec<Value>,
    competing_create: bool,
    null_connections: bool,
    routes: Option<Value>,
    connections: usize,
    rotation: Option<[u8; 32]>,
    rotations: usize,
    lose: Option<Method>,
    retry_after: Option<u64>,
    readonly: bool,
    created: usize,
    calls: Vec<String>,
}

pub(crate) struct Fixture {
    state: Arc<Mutex<StandIn>>,
    provider: Cloudflare,
    server: JoinHandle<()>,
    base: String,
}

impl Fixture {
    pub(crate) async fn up() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/client/v4", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(StandIn::default()));
        let router = Router::new().fallback(simulate).with_state(state.clone());
        let server = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        Self {
            state,
            server,
            provider: Cloudflare {
                api: Client::fixture(base.clone(), Zeroizing::new(KEY.into())),
                account: ACCOUNT.into(),
                zone: ZONE.into(),
                key_kind: KeyKind::Account,
            },
            base,
        }
    }

    pub(crate) fn client(
        &self,
        account: &canaveral_domain::tunnel::TunnelAccount,
        key: Zeroizing<String>,
    ) -> Result<Cloudflare, Error> {
        Ok(Cloudflare {
            api: Client::fixture(self.base.clone(), key),
            account: account.account_id.clone(),
            zone: account.zone_id.clone(),
            key_kind: KeyKind::Account,
        })
    }

    pub(crate) fn names_at_provider(&self) -> (Value, Value) {
        let state = self.state.lock().unwrap();
        (
            state.routes.clone().unwrap_or_default(),
            state.record.clone().unwrap_or_default(),
        )
    }

    fn change(&self, f: impl FnOnce(&mut StandIn)) {
        f(&mut self.state.lock().unwrap());
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn simulate(
    State(state): State<Arc<Mutex<StandIn>>>,
    request: Request<Body>,
) -> impl IntoResponse {
    let (parts, body) = request.into_parts();
    let content = to_bytes(body, 65536).await.unwrap();
    let body = serde_json::from_slice::<Value>(&content).unwrap_or_default();
    let mut state = state.lock().unwrap();
    let method = parts.method;
    let path = parts.uri.path().strip_prefix("/client/v4").unwrap();
    let query = parts.uri.query().unwrap_or_default();
    state.calls.push(format!("{method} {path}?{query}"));
    let ok = |value, pages| {
        (
            StatusCode::OK,
            Json(json!({ "success": true, "result": value, "result_info": { "total_pages": pages } })),
        )
            .into_response()
    };
    let reject = |status| {
        (
            status,
            Json(json!({ "success": false, "errors": [{"message": KEY}] })),
        )
            .into_response()
    };
    if parts.headers["authorization"].as_bytes() != format!("Bearer {KEY}").as_bytes() {
        return reject(StatusCode::UNAUTHORIZED);
    }
    if let Some(seconds) = state.retry_after.take() {
        let mut response = reject(StatusCode::TOO_MANY_REQUESTS);
        response
            .headers_mut()
            .insert("retry-after", seconds.to_string().parse().unwrap());
        return response;
    }
    if state.readonly && method != Method::GET {
        return reject(StatusCode::FORBIDDEN);
    }
    let tunnels = format!("/accounts/{ACCOUNT}/cfd_tunnel");
    let records = format!("/zones/{ZONE}/dns_records");
    let id = Uuid::from_u128(123);
    let managed = format!("{tunnels}/{id}");
    let result =
        if path == format!("/accounts/{ACCOUNT}/tokens/verify") || path == "/user/tokens/verify" {
            json!({ "status": "active" })
        } else if path == format!("/zones/{ZONE}") {
            json!({ "name": "example.com", "account": { "id": ACCOUNT } })
        } else if path == tunnels && method == Method::GET {
            json!(
                state
                    .tunnel
                    .iter()
                    .filter(|row| {
                        !query.contains("name=") || query.contains(row["name"].as_str().unwrap())
                    })
                    .collect::<Vec<_>>()
            )
        } else if path == tunnels && method == Method::POST && state.tunnel.is_none() {
            assert_eq!(body["config_src"], "cloudflare");
            state.tunnel =
                Some(json!({ "id": id, "name": body["name"], "config_src": body["config_src"] }));
            state.created += 1;
            json!({ "id": id, "token": TOKEN })
        } else if path == managed && method == Method::GET {
            let Some(tunnel) = &state.tunnel else {
                return reject(StatusCode::NOT_FOUND);
            };
            tunnel.clone()
        } else if path == managed && method == Method::PATCH {
            let Some(tunnel) = &state.tunnel else {
                return reject(StatusCode::NOT_FOUND);
            };
            let tunnel = tunnel.clone();
            let Some(secret) = body["tunnel_secret"]
                .as_str()
                .and_then(|value| STANDARD.decode(value).ok())
            else {
                return reject(StatusCode::BAD_REQUEST);
            };
            if secret.len() != 32 {
                return reject(StatusCode::BAD_REQUEST);
            }
            let fingerprint: [u8; 32] = ring::digest::digest(&ring::digest::SHA256, &secret)
                .as_ref()
                .try_into()
                .unwrap();
            if state.rotation.replace(fingerprint) != Some(fingerprint) {
                state.rotations += 1;
            }
            tunnel
        } else if path == managed && method == Method::DELETE {
            if state.connections != 0 {
                return reject(StatusCode::BAD_REQUEST);
            }
            state.tunnel = None;
            json!({ "id": id })
        } else if path == format!("{managed}/token") && method == Method::GET {
            json!(TOKEN)
        } else if path == format!("{managed}/configurations") && method == Method::PUT {
            state.routes = Some(body);
            json!({ "tunnel_id": id })
        } else if path == format!("{managed}/connections") && method == Method::GET {
            if state.null_connections {
                Value::Null
            } else {
                json!(vec![json!({"id": "connector"}); state.connections])
            }
        } else if path == format!("{managed}/connections") && method == Method::DELETE {
            state.connections = 0;
            json!([])
        } else if path == records && method == Method::GET {
            let query: std::collections::BTreeMap<_, _> =
                url::form_urlencoded::parse(query.as_bytes()).collect();
            let page: usize = query
                .get("page")
                .and_then(|value| value.parse().ok())
                .unwrap_or(1);
            let per_page: usize = query
                .get("per_page")
                .and_then(|value| value.parse().ok())
                .unwrap_or(50);
            let rows: Vec<_> = state
                .other_records
                .iter()
                .chain(state.record.iter())
                .filter(|row| {
                    query
                        .get("name.exact")
                        .is_none_or(|name| row["name"] == name.as_ref())
                })
                .collect();
            return ok(
                json!(
                    rows.iter()
                        .skip((page - 1) * per_page)
                        .take(per_page)
                        .collect::<Vec<_>>()
                ),
                rows.len().div_ceil(per_page),
            );
        } else if path == records && method == Method::POST && state.record.is_none() {
            let mut record = body;
            record["id"] = json!(RECORD);
            state.record = Some(record.clone());
            state.created += 1;
            if std::mem::take(&mut state.competing_create) {
                return reject(StatusCode::CONFLICT);
            }
            record
        } else if path == format!("{records}/{RECORD}") && method == Method::GET {
            let Some(record) = &state.record else {
                return reject(StatusCode::NOT_FOUND);
            };
            record.clone()
        } else if path == format!("{records}/{RECORD}") && method == Method::DELETE {
            state.record = None;
            json!({ "id": RECORD })
        } else {
            return reject(StatusCode::BAD_REQUEST);
        };
    if state.lose.as_ref() == Some(&method) {
        state.lose = None;
        return reject(StatusCode::BAD_GATEWAY);
    }
    ok(result, 1)
}

fn intent() -> Intent {
    Intent {
        nonce: Uuid::new_v4(),
        id: None,
    }
}

#[tokio::test]
async fn lost_create_and_delete_answers_reconcile_owned_objects() {
    let fixture = Fixture::up().await;
    let provider = &fixture.provider;
    let mut tunnel = intent();
    let mut record = intent();
    fixture.change(|state| state.lose = Some(Method::POST));
    assert_eq!(
        provider.ensure_tunnel(&tunnel).await,
        Err(Error::Unavailable)
    );
    tunnel.id = Some(provider.ensure_tunnel(&tunnel).await.unwrap());
    assert!(provider.token(&tunnel).await.is_ok());
    fixture.change(|state| state.lose = Some(Method::POST));
    assert_eq!(
        provider.ensure_dns(&tunnel, &record, HOST).await,
        Err(Error::Unavailable)
    );
    record.id = Some(provider.ensure_dns(&tunnel, &record, HOST).await.unwrap());
    fixture.change(|state| {
        assert_eq!(state.created, 2);
        state.lose = Some(Method::DELETE);
    });
    assert_eq!(
        provider.remove_dns(&tunnel, &record, HOST).await,
        Err(Error::Unavailable)
    );
    provider.remove_dns(&tunnel, &record, HOST).await.unwrap();
    fixture.change(|state| state.lose = Some(Method::DELETE));
    assert_eq!(
        provider.remove_tunnel(&tunnel).await,
        Err(Error::Unavailable)
    );
    provider.remove_tunnel(&tunnel).await.unwrap();
}

#[tokio::test]
async fn refuses_foreign_dns_and_tunnels_and_preserves_changed_records() {
    let fixture = Fixture::up().await;
    let provider = &fixture.provider;
    let mut tunnel = intent();
    tunnel.id = Some(provider.ensure_tunnel(&tunnel).await.unwrap());
    let wrong = Intent {
        nonce: Uuid::new_v4(),
        id: tunnel.id.clone(),
    };
    assert_eq!(
        provider.remove_tunnel(&wrong).await,
        Err(Error::ForeignTunnel)
    );
    let mut owned = intent();
    owned.id = Some(provider.ensure_dns(&tunnel, &owned, HOST).await.unwrap());
    let foreign = intent();
    assert_eq!(
        provider.ensure_dns(&tunnel, &foreign, HOST).await,
        Err(Error::HostnameOccupied)
    );
    provider.remove_dns(&tunnel, &foreign, HOST).await.unwrap();
    fixture.change(|state| state.record.as_mut().unwrap()["name"] = json!("renamed.example.com"));
    assert_eq!(
        provider.remove_dns(&tunnel, &owned, HOST).await,
        Err(Error::RecordChanged)
    );
    fixture.change(|state| {
        assert!(state.tunnel.is_some());
        assert!(state.record.is_some());
        assert_eq!(state.created, 2);
    });
}

#[tokio::test]
async fn reports_retry_and_key_actions_and_waits_for_connections() {
    let mut fixture = Fixture::up().await;
    fixture.provider.check_key().await.unwrap();
    fixture.provider.key_kind = KeyKind::User;
    let provider = &fixture.provider;
    provider.check_key().await.unwrap();
    let mut tunnel = intent();
    for (header, expected) in [(19, 19), (u64::MAX, 600)] {
        fixture.change(|state| state.retry_after = Some(header));
        assert_eq!(
            provider
                .ensure_tunnel(&tunnel)
                .await
                .unwrap_err()
                .retry_after(),
            Some(std::time::Duration::from_secs(expected))
        );
    }
    fixture.change(|state| state.readonly = true);
    let error = provider.ensure_tunnel(&tunnel).await.unwrap_err();
    assert_eq!(error, Error::KeyDenied);
    assert!(!format!("{error:?} {error}").contains(KEY));
    fixture.change(|state| state.readonly = false);
    tunnel.id = Some(provider.ensure_tunnel(&tunnel).await.unwrap());
    fixture.change(|state| state.connections = 2);
    assert!(provider.has_connections(&tunnel).await.unwrap());
    assert_eq!(
        provider.remove_tunnel(&tunnel).await,
        Err(Error::ConnectionsRemain)
    );
    provider.disconnect(&tunnel).await.unwrap();
    provider.remove_tunnel(&tunnel).await.unwrap();
}

#[tokio::test]
async fn route_replacement_has_only_private_origins_and_a_final_404() {
    let fixture = Fixture::up().await;
    let provider = &fixture.provider;
    let mut tunnel = intent();
    tunnel.id = Some(provider.ensure_tunnel(&tunnel).await.unwrap());
    let origin = super::super::Origin::new(Uuid::new_v4()).unwrap();
    let path = origin.path();
    let routes = [Route {
        hostname: HOST.into(),
        origin,
    }];
    fixture.change(|state| state.lose = Some(Method::PUT));
    assert_eq!(
        provider.set_routes(&tunnel, &routes).await,
        Err(Error::Unavailable)
    );
    provider.set_routes(&tunnel, &routes).await.unwrap();
    fixture.change(|state| assert_eq!(state.routes.as_ref().unwrap()["config"]["ingress"], json!([
        {"hostname": HOST, "service": format!("unix:{}", path.display()), "originRequest": {}},
        {"service": "http_status:404"}
    ])));
    provider.set_routes(&tunnel, &[]).await.unwrap();
    fixture.change(|state| {
        assert_eq!(
            state.routes.as_ref().unwrap()["config"]["ingress"],
            json!([{"service": "http_status:404"}])
        );
    });
}

fn txt_record(index: u64) -> Value {
    json!({ "id": format!("{:032x}", index), "name": HOST, "type": "TXT", "content": "text" })
}

#[tokio::test]
async fn dns_recovers_a_concurrent_owned_create_and_reports_later_drift() {
    let fixture = Fixture::up().await;
    let provider = &fixture.provider;
    let mut tunnel = intent();
    tunnel.id = Some(provider.ensure_tunnel(&tunnel).await.unwrap());
    let mut record = intent();
    fixture.change(|state| state.competing_create = true);
    record.id = Some(provider.ensure_dns(&tunnel, &record, HOST).await.unwrap());
    assert_eq!(record.id.as_deref(), Some(RECORD));
    fixture
        .change(|state| state.record.as_mut().unwrap()["content"] = json!("foreign.example.com"));
    assert_eq!(
        provider.ensure_dns(&tunnel, &record, HOST).await,
        Err(Error::RecordChanged)
    );
    fixture.change(|state| state.record = None);
    assert_eq!(
        provider.ensure_dns(&tunnel, &record, HOST).await,
        Err(Error::RecordChanged)
    );
}

#[tokio::test]
async fn dns_refuses_foreign_types_but_finds_its_own_cname_on_the_next_page() {
    let fixture = Fixture::up().await;
    let provider = &fixture.provider;
    let mut tunnel = intent();
    tunnel.id = Some(provider.ensure_tunnel(&tunnel).await.unwrap());
    let mut record = intent();
    fixture.change(|state| state.other_records.push(txt_record(1)));
    assert_eq!(
        provider.ensure_dns(&tunnel, &record, HOST).await,
        Err(Error::HostnameOccupied)
    );
    fixture.change(|state| state.other_records.clear());
    record.id = Some(provider.ensure_dns(&tunnel, &record, HOST).await.unwrap());
    fixture.change(|state| state.other_records.extend((1..=50).map(txt_record)));
    assert_eq!(
        provider.ensure_dns(&tunnel, &record, HOST).await.unwrap(),
        RECORD
    );
    provider.remove_dns(&tunnel, &record, HOST).await.unwrap();
    fixture.change(|state| assert_eq!(state.other_records.len(), 50));
}

#[tokio::test]
async fn zone_owns_the_apex_and_its_subdomains_only() {
    let fixture = Fixture::up().await;
    let provider = &fixture.provider;
    provider.check_key().await.unwrap();
    fixture.change(|state| {
        assert!(
            state
                .calls
                .iter()
                .any(|call| call.starts_with(&format!("GET /zones/{ZONE}?")))
        );
    });
    let mut tunnel = intent();
    tunnel.id = Some(provider.ensure_tunnel(&tunnel).await.unwrap());
    for hostname in ["other.example.net", "foreignexample.com"] {
        assert_eq!(
            provider.ensure_dns(&tunnel, &intent(), hostname).await,
            Err(Error::InvalidConfiguration)
        );
        let route = Route {
            hostname: hostname.into(),
            origin: super::super::Origin::new(Uuid::new_v4()).unwrap(),
        };
        assert_eq!(
            provider.set_routes(&tunnel, &[route]).await,
            Err(Error::InvalidConfiguration)
        );
    }
    assert!(
        provider
            .ensure_dns(&tunnel, &intent(), "example.com")
            .await
            .is_ok()
    );
    fixture.change(|state| assert_eq!(state.created, 2));
}

#[tokio::test]
async fn null_connections_allow_tunnel_removal() {
    let fixture = Fixture::up().await;
    let provider = &fixture.provider;
    let mut tunnel = intent();
    tunnel.id = Some(provider.ensure_tunnel(&tunnel).await.unwrap());
    fixture.change(|state| state.null_connections = true);
    assert!(!provider.has_connections(&tunnel).await.unwrap());
    provider.remove_tunnel(&tunnel).await.unwrap();
}

#[tokio::test]
async fn rotation_retries_the_same_secret_and_disconnects_earlier_replicas() {
    let fixture = Fixture::up().await;
    let provider = &fixture.provider;
    let mut tunnel = intent();
    tunnel.id = Some(provider.ensure_tunnel(&tunnel).await.unwrap());
    fixture.change(|state| {
        state.connections = 2;
        state.lose = Some(Method::PATCH);
    });
    let secret = Zeroizing::new([7; 32]);
    assert!(matches!(
        provider.rotate_token(&tunnel, &secret).await,
        Err(Error::Unavailable)
    ));
    fixture.change(|state| {
        assert_eq!(state.rotations, 1);
        assert_eq!(state.connections, 2);
    });
    assert!(provider.rotate_token(&tunnel, &secret).await.is_ok());
    fixture.change(|state| {
        assert_eq!(state.rotations, 1);
        assert_eq!(state.connections, 0);
    });
}
