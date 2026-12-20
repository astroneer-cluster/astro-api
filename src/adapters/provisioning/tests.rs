use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use axum::{
    Json, Router,
    body::Body,
    extract::State,
    http::{HeaderMap, Request, Uri},
    response::IntoResponse,
    routing::{get, patch},
};
use reqwest::Url;
use tempfile::TempDir;
use tokio::{net::TcpListener, task::JoinHandle};

use super::*;
use crate::{
    adapters::{ApiError, App, action, auth::Credentials, checker::CheckerClient, players, status},
    domain::{Caller, Permission},
};

const TOKEN: &str = "fixture-token";
const CURSOR: &str = "contents/?next=page+x#done";

async fn mock_server(
    app: Router,
) -> (KubernetesRegistry, TempDir, JoinHandle<std::io::Result<()>>) {
    let directory = tempfile::tempdir().unwrap();
    let token_file = directory.path().join("token");
    std::fs::write(&token_file, TOKEN).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await });
    (
        KubernetesRegistry {
            client: KubernetesClient::mock_http(origin.parse().unwrap(), token_file),
            template_revision: "approved-v1".to_owned(),
            allow_new_registrations: true,
            template: None,
        },
        directory,
        task,
    )
}

fn registration() -> Registration {
    let mut object = serde_json::to_value(Registration::requested(
        "factory",
        "operator",
        "a".repeat(64),
        "approved-v1",
    ))
    .unwrap();
    object["metadata"]["uid"] = json!("fixture-uid");
    object["metadata"]["resourceVersion"] = json!("123");
    serde_json::from_value(object).unwrap()
}

#[tokio::test]
async fn dynamic_checker_resolution_requires_a_live_registration_and_current_grant() {
    let mut ready = serde_json::to_value(registration()).unwrap();
    ready["status"] = json!({
        "state":"running", "stage":"start_server", "deadline":"2099-12-20T00:15:00Z",
        "resourcesPrepared":true, "endpoint":{"ipv4":"192.0.2.10", "port":8777},
        "routeRevision":"sha256:fixture"
    });
    let mut deleting = ready.clone();
    deleting["metadata"]["deletionTimestamp"] = json!("2026-12-20T00:00:00Z");
    let server_path = collection_path();
    let mut mock = Router::new();
    for (id, state) in [("failed", "failed"), ("succeeded", "succeeded")] {
        let mut record = ready.clone();
        record["metadata"]["name"] = json!(id);
        record["spec"]["serverId"] = json!(id);
        record["status"]["state"] = json!(state);
        if state == "failed" {
            record["status"]["errorCode"] = json!("route_rejected");
        }
        mock = mock.route(
            &format!("{server_path}/{id}"),
            get(async move || Json(record)),
        );
    }
    let mock = mock
        .route(
            &format!("{server_path}/factory"),
            get(async move || Json(ready)),
        )
        .route(
            &format!("{server_path}/deleting"),
            get(async move || {
                let mut registration = deleting;
                registration["metadata"]["name"] = json!("deleting");
                registration["spec"]["serverId"] = json!("deleting");
                Json(registration)
            }),
        )
        .route(
            &format!("{server_path}/wrong-id"),
            get(async || Json(registration())),
        )
        .route(
            &format!("{server_path}/pending"),
            get(async || {
                let mut registration = json!(registration());
                registration["metadata"]["name"] = json!("pending");
                registration["spec"]["serverId"] = json!("pending");
                Json(registration)
            }),
        )
        .route(
            &format!("{server_path}/unavailable"),
            get(async || StatusCode::SERVICE_UNAVAILABLE),
        );
    let (registry, _directory, task) = mock_server(mock).await;
    let mut credentials = Credentials::default();
    let with_grants = Caller {
        id: "viewer".to_owned(),
        can_create: false,
        permissions: [
            "factory",
            "deleting",
            "unknown",
            "wrong-id",
            "unavailable",
            "pending",
        ]
        .into_iter()
        .map(|id| (id.to_owned(), Permission::View))
        .collect(),
    };
    let creator = Caller {
        id: "operator".to_owned(),
        can_create: true,
        permissions: BTreeMap::new(),
    };
    let token = "viewer-fixture-token-00000000000000001";
    credentials.insert(with_grants, token).unwrap();
    let operator_token = "operator-fixture-token-00000000000000001";
    let operator = Caller {
        id: "operator".to_owned(),
        can_create: true,
        permissions: ["factory", "pending", "failed", "succeeded"]
            .into_iter()
            .map(|id| (id.to_owned(), Permission::Operate))
            .collect(),
    };
    credentials.insert(operator, operator_token).unwrap();
    let app = Arc::new(App {
        checker: CheckerClient::from_test_client(
            reqwest::Client::builder()
                .no_proxy()
                .resolve(
                    "factory-checker.astro-servers.svc",
                    "127.0.0.1:0".parse().unwrap(),
                )
                .timeout(Duration::from_millis(100))
                .build()
                .unwrap(),
        ),
        credentials,
        provisioning: Some(registry),
        registry: BTreeMap::new(),
        router: None,
    });
    let mut headers = HeaderMap::new();
    headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
    let with_grants = app.identify(&headers).ok().unwrap();
    let scope = app
        .checker_scope(with_grants, "factory", Permission::View)
        .await
        .ok()
        .unwrap();
    assert_eq!(
        scope.origin.as_str(),
        "https://factory-checker.astro-servers.svc:8444/"
    );
    assert_eq!(scope.permission.as_str(), "view");
    assert!(matches!(
        app.checker_scope(&creator, "factory", Permission::View)
            .await,
        Err(ApiError::Forbidden)
    ));
    assert!(matches!(
        app.checker_scope(with_grants, "pending", Permission::Operate)
            .await,
        Err(ApiError::Forbidden)
    ));
    for id in ["unknown", "deleting", "../factory"] {
        assert!(matches!(
            app.checker_scope(with_grants, id, Permission::View).await,
            Err(ApiError::NotFound)
        ));
    }
    for id in ["wrong-id", "unavailable", "pending"] {
        assert!(matches!(
            app.checker_scope(with_grants, id, Permission::View).await,
            Err(ApiError::Upstream)
        ));
    }
    let id = || Ok(crate::adapters::AxumPath("factory".to_owned()));
    assert!(matches!(
        status(State(app.clone()), id(), headers.clone()).await,
        Err(ApiError::Upstream)
    ));
    assert!(matches!(
        players(State(app.clone()), id(), headers).await,
        Err(ApiError::Upstream)
    ));
    for id in ["factory", "pending", "failed"] {
        let request = Request::builder()
            .method("POST")
            .header("authorization", format!("Bearer {operator_token}"))
            .header("idempotency-key", "fixture-action")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"type":"shutdown_server"}"#))
            .unwrap();
        let result = action(
            State(app.clone()),
            Ok(crate::adapters::AxumPath(id.to_owned())),
            request,
        )
        .await;
        let error = result.expect_err("action must be rejected");
        assert!(matches!(error, ApiError::ProvisioningIncomplete), "{id}");
        assert_eq!(error.into_response().status(), StatusCode::CONFLICT, "{id}");
    }
    let mut operator_headers = HeaderMap::new();
    operator_headers.insert(
        "authorization",
        format!("Bearer {operator_token}").parse().unwrap(),
    );
    let operator = app.identify(&operator_headers).ok().unwrap();
    assert!(
        app.checker_scope(operator, "failed", Permission::View)
            .await
            .is_ok()
    );
    assert!(
        app.checker_scope(operator, "succeeded", Permission::Operate)
            .await
            .is_ok()
    );
    task.abort();
}

#[tokio::test]
async fn encodes_the_collection_page_cursor_as_a_query_value() {
    let app = Router::new().route(
        &collection_path(),
        get(async |headers: HeaderMap, uri: Uri| {
            assert_eq!(headers["authorization"], format!("Bearer {TOKEN}"));
            let url = Url::parse(&format!("http://localhost{uri}")).unwrap();
            let query = url.query_pairs().into_owned().collect::<BTreeMap<_, _>>();
            assert_eq!(query.get("limit").map(String::as_str), Some(PAGE_LIMIT));
            let cursor = query.get("continue").map(String::as_str);
            assert!(matches!(cursor, None | Some(CURSOR)));
            Json(json!({
                "apiVersion": GROUP_VERSION,
                "kind": "AstroneerServerList",
                "metadata": {"continue": if cursor.is_none() {CURSOR} else {""}},
                "items": if cursor.is_none() { vec![json!(registration())] } else { vec![] },
            }))
        }),
    );
    let (client, _temp_dir, task) = mock_server(app).await;
    let first = client.list_page("").await.ok().unwrap();
    assert_eq!(first.items[0]["metadata"]["name"], "factory");
    assert_eq!(first.metadata.continuation.as_deref(), Some(CURSOR));
    let last = client
        .list_page(first.metadata.continuation.as_deref().unwrap())
        .await
        .ok()
        .unwrap();
    assert!(last.items.is_empty());
    assert_eq!(last.metadata.continuation.as_deref(), Some(""));
    task.abort();
}

#[tokio::test]
async fn status_patch_rejects_stale_resource_versions_and_recreated_uids() {
    let identity = Arc::new(Mutex::new(("fixture-uid", "123")));
    let app = Router::new()
        .route(
            &format!("{}/factory/status", collection_path()),
            patch(
                async |State(current): State<Arc<Mutex<(&str, &str)>>>,
                       headers: HeaderMap,
                       Json(value): Json<Value>| {
                    assert_eq!(headers["authorization"], format!("Bearer {TOKEN}"));
                    assert_eq!(headers["content-type"], "application/json-patch+json");
                    assert_eq!(value.as_array().unwrap().len(), 3);
                    assert_eq!(
                        value[0],
                        json!({"op":"test","path":"/metadata/uid","value":"fixture-uid"})
                    );
                    assert_eq!(value[1]["op"], "test");
                    assert_eq!(value[1]["path"], "/metadata/resourceVersion");
                    assert_eq!(value[2]["op"], "add");
                    assert_eq!(value[2]["path"], "/status");
                    let status = &value[2]["value"];
                    assert_eq!(status["stage"], "reserve_endpoint");
                    assert_eq!(status["state"], "running");
                    assert_eq!(status["deadline"], "2026-12-20T00:15:00Z");
                    let mut current = current.lock().unwrap();
                    if value[0]["value"] != current.0 || value[1]["value"] != current.1 {
                        return StatusCode::UNPROCESSABLE_ENTITY;
                    }
                    current.1 = "456";
                    StatusCode::OK
                },
            ),
        )
        .with_state(identity.clone());
    let (client, _temp_dir, task) = mock_server(app).await;
    let registration = registration();
    let work = registration.worker_identity().unwrap();
    let status = || Status::reserving("2026-12-20T00:15:00Z".parse().unwrap());
    assert!(client.patch_status(&work, status()).await.is_ok());
    assert!(client.patch_status(&work, status()).await.is_err());
    *identity.lock().unwrap() = ("new-uid", "123");
    assert!(client.patch_status(&work, status()).await.is_err());
    assert_eq!(*identity.lock().unwrap(), ("new-uid", "123"));
    task.abort();
}
