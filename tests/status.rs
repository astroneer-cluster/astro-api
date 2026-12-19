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

const VIEWER_TOKEN: &str = "viewer-fixture-token-00000000000000001";
const OPERATOR_TOKEN: &str = "operator-fixture-token-00000000000001";

#[tokio::test]
async fn authenticates_and_routes_status_to_only_the_registered_checker() {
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
    let factory = mock_checker("factory", "viewer", "view", &ca).await;
    let second = mock_checker("second", "operator", "operate", &ca).await;
    let free_address = StdTcpListener::bind(("127.0.0.1", 0)).unwrap();
    let api_address = free_address.local_addr().unwrap();
    let config = json!({
        "listen": api_address.to_string(),
        "checker_tls": {
            "ca_file": write("ca.pem", &ca.pem()),
            "cert_file": write("client.pem", &client_cert.pem()),
            "key_file": write("client-key.pem", &client_key.serialize_pem()),
        },
        "servers": [
            { "id": "factory", "checker_url": factory.origin },
            { "id": "second", "checker_url": second.origin },
        ],
        "callers": [
            { "id": "viewer", "token_file": write("viewer", VIEWER_TOKEN), "permissions": { "factory": "view" } },
            { "id": "operator", "token_file": write("operator", &format!("{OPERATOR_TOKEN}\n")), "permissions": { "second": "operate" } },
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
    let factory_status = format!("http://{api_address}/api/factory/status");
    let second_status = format!("http://{api_address}/api/second/status");
    let response = client
        .get(&factory_status)
        .header("x-astro-actor", "operator")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(response.headers()["www-authenticate"], "Bearer");
    assert_eq!(response.headers()["cache-control"], "no-store");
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
    let response = client
        .get(format!("http://{api_address}/api/unknown/status"))
        .bearer_auth(VIEWER_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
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

    for reply in [
        Reply::WrongServer,
        Reply::MissingLocalTimestamp,
        Reply::MissingWorld,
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
}

async fn assert_status(response: reqwest::Response, id: &str) {
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["cache-control"], "no-store");
    let body: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    assert_eq!(body, status_body(id));
}

fn status_body(id: &str) -> Value {
    json!({
        "server_id": id,
        "local": { "state": "starting", "checked_at": null, "udp_bound": false, "rcon_responded": false, "reason": "first_check_pending" },
        "external": { "state": "unknown", "checked_at": null },
        "server_name": null, "build": null, "average_fps": null, "access": null, "world": null,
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
    Status,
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
    let (reply, replies) = watch::channel(Reply::Status);
    let server = tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let Ok(stream) = tls.accept(stream).await else {
                continue;
            };
            let count = count.clone();
            let replies = replies.clone();
            let service = service_fn(move |request: Request<Incoming>| {
                count.fetch_add(1, Ordering::Relaxed);
                let headers = request.headers();
                let valid = request.uri() == "/status"
                    && !headers.contains_key("authorization")
                    && single_value(headers, "x-astro-actor", actor)
                    && single_value(headers, "x-astro-permission", permission)
                    && single_value(headers, "x-astro-server-id", id);
                let reply = *replies.borrow();
                async move {
                    let response = if valid {
                        mock_response(id, reply).await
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

async fn mock_response(id: &str, reply: Reply) -> axum::response::Response {
    let mut status = status_body(id);
    match reply {
        Reply::Status => status["internal_only"] = json!("discard"),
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
