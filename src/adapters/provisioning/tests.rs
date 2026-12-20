use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, Uri},
    routing::{get, patch},
};
use reqwest::Url;
use tempfile::TempDir;
use tokio::{net::TcpListener, task::JoinHandle};

use super::*;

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
