use std::{
    fs,
    net::TcpListener as StdTcpListener,
    process::{Child, Command},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{
    Json,
    body::{Body, to_bytes},
    http::{StatusCode, header},
    response::IntoResponse,
};
use hyper::{Request, body::Incoming, server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use rcgen::{
    BasicConstraints, CertificateParams, CertifiedIssuer, ExtendedKeyUsagePurpose, IsCa, KeyPair,
};
use serde_json::{Value, json};
use tokio::{net::TcpListener, sync::watch, task::JoinHandle, time};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        RootCertStore, ServerConfig, pki_types::PrivatePkcs8KeyDer, server::WebPkiClientVerifier,
    },
};

#[path = "status/acl.rs"]
mod acl;

const VIEWER_TOKEN: &str = "viewer-fixture-token-00000000000000001";
const OPERATOR_TOKEN: &str = "operator-fixture-token-00000000000001";
const AUDITOR_TOKEN: &str = "auditor-fixture-token-000000000000001";
const NO_GRANTS_TOKEN: &str = "no-grants-fixture-token-000000000000001";
const OPERATION_UUID: &str = "550e8400-e29b-41d4-a716-446655440000";
const CONFLICT_OPERATION_ID: &str = "router-550e8400-e29b-41d4-a716-446655440001";

struct Fixture {
    _api: ChildProcess,
    _directory: tempfile::TempDir,
    api_address: std::net::SocketAddr,
    client: reqwest::Client,
    factory: MockChecker,
    second: MockChecker,
    router: MockChecker,
}

async fn fixture() -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let mut ca_params = CertificateParams::default();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = CertifiedIssuer::self_signed(ca_params, KeyPair::generate().unwrap()).unwrap();
    let write = |name, contents: &str| {
        let path = directory.path().join(name);
        fs::write(&path, contents).unwrap();
        path
    };
    let client_key = KeyPair::generate().unwrap();
    let mut client_params = CertificateParams::default();
    client_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
    let client_cert = client_params.signed_by(&client_key, &ca).unwrap();
    let factory = mock_checker("factory", "viewer", "view", &ca, false).await;
    let second = mock_checker("second", "operator", "operate", &ca, false).await;
    let mut router_ca_params = CertificateParams::default();
    router_ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let router_ca =
        CertifiedIssuer::self_signed(router_ca_params, KeyPair::generate().unwrap()).unwrap();
    let router_key = KeyPair::generate().unwrap();
    let mut router_client_params = CertificateParams::default();
    router_client_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
    let router_cert = router_client_params
        .signed_by(&router_key, &router_ca)
        .unwrap();
    let router = mock_checker("second", "operator", "operate", &router_ca, true).await;
    let free_address = StdTcpListener::bind(("127.0.0.1", 0)).unwrap();
    let api_address = free_address.local_addr().unwrap();
    let config = json!({
        "listen": api_address.to_string(),
        "checker_tls": {
            "ca_file": write("ca.pem", &ca.pem()),
            "cert_file": write("client.pem", &client_cert.pem()),
            "key_file": write("client-key.pem", &client_key.serialize_pem()),
        },
        "router_control": {
            "url": router.origin,
            "tls": {
                "ca_file": write("router-ca.pem", &router_ca.pem()),
                "cert_file": write("router-client.pem", &router_cert.pem()),
                "key_file": write("router-client-key.pem", &router_key.serialize_pem()),
            },
        },
        "servers": [
            { "id": "factory", "checker_url": factory.origin },
            { "id": "second", "checker_url": second.origin },
        ],
        "callers": [
            { "id": "viewer", "token_file": write("viewer", VIEWER_TOKEN), "permissions": { "factory": "view" } },
            { "id": "operator", "token_file": write("operator", &format!("{OPERATOR_TOKEN}\n")), "permissions": { "second": "operate" }, "cluster_permissions": ["servers:create"] },
            { "id": "auditor", "token_file": write("auditor", AUDITOR_TOKEN), "permissions": { "second": "view" } },
            { "id": "factory-operator", "token_file": write("factory-operator", acl::FACTORY_TOKEN), "permissions": { "factory": "operate" } },
            { "id": "no-grants", "token_file": write("no-grants", NO_GRANTS_TOKEN), "permissions": {} },
        ],
    });
    let config_file = write("config.json", &config.to_string());
    drop(free_address);
    let mut api = ChildProcess(
        Command::new(env!("CARGO_BIN_EXE_astro-api"))
            .args(["serve", "--config"])
            .arg(config_file)
            .spawn()
            .unwrap(),
    );
    time::timeout(Duration::from_secs(5), async {
        loop {
            assert!(
                api.0.try_wait().unwrap().is_none(),
                "API exited before binding"
            );
            if tokio::net::TcpStream::connect(api_address).await.is_ok() {
                break;
            }
            time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(7))
        .build()
        .unwrap();
    Fixture {
        _api: api,
        _directory: directory,
        api_address,
        client,
        factory,
        second,
        router,
    }
}

#[tokio::test]
async fn authenticates_and_routes_status_to_only_the_registered_checker() {
    let fixture = fixture().await;
    let Fixture {
        api_address,
        client,
        factory,
        second,
        router,
        ..
    } = &fixture;
    let factory_status = format!("http://{api_address}/api/factory/status");
    let second_status = format!("http://{api_address}/api/second/status");
    assert_caller_discovery(client, &format!("http://{api_address}/api/me")).await;
    assert_eq!(factory.requests.load(Ordering::Relaxed), 0);
    assert_eq!(second.requests.load(Ordering::Relaxed), 0);
    assert_eq!(router.requests.load(Ordering::Relaxed), 0);

    let disabled_intake = client
        .post(format!("http://{api_address}/api/servers"))
        .bearer_auth(OPERATOR_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(disabled_intake.status(), StatusCode::NOT_FOUND);
    let response = client
        .get(&factory_status)
        .header("x-astro-actor", "operator")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(response.headers()["www-authenticate"], "Bearer");
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(json_body(response).await, json!({"code":"unauthenticated"}));
    let response = client
        .get(&factory_status)
        .bearer_auth("invalid")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let response = client
        .get(&factory_status)
        .header(header::AUTHORIZATION, format!("Bearer {VIEWER_TOKEN}"))
        .header(header::AUTHORIZATION, format!("Bearer {OPERATOR_TOKEN}"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let response = client
        .get(&second_status)
        .bearer_auth(VIEWER_TOKEN)
        .header("x-astro-permission", "operate")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(json_body(response).await, json!({"code":"forbidden"}));
    let response = client
        .get(format!("http://{api_address}/api/unknown/status"))
        .bearer_auth(VIEWER_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(json_body(response).await, json!({"code":"not_found"}));
    for method in [reqwest::Method::HEAD, reqwest::Method::POST] {
        let response = client
            .request(method, &factory_status)
            .bearer_auth(VIEWER_TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    }
    assert_eq!(factory.requests.load(Ordering::Relaxed), 0);
    assert_eq!(second.requests.load(Ordering::Relaxed), 0);

    let response = client
        .get(format!("{factory_status}?url={}", second.origin))
        .bearer_auth(VIEWER_TOKEN)
        .header("x-astro-actor", "operator")
        .header("x-astro-permission", "operate")
        .header("x-astro-server-id", "second")
        .send()
        .await
        .unwrap();
    assert_status(response, "factory").await;
    assert_eq!(factory.requests.load(Ordering::Relaxed), 1);
    assert_eq!(second.requests.load(Ordering::Relaxed), 0);
    let response = client
        .get(&second_status)
        .bearer_auth(OPERATOR_TOKEN)
        .send()
        .await
        .unwrap();
    assert_status(response, "second").await;

    second.reply.send(Reply::History).unwrap();
    let response = client
        .get(&second_status)
        .bearer_auth(OPERATOR_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = json_body(response).await;
    assert_eq!(body["fps_history"], history());
    assert_eq!(body["last_saved_at"], "2026-12-25T11:00:00Z");
    second.reply.send(Reply::NoSave).unwrap();
    let response = client
        .get(&second_status)
        .bearer_auth(OPERATOR_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        json_body(response).await.get("last_saved_at"),
        Some(&Value::Null)
    );
    second.reply.send(Reply::Status).unwrap();

    let factory_api = format!("http://{api_address}/api/factory");
    let second_api = format!("http://{api_address}/api/second");
    let players = client
        .get(format!("{factory_api}/players"))
        .bearer_auth(VIEWER_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(players.status(), StatusCode::OK);
    assert_eq!(
        json_body(players).await,
        json!([{ "id":"player-1", "name":"Player", "category":null }])
    );
    let saves = client
        .get(format!("{factory_api}/saves"))
        .bearer_auth(VIEWER_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(saves.status(), StatusCode::OK);
    assert_eq!(
        json_body(saves).await,
        json!({"active_save_name":"World", "game_list":[]})
    );

    let valid_action = r#"{"type":"save_world","name":"Backup"}"#;
    let second_actions = format!("{second_api}/actions");
    let submission = |body: &'static str, key: &'static str| {
        client
            .post(&second_actions)
            .bearer_auth(OPERATOR_TOKEN)
            .header(header::CONTENT_TYPE, "application/json")
            .header("idempotency-key", key)
            .body(body)
    };
    let denied = client
        .post(format!("{factory_api}/actions"))
        .bearer_auth(VIEWER_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    assert_eq!(json_body(denied).await, json!({"code":"forbidden"}));
    let invalid = submission(
        r#"{"type":"raw_command","command":"invalid"}"#,
        "save-request",
    )
    .send()
    .await
    .unwrap();
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
    assert_eq!(json_body(invalid).await, json!({"code":"invalid_action"}));
    let missing_key = client
        .post(&second_actions)
        .bearer_auth(OPERATOR_TOKEN)
        .header(header::CONTENT_TYPE, "application/json")
        .body(valid_action)
        .send()
        .await
        .unwrap();
    assert_eq!(missing_key.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        json_body(missing_key).await,
        json!({"code":"invalid_idempotency_key"})
    );
    let oversized = submission(valid_action, "save-request")
        .body(" ".repeat(4097))
        .send()
        .await
        .unwrap();
    assert_eq!(oversized.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(
        json_body(oversized).await,
        json!({"code":"action_too_large"})
    );

    let public_id = format!("checker-{OPERATION_UUID}");
    let public_path = format!("/api/second/operations/{public_id}");
    for code in [StatusCode::ACCEPTED, StatusCode::OK] {
        let response = submission(valid_action, "save-request")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), code);
        assert_eq!(response.headers()[header::LOCATION], public_path.as_str());
        assert_eq!(
            json_body(response).await,
            json!({"server_id":"second", "operation_id":public_id, "state":"queued"})
        );
    }
    let conflict = submission(
        r#"{"type":"save_world","name":"Other Backup"}"#,
        "save-request",
    )
    .send()
    .await
    .unwrap();
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    assert_eq!(
        json_body(conflict).await,
        json!({"code":"idempotency_conflict"})
    );
    let response = client
        .get(format!("http://{api_address}{public_path}"))
        .bearer_auth(OPERATOR_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        json_body(response).await,
        json!({"server_id":"second", "operation_id":public_id, "state":"succeeded", "action":"save_world", "updated_at":"2026-12-19T00:00:00Z", "reason":null})
    );
    let second_count = second.requests.load(Ordering::Relaxed);
    for path in [
        public_path,
        format!("/api/second/operations/api-{OPERATION_UUID}"),
    ] {
        let token = if path.contains("/checker-") {
            VIEWER_TOKEN
        } else {
            OPERATOR_TOKEN
        };
        let response = client
            .get(format!("http://{api_address}{path}"))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(json_body(response).await, json!({"code":"not_found"}));
    }
    assert_eq!(second.requests.load(Ordering::Relaxed), second_count);
    // A viewer of the same server still cannot read another actor's operation.
    let foreign = client
        .get(format!("{second_api}/operations/checker-{OPERATION_UUID}"))
        .bearer_auth(AUDITOR_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(foreign.status(), StatusCode::NOT_FOUND);
    assert_eq!(json_body(foreign).await, json!({"code":"not_found"}));
    assert_eq!(second.requests.load(Ordering::Relaxed), second_count + 1);

    for reply in [
        Reply::WrongServer,
        Reply::MissingLocalTimestamp,
        Reply::MissingWorld,
        Reply::IdleHistory,
        Reply::Oversized,
        Reply::Redirect,
        Reply::Timeout,
    ] {
        second.reply.send(reply).unwrap();
        let previous_count = second.requests.load(Ordering::Relaxed);
        let response = client
            .get(&second_status)
            .bearer_auth(OPERATOR_TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            json_body(response).await,
            json!({"code":"upstream_unavailable"})
        );
        assert_eq!(second.requests.load(Ordering::Relaxed), previous_count + 1);
        let response = client
            .get(&factory_status)
            .bearer_auth(VIEWER_TOKEN)
            .send()
            .await
            .unwrap();
        assert_status(response, "factory").await;
    }
    second.server.abort();
    let response = client
        .get(&second_status)
        .bearer_auth(OPERATOR_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let response = client
        .get(&factory_status)
        .bearer_auth(VIEWER_TOKEN)
        .send()
        .await
        .unwrap();
    assert_status(response, "factory").await;

    let lifecycle = |verb: &str, key: &str| {
        client
            .post(format!("{second_api}/{verb}"))
            .bearer_auth(OPERATOR_TOKEN)
            .header("idempotency-key", key)
    };
    let denied = client
        .post(format!("{factory_api}/start"))
        .bearer_auth(VIEWER_TOKEN)
        .header("idempotency-key", "start-once")
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    assert_eq!(json_body(denied).await, json!({"code":"forbidden"}));
    let invalid = lifecycle("start", "start-once")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        json_body(invalid).await,
        json!({"code":"invalid_lifecycle_request"})
    );
    assert_eq!(router.requests.load(Ordering::Relaxed), 0);

    let router_id = format!("router-{OPERATION_UUID}");
    let router_path = format!("/api/second/operations/{router_id}");
    for (status, state, reason) in [
        (StatusCode::ACCEPTED, "running", Value::Null),
        (StatusCode::OK, "succeeded", json!("ready")),
    ] {
        let response = lifecycle("start", "start-once").send().await.unwrap();
        assert_eq!(response.status(), status);
        assert_eq!(response.headers()[header::LOCATION], router_path.as_str());
        assert_eq!(
            json_body(response).await,
            json!({"server_id":"second", "operation_id":router_id, "action":"start", "state":state, "reason":reason})
        );
    }
    let response = lifecycle("stop", "stop-once").send().await.unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(
        json_body(response).await,
        json!({"code":"lifecycle_conflict"})
    );
    let lookup = client
        .get(format!("http://{api_address}{router_path}"))
        .bearer_auth(OPERATOR_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(lookup.status(), StatusCode::OK);
    assert_eq!(
        json_body(lookup).await,
        json!({"server_id":"second", "operation_id":router_id, "action":"start", "state":"succeeded", "reason":"ready"})
    );
    assert_eq!(router.requests.load(Ordering::Relaxed), 4);
    let conflict = client
        .get(format!("{second_api}/operations/{CONFLICT_OPERATION_ID}"))
        .bearer_auth(OPERATOR_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(conflict.status(), StatusCode::OK);
    assert_eq!(
        json_body(conflict).await,
        json!({"server_id":"second", "operation_id":CONFLICT_OPERATION_ID, "action":"start", "state":"failed", "reason":"resource_conflict"})
    );
    let stop = lifecycle("stop", "stop-ok").send().await.unwrap();
    assert_eq!(stop.status(), StatusCode::ACCEPTED);
    assert_eq!(json_body(stop).await["action"], "stop");
    router.reply.send(Reply::WrongServer).unwrap();
    let response = lifecycle("start", "start-once").send().await.unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    router.server.abort();
    let response = lifecycle("start", "start-once").send().await.unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let response = client
        .get(&factory_status)
        .bearer_auth(VIEWER_TOKEN)
        .send()
        .await
        .unwrap();
    assert_status(response, "factory").await;
}

async fn assert_caller_discovery(client: &reqwest::Client, url: &str) {
    for request in [
        client.get(url).header("x-astro-actor", "operator"),
        client.get(url).bearer_auth("invalid"),
        client
            .get(url)
            .header(header::AUTHORIZATION, format!("Bearer {VIEWER_TOKEN}"))
            .header(header::AUTHORIZATION, format!("Bearer {OPERATOR_TOKEN}")),
    ] {
        let response = request.send().await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(response.headers()["www-authenticate"], "Bearer");
        assert_eq!(response.headers()["cache-control"], "no-store");
        assert_eq!(
            json_body(response).await,
            json!({"code": "unauthenticated"})
        );
    }

    for (token, body) in [
        (
            VIEWER_TOKEN,
            json!({"actor": "viewer", "cluster_permissions": [], "servers": {"factory": "view"}}),
        ),
        (
            OPERATOR_TOKEN,
            json!({"actor": "operator", "cluster_permissions": ["servers:create"], "servers": {"second": "operate"}}),
        ),
        (
            NO_GRANTS_TOKEN,
            json!({"actor": "no-grants", "cluster_permissions": [], "servers": {}}),
        ),
    ] {
        let response = client
            .get(url)
            .bearer_auth(token)
            .header("x-astro-actor", "another-caller")
            .header("x-astro-permission", "operate")
            .header("x-astro-server-id", "another-server")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["cache-control"], "no-store");
        assert_eq!(json_body(response).await, body);
    }

    for method in [reqwest::Method::HEAD, reqwest::Method::POST] {
        let response = client
            .request(method, url)
            .bearer_auth(VIEWER_TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(response.headers()["allow"], "GET");
        assert_eq!(response.headers()["cache-control"], "no-store");
    }
}

async fn assert_status(response: reqwest::Response, id: &str) {
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(json_body(response).await, status_body(id));
}

async fn json_body(response: reqwest::Response) -> Value {
    let path = response.url().path().to_owned();
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let body: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    if let Some(report) = std::env::var_os("ASTRO_API_CONTRACT_REPORT") {
        use std::io::Write;
        use std::sync::Mutex;

        static WRITER: Mutex<()> = Mutex::new(());
        let _guard = WRITER.lock().unwrap();
        let mut file = fs::OpenOptions::new().append(true).open(report).unwrap();
        let headers: std::collections::BTreeMap<_, _> = headers
            .iter()
            .filter(|(name, _)| {
                matches!(
                    name.as_str(),
                    "cache-control" | "www-authenticate" | "location" | "allow" | "content-type"
                )
            })
            .map(|(name, value)| (name.as_str(), value.to_str().unwrap()))
            .collect();
        writeln!(
            file,
            "{}",
            json!({"path":path,"status":status,"headers":headers,"body":body})
        )
        .unwrap();
    }
    body
}

fn status_body(id: &str) -> Value {
    json!({
        "server_id": id,
        "local": { "state": "starting", "checked_at": null, "udp_bound": false, "rcon_responded": false, "reason": "first_check_pending" },
        "external": { "state": "unknown", "checked_at": null },
        "server_name": null, "build": null, "average_fps": null, "access": null, "world": null,
    })
}

fn history() -> Value {
    json!({
        "window_seconds": 3600, "sample_count": 1, "min_fps": 30.08, "average_fps": 30.08,
        "recent": [{"timestamp": "2026-12-25T11:00:10Z", "fps": 30.08, "online_players": 1}]
    })
}

struct ChildProcess(Child);

impl Drop for ChildProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct MockChecker {
    origin: String,
    requests: Arc<AtomicUsize>,
    reply: watch::Sender<Reply>,
    server: JoinHandle<()>,
}

#[derive(Clone, Copy)]
enum Reply {
    Acl(acl::Reply),
    Status,
    History,
    NoSave,
    IdleHistory,
    WrongServer,
    MissingLocalTimestamp,
    MissingWorld,
    Oversized,
    Redirect,
    Timeout,
}

impl Drop for MockChecker {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn mock_checker(
    id: &'static str,
    actor: &'static str,
    permission: &'static str,
    ca: &CertifiedIssuer<'_, KeyPair>,
    router: bool,
) -> MockChecker {
    let key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::new(vec!["127.0.0.1".to_owned()]).unwrap();
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let certificate = params.signed_by(&key, ca).unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(ca.der().clone()).unwrap();
    let provider = Arc::new(tokio_rustls::rustls::crypto::aws_lc_rs::default_provider());
    let verify = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider.clone())
        .build()
        .unwrap();
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_client_cert_verifier(verify)
        .with_single_cert(
            vec![certificate.der().clone()],
            PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        )
        .unwrap();
    let tls = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let origin = format!("https://{}", listener.local_addr().unwrap());
    let requests = Arc::new(AtomicUsize::new(0));
    let count = requests.clone();
    let submissions = Arc::new(AtomicUsize::new(0));
    let (reply, replies) = watch::channel(Reply::Status);
    let server = tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let Ok(stream) = tls.accept(stream).await else {
                continue;
            };
            let count = count.clone();
            let replies = replies.clone();
            let submissions = submissions.clone();
            let service = service_fn(move |request: Request<Incoming>| {
                count.fetch_add(1, Ordering::Relaxed);
                let headers = request.headers();
                let (id, actor) =
                    if router && request.uri().path().starts_with("/servers/factory/ip-acl") {
                        ("factory", "factory-operator")
                    } else {
                        (id, actor)
                    };
                let valid = request.uri().query().is_none()
                    && !headers.contains_key("authorization")
                    && single_value(headers, "x-astro-actor", actor)
                    && single_value(headers, "x-astro-permission", permission)
                    && single_value(headers, "x-astro-server-id", id);
                let foreign = !router
                    && id == "second"
                    && request.uri().path().starts_with("/operations/")
                    && !headers.contains_key("authorization")
                    && single_value(headers, "x-astro-actor", "auditor")
                    && single_value(headers, "x-astro-permission", "view")
                    && single_value(headers, "x-astro-server-id", id);
                let reply = *replies.borrow();
                let submissions = submissions.clone();
                async move {
                    let response = if valid {
                        if router {
                            mock_router_request(request, &submissions, reply).await
                        } else {
                            mock_request(id, reply, request, &submissions).await
                        }
                    } else if foreign {
                        StatusCode::NOT_FOUND.into_response()
                    } else {
                        StatusCode::FORBIDDEN.into_response()
                    };
                    Ok::<_, std::convert::Infallible>(response)
                }
            });
            let _ = http1::Builder::new()
                .keep_alive(false)
                .serve_connection(TokioIo::new(stream), service)
                .await;
        }
    });
    MockChecker {
        origin,
        requests,
        reply,
        server,
    }
}

async fn mock_router_request(
    request: Request<Incoming>,
    submissions: &AtomicUsize,
    reply: Reply,
) -> axum::response::Response {
    if let Reply::Acl(reply) = reply {
        return acl::mock(request, reply).await;
    }
    let router_id = format!("router-{OPERATION_UUID}");
    let (status, state, reason) = match (request.method().as_str(), request.uri().path()) {
        ("POST", "/servers/second/start") => {
            assert!(single_value(
                request.headers(),
                "idempotency-key",
                "start-once"
            ));
            assert!(
                to_bytes(Body::new(request.into_body()), 0)
                    .await
                    .unwrap()
                    .is_empty()
            );
            if submissions.fetch_add(1, Ordering::Relaxed) == 0 {
                (StatusCode::ACCEPTED, "running", Value::Null)
            } else {
                (StatusCode::OK, "succeeded", json!("ready"))
            }
        }
        ("POST", "/servers/second/stop")
            if single_value(request.headers(), "idempotency-key", "stop-once") =>
        {
            return StatusCode::CONFLICT.into_response();
        }
        ("POST", "/servers/second/stop")
            if single_value(request.headers(), "idempotency-key", "stop-ok") =>
        {
            return (StatusCode::ACCEPTED, Json(json!({
                "server_id":"second", "operation_id":"router-550e8400-e29b-41d4-a716-446655440002",
                "action":"stop", "state":"queued", "reason":null
            }))).into_response();
        }
        ("GET", path) if path == format!("/operations/{router_id}") => {
            (StatusCode::OK, "succeeded", json!("ready"))
        }
        ("GET", path) if path == format!("/operations/{CONFLICT_OPERATION_ID}") => {
            return Json(
                json!({"server_id":"second", "operation_id":CONFLICT_OPERATION_ID,
                "action":"start", "state":"failed", "reason":"resource_conflict"}),
            )
            .into_response();
        }
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    let server_id = if matches!(reply, Reply::WrongServer) {
        "factory"
    } else {
        "second"
    };
    (status, Json(json!({"server_id":server_id, "operation_id":router_id, "action":"start", "state":state, "reason":reason}))).into_response()
}

async fn mock_request(
    id: &str,
    reply: Reply,
    request: Request<Incoming>,
    submissions: &AtomicUsize,
) -> axum::response::Response {
    match (request.method().as_str(), request.uri().path()) {
        ("GET", "/status") => mock_response(id, reply).await,
        ("GET", "/players") => Json(json!([{ "id":"player-1", "name":"Player", "category":null, "extra":"discard" }])).into_response(),
        ("GET", "/saves") => Json(json!({"active_save_name":"World", "game_list":[]})).into_response(),
        ("POST", "/actions") if id == "second" && single_value(request.headers(), "idempotency-key", "save-request") => {
            let body = to_bytes(Body::new(request.into_body()), 4096).await.unwrap();
            let action: Value = serde_json::from_slice(&body).unwrap();
            if action == json!({"type":"save_world","name":"Other Backup"}) {
                return (StatusCode::CONFLICT, Json(json!({"code":"idempotency_conflict"}))).into_response();
            }
            assert_eq!(action, json!({"type":"save_world","name":"Backup"}));
            let code = if submissions.fetch_add(1, Ordering::Relaxed) == 0 { StatusCode::ACCEPTED } else { StatusCode::OK };
            (code, [(header::LOCATION, "https://ignored.invalid/operations/opaque")], Json(json!({"operation_id":OPERATION_UUID, "state":"queued", "status_url":"ignored"}))).into_response()
        }
        ("GET", path) if id == "second" && path == format!("/operations/{OPERATION_UUID}") =>
            Json(json!({"operation_id":OPERATION_UUID, "state":"succeeded", "action":"save_world", "reason":"internal-error details", "updated_at":"2026-12-19T00:00:00Z"})).into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn mock_response(id: &str, reply: Reply) -> axum::response::Response {
    let mut status = status_body(id);
    match reply {
        Reply::Acl(_) => panic!("ACL requests must not reach a checker"),
        Reply::Status => status["internal_only"] = json!("discard"),
        Reply::History => {
            status["fps_history"] = history();
            status["fps_history"]["recent"][0]["internal_only"] = json!("discard");
            status["last_saved_at"] = json!("2026-12-25T11:00:00Z");
        }
        Reply::NoSave => status["last_saved_at"] = Value::Null,
        Reply::IdleHistory => {
            status["fps_history"] = history();
            status["fps_history"]["recent"][0]["online_players"] = json!(0);
        }
        Reply::WrongServer => status["server_id"] = json!("factory"),
        Reply::MissingLocalTimestamp => {
            status["local"]
                .as_object_mut()
                .unwrap()
                .remove("checked_at");
        }
        Reply::MissingWorld => {
            status.as_object_mut().unwrap().remove("world");
        }
        Reply::Oversized => status["internal_only"] = json!("a".repeat(64 * 1024)),
        Reply::Redirect => {
            return (StatusCode::FOUND, [(header::LOCATION, "/status")]).into_response();
        }
        Reply::Timeout => time::sleep(Duration::from_secs(5)).await,
    }
    Json(status).into_response()
}

fn single_value(headers: &axum::http::HeaderMap, name: &str, value: &str) -> bool {
    let mut values = headers.get_all(name).iter();
    values.next().is_some_and(|header| header == value) && values.next().is_none()
}
