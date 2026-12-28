use super::{OPERATOR_TOKEN, VIEWER_TOKEN, fixture, json_body, single_value};
use axum::{
    Json,
    body::{Body, to_bytes},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use hyper::{Request, body::Incoming};
use reqwest::{Method, RequestBuilder};
use serde_json::{Value, json};
use std::sync::atomic::Ordering;

pub(super) const FACTORY_TOKEN: &str = "factory-operator-fixture-token-000001";
const FACTORY: &str = "11111111-1111-4111-8111-111111111111";
const SECOND: &str = "22222222-2222-4222-8222-222222222222";
const ENTRY: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
const ADD: &str = r#"{"cidr":"198.51.100.11/29","expires_at":"2030-01-02T00:00:00Z"}"#;

#[derive(Clone, Copy)]
pub(super) enum Reply {
    Policy,
    Pending,
    Failed,
    Unsupported,
    Error(u16, &'static str),
    Invalid(&'static str),
    Oversized,
}

fn policy(server: &str) -> Value {
    // The two read results in astroneeer-cluster/scripts/k3s/fixtures/ip-acl.json.
    if server == "factory" {
        json!({
            "server_id": "factory", "binding_id": FACTORY, "listener_port": 8777,
            "mode": "allowlist", "desired_revision": 9, "applied_revision": 9,
            "status": "applied", "entries": [
                {"entry_id": ENTRY, "cidr": "203.0.113.7/32", "expires_at": null},
                {"entry_id": "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb", "cidr": "198.51.100.8/29", "expires_at": "2030-01-02T00:00:00Z"},
                {"entry_id": "cccccccc-cccc-4ccc-8ccc-cccccccccccc", "cidr": "192.0.2.3/32", "expires_at": "2030-01-01T00:00:00Z"}
            ]
        })
    } else {
        json!({
            "server_id": "second", "binding_id": SECOND, "listener_port": 8778,
            "mode": "allowlist", "desired_revision": 1, "applied_revision": 1,
            "status": "applied", "entries": []
        })
    }
}

fn edit(request: RequestBuilder, binding: &str, revision: u64, key: &str) -> RequestBuilder {
    request
        .header("idempotency-key", key)
        .header("if-match", format!("\"{binding}:{revision}\""))
}

async fn check(request: RequestBuilder, status: u16) -> Value {
    let response = request.send().await.unwrap();
    assert_eq!(response.status(), status);
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert!(!response.headers().contains_key("etag"));
    if status == 401 {
        assert_eq!(response.headers()["www-authenticate"], "Bearer");
    }
    if status == 405 {
        assert_eq!(response.headers()["allow"], "GET");
    }
    json_body(response).await
}

async fn error(request: RequestBuilder, status: u16, code: &str) {
    assert_eq!(check(request, status).await, json!({"code":code}));
}

#[tokio::test]
async fn authorize_before_validating_or_contacting_control() {
    let api = fixture().await;
    let url = format!("http://{}/api/second/ip-acl", api.api_address);
    let get = || api.client.get(&url);
    for request in [
        get(),
        get().bearer_auth("invalid"),
        get()
            .bearer_auth(OPERATOR_TOKEN)
            .bearer_auth(OPERATOR_TOKEN),
    ] {
        error(request, 401, "unauthenticated").await;
    }
    for (method, suffix) in [
        (Method::GET, String::new()),
        (Method::POST, "/entries".into()),
        (Method::DELETE, format!("/entries/{ENTRY}")),
        (Method::PUT, "/mode".into()),
    ] {
        for token in [VIEWER_TOKEN, OPERATOR_TOKEN] {
            let request = api
                .client
                .request(
                    method.clone(),
                    format!("http://{}/api/factory/ip-acl{suffix}", api.api_address),
                )
                .bearer_auth(token);
            error(request, 403, "forbidden").await;
        }
    }
    error(
        api.client
            .get(format!("http://{}/api/missing/ip-acl", api.api_address))
            .bearer_auth(OPERATOR_TOKEN),
        404,
        "not_found",
    )
    .await;
    error(
        api.client.post(&url).bearer_auth(OPERATOR_TOKEN),
        405,
        "method_not_allowed",
    )
    .await;
    for header in ["x-astro-actor", "x-astro-permission", "x-astro-server-id"] {
        error(
            get().bearer_auth(OPERATOR_TOKEN).header(header, "override"),
            400,
            "invalid_acl_request",
        )
        .await;
    }
    assert_eq!(api.router.requests.load(Ordering::Relaxed), 0);
    assert_eq!(api.factory.requests.load(Ordering::Relaxed), 0);
    assert_eq!(api.second.requests.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn reject_malformed_policy_inputs_locally() {
    let api = fixture().await;
    let url = format!("http://{}/api/second/ip-acl", api.api_address);
    let post = || {
        api.client
            .post(format!("{url}/entries"))
            .bearer_auth(OPERATOR_TOKEN)
            .header(header::CONTENT_TYPE, "application/json")
    };
    let add = || edit(post(), SECOND, 1, "fixture-add");
    for body in [
        r#"["192.0.2.1",null]"#,
        r#"{"cidr":"127.0.0.1","cidr":"192.0.2.2"}"#,
        r#"{"cidr":"192.0.2.1","server_id":"factory"}"#,
        r#"{"cidr":"192.0.2.1","url":"https://example.invalid"}"#,
        r#"{"cidr":"192.0.2.1","expires_at":"2030-02-30T00:00:00Z"}"#,
        r#"{"cidr":"192.0.2.1","expires_at":"2030-01-02T00:00:00.0Z"}"#,
        r#"{"cidr":"192.0.2.1","expires_at":"2030-01-02T00:00:00+00:00"}"#,
        r#"{"cidr":"192.0.2.1","expires_at":false}"#,
    ] {
        error(add().body(body), 400, "invalid_acl_request").await;
    }
    for cidr in [
        "0.0.0.0/0",
        "192.0.2.0/0",
        "192.0.2.0/33",
        "192.0.2.1/01",
        "192.0.2.1/1/2",
        "192.0.2.01",
        "2001:db8::1",
        " 192.0.2.8",
        "192.0.2.1/",
    ] {
        error(
            add().body(json!({"cidr":cidr}).to_string()),
            400,
            "invalid_acl_request",
        )
        .await;
    }
    for tag in [
        "*",
        "W/\"tag\"",
        "\"invalid:1\"",
        "\"22222222-2222-4222-8222-222222222222:0\"",
        "\"22222222-2222-4222-8222-222222222222:01\"",
        "\"22222222-2222-4222-8222-222222222222:9007199254740992\"",
    ] {
        error(
            post()
                .header("idempotency-key", "fixture-add")
                .header("if-match", tag)
                .body(ADD),
            400,
            "invalid_acl_request",
        )
        .await;
    }
    for request in [
        add().header("if-match", "*").body(ADD),
        add().header("content-type", "text/plain").body(ADD),
        api.client.get(&url).bearer_auth(OPERATOR_TOKEN).body("x"),
        api.client
            .get(format!("{url}?target=other"))
            .bearer_auth(OPERATOR_TOKEN),
        edit(
            api.client
                .delete(format!("{url}/entries/a%2Fb"))
                .bearer_auth(OPERATOR_TOKEN),
            SECOND,
            1,
            "remove",
        ),
        edit(
            api.client
                .delete(format!("{url}/entries/invalid"))
                .bearer_auth(OPERATOR_TOKEN),
            SECOND,
            1,
            "remove",
        ),
        edit(
            api.client
                .put(format!("{url}/mode"))
                .bearer_auth(OPERATOR_TOKEN)
                .header(header::CONTENT_TYPE, "application/json"),
            SECOND,
            1,
            "mode",
        )
        .body(r#"["open"]"#),
    ] {
        error(request, 400, "invalid_acl_request").await;
    }
    error(
        post().header("idempotency-key", "fixture-add").body(ADD),
        428,
        "precondition_required",
    )
    .await;
    error(post().body(ADD), 400, "invalid_idempotency_key").await;
    error(
        add().header("idempotency-key", "duplicate").body(ADD),
        400,
        "invalid_idempotency_key",
    )
    .await;
    error(add().body(" ".repeat(4097)), 413, "payload_too_large").await;
    assert_eq!(api.router.requests.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn forward_edits_and_report_only_acknowledged_revisions_as_applied() {
    let api = fixture().await;
    let factory = format!("http://{}/api/factory/ip-acl", api.api_address);
    let second = format!("http://{}/api/second/ip-acl", api.api_address);
    let set = |reply| api.router.reply.send(super::Reply::Acl(reply)).unwrap();
    let get = || api.client.get(&second).bearer_auth(OPERATOR_TOKEN);
    set(Reply::Policy);
    assert_eq!(
        check(api.client.get(&factory).bearer_auth(FACTORY_TOKEN), 200).await,
        policy("factory")
    );
    assert_eq!(check(get(), 200).await, policy("second"));
    let add = || {
        edit(
            api.client
                .post(format!("{second}/entries"))
                .bearer_auth(OPERATOR_TOKEN)
                .header("content-type", "application/json; charset=utf-8"),
            SECOND,
            1,
            "fixture-add",
        )
        .body(ADD)
    };
    set(Reply::Pending);
    let pending = check(add(), 202).await;
    assert_eq!(pending["desired_revision"], 2);
    assert_eq!(pending["entries"][0]["cidr"], "198.51.100.8/29");
    assert_eq!(pending["status"], "pending");
    assert!(pending["applied_revision"].is_null());
    assert_eq!(check(add(), 202).await, pending);
    set(Reply::Error(503, "upstream_unavailable"));
    error(add(), 503, "upstream_unavailable").await;
    set(Reply::Failed);
    assert_eq!(check(add(), 202).await["status"], "failed");
    set(Reply::Policy);
    assert_eq!(check(add(), 200).await["applied_revision"], 2);
    set(Reply::Pending);
    let remove = edit(
        api.client
            .delete(format!("{factory}/entries/{ENTRY}"))
            .bearer_auth(FACTORY_TOKEN),
        FACTORY,
        9,
        "fixture-remove",
    );
    let result = check(remove, 202).await;
    assert_eq!(result["desired_revision"], 10);
    assert_eq!(result["entries"].as_array().unwrap().len(), 2);
    let mode = || {
        edit(
            api.client
                .put(format!("{factory}/mode"))
                .bearer_auth(FACTORY_TOKEN)
                .header("content-type", "application/json"),
            FACTORY,
            8,
            "fixture-stale",
        )
        .body(r#"{"mode":"open"}"#)
    };
    set(Reply::Error(412, "stale_revision"));
    error(mode(), 412, "stale_revision").await;
    set(Reply::Policy);
    let update = edit(
        api.client
            .put(format!("{factory}/mode"))
            .bearer_auth(FACTORY_TOKEN)
            .header("content-type", "application/json"),
        FACTORY,
        9,
        "fixture-mode",
    )
    .body(r#"{"mode":"open"}"#);
    assert_eq!(check(update, 200).await["mode"], "open");
    set(Reply::Unsupported);
    let unsupported = check(get(), 200).await;
    assert_eq!(unsupported["status"], "unsupported");
    assert!(unsupported["binding_id"].is_null());
    set(Reply::Error(409, "acl_unsupported"));
    error(add(), 409, "acl_unsupported").await;
    for (status, code) in [
        (409, "acl_conflict"),
        (409, "idempotency_conflict"),
        (400, "invalid_acl_request"),
    ] {
        set(Reply::Error(status, code));
        let request = if status == 400 {
            add().body(r#"{"cidr":"192.0.2.1","expires_at":"2000-01-01T00:00:00Z"}"#)
        } else {
            add()
        };
        error(request, status, code).await;
    }
    assert_eq!(api.factory.requests.load(Ordering::Relaxed), 0);
    assert_eq!(api.second.requests.load(Ordering::Relaxed), 0);
    assert_eq!(api.router.requests.load(Ordering::Relaxed), 15);
}

#[tokio::test]
async fn never_publish_invalid_control_responses_or_internal_errors() {
    let api = fixture().await;
    let url = format!("http://{}/api/second/ip-acl", api.api_address);
    let get = || api.client.get(&url).bearer_auth(OPERATOR_TOKEN);
    for reply in [
        Reply::Invalid("wrong_server"),
        Reply::Invalid("missing_field"),
        Reply::Invalid("zero_port"),
        Reply::Invalid("invalid_binding"),
        Reply::Invalid("wrong_revision"),
        Reply::Invalid("duplicate_entry"),
        Reply::Invalid("duplicate_network"),
        Reply::Invalid("array_entry"),
        Reply::Invalid("invalid_cidr"),
        Reply::Invalid("missing_expiry"),
        Reply::Invalid("unsupported_with_entries"),
        Reply::Invalid("extra"),
        Reply::Invalid("invalid_status"),
        Reply::Oversized,
        Reply::Error(409, "internal_secret"),
        Reply::Error(503, "upstream_unavailable"),
    ] {
        api.router.reply.send(super::Reply::Acl(reply)).unwrap();
        error(get(), 503, "upstream_unavailable").await;
    }
    api.router.server.abort();
    error(get(), 503, "upstream_unavailable").await;
}

#[tokio::test]
async fn reject_inconsistent_mutation_receipts() {
    let api = fixture().await;
    let url = format!("http://{}/api/second/ip-acl", api.api_address);
    let add = || {
        edit(
            api.client
                .post(format!("{url}/entries"))
                .bearer_auth(OPERATOR_TOKEN)
                .header("content-type", "application/json"),
            SECOND,
            1,
            "fixture-add",
        )
        .body(ADD)
    };
    for kind in [
        "wrong_binding",
        "wrong_result_revision",
        "missing_addition",
        "changed_expiry",
        "accepted_but_applied",
        "ok_but_pending",
    ] {
        api.router
            .reply
            .send(super::Reply::Acl(Reply::Invalid(kind)))
            .unwrap();
        error(add(), 503, "upstream_unavailable").await;
    }
}

pub(super) async fn mock(request: Request<Incoming>, reply: Reply) -> Response {
    let path = request.uri().path().to_owned();
    let method = request.method().clone();
    let headers = request.headers().clone();
    let bytes = to_bytes(Body::new(request.into_body()), 4096)
        .await
        .unwrap();
    let mut policy = policy(if path.starts_with("/servers/factory/") {
        "factory"
    } else {
        "second"
    });
    let mut status = StatusCode::OK;
    let expected = match (method.as_str(), path.as_str()) {
        ("GET", "/servers/factory/ip-acl" | "/servers/second/ip-acl") => {
            assert!(bytes.is_empty());
            assert!(!headers.contains_key("idempotency-key"));
            assert!(!headers.contains_key("if-match"));
            None
        }
        ("POST", "/servers/second/ip-acl/entries") => {
            assert!(single_value(&headers, "content-type", "application/json"));
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            let expired = body["expires_at"] == "2000-01-01T00:00:00Z";
            if !expired {
                assert_eq!(
                    body,
                    json!({"cidr":"198.51.100.8/29","expires_at":"2030-01-02T00:00:00Z"})
                );
            }
            policy["entries"] =
                json!([{"entry_id":ENTRY,"cidr":body["cidr"],"expires_at":body["expires_at"]}]);
            Some(("fixture-add", SECOND, 1))
        }
        ("DELETE", path) if path == format!("/servers/factory/ip-acl/entries/{ENTRY}") => {
            assert!(bytes.is_empty());
            policy["entries"].as_array_mut().unwrap().remove(0);
            Some(("fixture-remove", FACTORY, 9))
        }
        ("PUT", "/servers/factory/ip-acl/mode") => {
            assert!(single_value(&headers, "content-type", "application/json"));
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap(),
                json!({"mode":"open"})
            );
            policy["mode"] = json!("open");
            if matches!(reply, Reply::Error(412, _)) {
                Some(("fixture-stale", FACTORY, 8))
            } else {
                Some(("fixture-mode", FACTORY, 9))
            }
        }
        _ => panic!("unexpected router path {path}"),
    };
    if let Some((key, binding, revision)) = expected {
        assert!(single_value(&headers, "idempotency-key", key));
        assert!(single_value(
            &headers,
            "if-match",
            &format!("\"{binding}:{revision}\"")
        ));
        policy["desired_revision"] = json!(revision + 1);
        policy["applied_revision"] = json!(revision + 1);
        if matches!(reply, Reply::Pending | Reply::Failed) {
            status = StatusCode::ACCEPTED;
        }
    }
    match reply {
        Reply::Policy => {}
        Reply::Pending | Reply::Failed => {
            policy["status"] = json!(if matches!(reply, Reply::Pending) {
                "pending"
            } else {
                "failed"
            });
            policy["applied_revision"] = Value::Null;
        }
        Reply::Unsupported => {
            policy["status"] = json!("unsupported");
            for name in ["binding_id", "mode", "desired_revision", "applied_revision"] {
                policy[name] = Value::Null;
            }
        }
        Reply::Error(code, reason) => {
            return (
                StatusCode::from_u16(code).unwrap(),
                Json(json!({"code":reason})),
            )
                .into_response();
        }
        Reply::Invalid(kind) => match kind {
            "wrong_server" => policy["server_id"] = json!("factory"),
            "missing_field" => {
                policy.as_object_mut().unwrap().remove("applied_revision");
            }
            "zero_port" => policy["listener_port"] = json!(0),
            "invalid_binding" => policy["binding_id"] = json!("not-a-uuid"),
            "wrong_binding" => policy["binding_id"] = json!(FACTORY),
            "wrong_result_revision" => {
                policy["desired_revision"] = json!(3);
                policy["applied_revision"] = json!(3);
            }
            "missing_addition" => policy["entries"] = json!([]),
            "changed_expiry" => policy["entries"][0]["expires_at"] = Value::Null,
            "accepted_but_applied" => status = StatusCode::ACCEPTED,
            "ok_but_pending" => {
                policy["status"] = json!("pending");
                policy["applied_revision"] = Value::Null;
            }
            "wrong_revision" => policy["desired_revision"] = json!(2),
            "duplicate_entry" => {
                policy["entries"] = json!([{"entry_id":ENTRY,"cidr":"192.0.2.3/32","expires_at":null},{"entry_id":ENTRY,"cidr":"192.0.2.4/32","expires_at":null}])
            }
            "duplicate_network" => {
                policy["entries"] = json!([{"entry_id":ENTRY,"cidr":"192.0.2.3/32","expires_at":null},{"entry_id":SECOND,"cidr":"192.0.2.3/32","expires_at":null}])
            }
            "array_entry" => policy["entries"] = json!([[ENTRY, "192.0.2.3/32", null]]),
            "invalid_cidr" => {
                policy["entries"] =
                    json!([{"entry_id":ENTRY,"cidr":"192.0.2.3/24","expires_at":null}])
            }
            "missing_expiry" => {
                policy["entries"] = json!([{"entry_id":ENTRY,"cidr":"192.0.2.3/32"}])
            }
            "unsupported_with_entries" => {
                policy = policy_for_unsupported();
            }
            "extra" => policy["secret"] = json!("internal"),
            "invalid_status" => policy["status"] = json!("pending"),
            _ => panic!("unknown fixture"),
        },
        Reply::Oversized => return Json(json!("x".repeat(65536))).into_response(),
    }
    (status, Json(policy)).into_response()
}

fn policy_for_unsupported() -> Value {
    json!({
        "server_id": "second", "binding_id": null, "listener_port": 8778, "mode": null,
        "entries":[{"entry_id":ENTRY,"cidr":"192.0.2.3/32","expires_at":null}],
        "desired_revision": null, "applied_revision": null, "status": "unsupported"
    })
}
