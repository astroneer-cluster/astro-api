use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::get,
};
use serde_json::{Value, json};
use tokio::{net::TcpListener, sync::Barrier, task::JoinHandle};

use super::*;

const FIXTURE: &str = include_str!("../../../tests/fixtures/reservations.json");

struct MockConfigMap {
    document: Mutex<Value>,
    reads: AtomicUsize,
    writes: AtomicUsize,
    stale_writes: AtomicUsize,
    first_reads: Option<Barrier>,
    lose_response: AtomicBool,
}

impl MockConfigMap {
    fn new(race: bool, lose_response: bool) -> Self {
        Self {
            document: Mutex::new(json!({
                "apiVersion": "v1",
                "kind": "ConfigMap",
                "metadata": {
                    "name": "astro-route-reservations", "namespace": "astro-servers",
                    "resourceVersion": "42", "labels": {"retained": "true"}
                },
                "data": {"reservations.json": FIXTURE, "other": "preserved"}
            })),
            reads: 0.into(),
            writes: 0.into(),
            stale_writes: 0.into(),
            first_reads: race.then(|| Barrier::new(2)),
            lose_response: lose_response.into(),
        }
    }

    async fn serve(
        self: Arc<Self>,
    ) -> (
        Reservations,
        tempfile::TempDir,
        JoinHandle<Result<(), std::io::Error>>,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let token_file = tmp.path().join("token");
        std::fs::write(&token_file, "fixture-token\n").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .route(
                "/api/v1/namespaces/astro-servers/configmaps/astro-route-reservations",
                get(read).put(write),
            )
            .with_state(self);
        let task = tokio::spawn(async move { axum::serve(listener, app).await });
        let client = Reservations {
            kubernetes: KubernetesClient::mock_http(origin.parse().unwrap(), token_file),
            pool: SlotPool::Legacy,
        };
        (client, tmp, task)
    }
}

async fn read(State(state): State<Arc<MockConfigMap>>, headers: HeaderMap) -> impl IntoResponse {
    assert_eq!(headers["authorization"], "Bearer fixture-token");
    let document = state.document.lock().unwrap().clone();
    if state.reads.fetch_add(1, Relaxed) < 2
        && let Some(barrier) = &state.first_reads
    {
        barrier.wait().await;
    }
    Json(document)
}

async fn write(
    State(state): State<Arc<MockConfigMap>>,
    headers: HeaderMap,
    Json(mut update): Json<Value>,
) -> impl IntoResponse {
    assert_eq!(headers["authorization"], "Bearer fixture-token");
    state.writes.fetch_add(1, Relaxed);
    let mut current = state.document.lock().unwrap();
    if current["metadata"]["resourceVersion"] != update["metadata"]["resourceVersion"] {
        state.stale_writes.fetch_add(1, Relaxed);
        return StatusCode::CONFLICT;
    }
    update["metadata"]["resourceVersion"] = json!("43");
    *current = update;
    if state.lose_response.swap(false, Relaxed) {
        StatusCode::SERVICE_UNAVAILABLE
    } else {
        StatusCode::OK
    }
}

#[tokio::test]
async fn rejects_a_positional_slot_without_updating_kubernetes() {
    let mock = Arc::new(MockConfigMap::new(false, false));
    mock.document.lock().unwrap()["data"]["reservations.json"] =
        json!(r#"{"version":1,"slots":[["slot-a","192.0.2.9",8777,18779,8777,"192.0.2.9"]]}"#);
    let (client, _tmp, task) = mock.clone().serve().await;
    let deadline = Instant::now() + Duration::from_secs(3);
    let result = client.reserve("new-server", "uid-new", deadline).await;
    assert_eq!(
        (result, mock.writes.load(Relaxed)),
        (Err(ReservationError::InvalidInventory), 0),
    );
    task.abort();
}

#[tokio::test]
async fn confirms_existing_v2_ownership_without_writing_or_allocating() {
    let mock = Arc::new(MockConfigMap::new(false, false));
    mock.document.lock().unwrap()["data"]["reservations.json"] =
        json!(include_str!("../../../tests/fixtures/reservations-v2.json"));
    let (client, _tmp, task) = mock.clone().serve().await;
    let deadline = Instant::now() + Duration::from_secs(3);
    let confirmed = client
        .reserve(
            "contract-test",
            "84c0d959-a65d-40cd-bbc1-947991ebc532",
            deadline,
        )
        .await
        .unwrap();
    assert_eq!(confirmed.port, 35769);
    assert_eq!(
        client.reserve("new-server", "uid-new", deadline).await,
        Err(ReservationError::Unavailable)
    );
    assert_eq!(mock.writes.load(Relaxed), 0);
    task.abort();
}

#[tokio::test]
async fn v2_claim_has_one_winner_and_recovers_an_ambiguous_commit() {
    let mock = Arc::new(MockConfigMap::new(true, true));
    let original: Value =
        serde_json::from_str(include_str!("../../../tests/fixtures/reservations-v2.json")).unwrap();
    mock.document.lock().unwrap()["data"][INVENTORY_KEY] = json!(original.to_string());
    let (mut client, _tmp, task) = mock.clone().serve().await;
    client.pool = SlotPool::PlayitV2(["slot-04".to_owned()].into());
    let deadline = Instant::now() + Duration::from_secs(3);
    let (first, second) = tokio::join!(
        client.reserve("new-first", "uid-first", deadline),
        client.reserve("new-second", "uid-second", deadline)
    );
    let (winner, server, uid) = match (first, second) {
        (Ok(winner), Err(ReservationError::NoIngressSlot)) => (winner, "new-first", "uid-first"),
        (Err(ReservationError::NoIngressSlot), Ok(winner)) => (winner, "new-second", "uid-second"),
        results => panic!("expected one winner and one exhausted request: {results:?}"),
    };
    assert_eq!(winner.slot_id, "slot-04");
    assert_eq!(winner.port, 35770);
    assert_eq!(client.reserve(server, uid, deadline).await, Ok(winner));
    assert_eq!(mock.stale_writes.load(Relaxed), 1);
    let document = mock.document.lock().unwrap();
    let updated: Value =
        serde_json::from_str(document["data"][INVENTORY_KEY].as_str().unwrap()).unwrap();
    let mut expected = original;
    expected["slots"][3]["owner"] = json!({"kind":"registration","serverId":server,"uid":uid});
    assert_eq!(updated, expected);
    assert_eq!(document["data"]["other"], "preserved");
    task.abort();
}

#[tokio::test]
async fn playit_allowlist_fails_closed_on_wrong_inventory_or_slot() {
    let mock = Arc::new(MockConfigMap::new(false, false));
    let (mut client, _tmp, task) = mock.clone().serve().await;
    client.pool = SlotPool::PlayitV2(["slot-01".to_owned()].into());
    let deadline = Instant::now() + Duration::from_secs(3);
    assert_eq!(
        client.reserve("new-server", "uid-new", deadline).await,
        Err(ReservationError::InvalidInventory)
    );
    mock.document.lock().unwrap()["data"][INVENTORY_KEY] =
        json!(include_str!("../../../tests/fixtures/reservations-v2.json"));
    assert_eq!(
        client.reserve("new-server", "uid-new", deadline).await,
        Err(ReservationError::InvalidInventory)
    );
    assert_eq!(mock.writes.load(Relaxed), 0);
    task.abort();
}

#[tokio::test]
async fn direct_allowlist_rejects_unusable_ipv4_before_updating_kubernetes() {
    let mock = Arc::new(MockConfigMap::new(false, false));
    let (mut client, _tmp, task) = mock.clone().serve().await;
    client.pool = SlotPool::DirectV1(["slot-04".to_owned()].into());
    for ip in ["0.0.0.0", "127.0.0.2", "224.0.0.1", "255.255.255.255"] {
        let mut inventory: Value = serde_json::from_str(FIXTURE).unwrap();
        inventory["slots"][3]["ipv4"] = json!(ip);
        inventory["slots"][3]["advertisedIpv4"] = json!(ip);
        mock.document.lock().unwrap()["data"][INVENTORY_KEY] = json!(inventory.to_string());
        let deadline = Instant::now() + Duration::from_secs(3);
        assert_eq!(
            client.reserve("new-server", "uid-new", deadline).await,
            Err(ReservationError::InvalidInventory),
            "{ip}"
        );
        assert_eq!(mock.writes.load(Relaxed), 0);
    }
    task.abort();
}

#[tokio::test]
async fn two_reconcilers_cannot_win_the_last_slot() {
    let mock = Arc::new(MockConfigMap::new(true, false));
    let (client, _tmp, task) = mock.clone().serve().await;
    let deadline = Instant::now() + Duration::from_secs(3);
    let (first, second) = tokio::join!(
        client.reserve("new-first", "uid-first", deadline),
        client.reserve("new-second", "uid-second", deadline)
    );
    let (winner, loser) = match (first, second) {
        (Ok(winner), Err(loser)) | (Err(loser), Ok(winner)) => (winner, loser),
        results => panic!("expected one durable endpoint and one failure: {results:?}"),
    };
    assert_eq!(winner.slot_id, "slot-04");
    assert_eq!(loser, ReservationError::NoIngressSlot);
    assert_eq!(mock.stale_writes.load(Relaxed), 1);
    let document = mock.document.lock().unwrap();
    assert_eq!(document["metadata"]["labels"]["retained"], "true");
    assert_eq!(document["data"]["other"], "preserved");
    task.abort();
}

#[tokio::test]
async fn recovers_a_committed_reservation_after_an_ambiguous_reply() {
    let mock = Arc::new(MockConfigMap::new(false, true));
    let (client, _tmp, task) = mock.clone().serve().await;
    let deadline = Instant::now() + Duration::from_secs(3);
    let confirmed = client
        .reserve("new-server", "uid-new", deadline)
        .await
        .unwrap();
    let replay = client
        .reserve("new-server", "uid-new", deadline)
        .await
        .unwrap();
    assert_eq!(confirmed, replay);
    assert_eq!(confirmed.slot_id, "slot-04");
    let document = mock.document.lock().unwrap();
    let inventory: Value =
        serde_json::from_str(document["data"]["reservations.json"].as_str().unwrap()).unwrap();
    assert_eq!(
        inventory["slots"][3]["owner"],
        json!({"kind":"registration","serverId":"new-server","uid":"uid-new"})
    );
    task.abort();
}

#[tokio::test]
async fn read_only_confirmation_keeps_a_deleted_uid_slot_unavailable_to_its_replacement() {
    let mock = Arc::new(MockConfigMap::new(false, false));
    let (client, _tmp, task) = mock.clone().serve().await;
    let deadline = Instant::now() + Duration::from_secs(3);
    assert_eq!(
        client.confirm("orphaned-server", "old-uid", deadline).await,
        Ok(None)
    );
    assert_eq!(mock.writes.load(Relaxed), 0);

    let old = client
        .reserve("orphaned-server", "old-uid", deadline)
        .await
        .unwrap();
    assert_eq!(
        client.confirm("orphaned-server", "old-uid", deadline).await,
        Ok(Some(old))
    );
    assert_eq!(
        client.confirm("orphaned-server", "new-uid", deadline).await,
        Err(ReservationError::ResourceConflict)
    );
    assert_eq!(
        client.reserve("orphaned-server", "new-uid", deadline).await,
        Err(ReservationError::ResourceConflict)
    );
    assert_eq!(mock.writes.load(Relaxed), 1);
    assert!(matches!(
        client
            .reserve("different-server", "different-uid", deadline)
            .await,
        Err(ReservationError::NoIngressSlot)
    ));
    task.abort();
}

#[tokio::test]
async fn reservation_deadline_bounds_a_stalled_config_map_read() {
    let mock = Arc::new(MockConfigMap::new(true, false));
    let (client, _tmp, task) = mock.clone().serve().await;
    let deadline = Instant::now() + Duration::from_millis(300);
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        client.reserve("new-server", "uid-new", deadline),
    )
    .await
    .expect("reservation exceeded its deadline");
    assert_eq!(result, Err(ReservationError::DeadlineExceeded));
    assert_eq!(mock.reads.load(Relaxed), 1);
    assert_eq!(
        mock.document.lock().unwrap()["metadata"]["resourceVersion"],
        "42"
    );
    task.abort();
}
