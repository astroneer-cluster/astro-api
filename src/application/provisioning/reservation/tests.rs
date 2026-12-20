use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
};

use chrono::TimeDelta;
use serde_json::{Value, json};

use crate::domain::provisioning::State;

use super::*;

#[derive(Default)]
struct FakeBackend {
    reserve_calls: AtomicUsize,
    confirm_calls: AtomicUsize,
    observation: Mutex<Option<Result<Option<Reservation>, ReservationError>>>,
    status_conflict: AtomicBool,
    errors: Mutex<Vec<ReservationError>>,
    writes: Mutex<Vec<Value>>,
}

impl Backend for FakeBackend {
    async fn reserve(
        &self,
        work: &ReservationWork<'_>,
        _deadline: Instant,
    ) -> Result<Reservation, ReservationError> {
        self.reserve_calls.fetch_add(1, Relaxed);
        assert_eq!(work.identity.id, "factory");
        assert_eq!(work.identity.uid, "fixture-uid");
        if let Some(error) = self.errors.lock().unwrap().pop() {
            return Err(error);
        }
        Ok(assignment())
    }

    async fn confirm(
        &self,
        work: &ReservationWork<'_>,
        _deadline: Instant,
    ) -> Result<Option<Reservation>, ReservationError> {
        self.confirm_calls.fetch_add(1, Relaxed);
        assert_eq!(work.identity.id, "factory");
        assert_eq!(work.identity.uid, "fixture-uid");
        self.observation.lock().unwrap().take().unwrap_or(Ok(None))
    }

    async fn persist(&self, work: &ReservationWork<'_>, status: Status) -> Result<(), Unavailable> {
        assert_eq!(work.identity.resource_version, "42");
        if self.status_conflict.swap(false, Relaxed) {
            return Err(Unavailable);
        }
        self.writes
            .lock()
            .unwrap()
            .push(serde_json::to_value(status).unwrap());
        Ok(())
    }
}

fn assignment() -> Reservation {
    Reservation {
        slot_id: "direct-factory".to_owned(),
        ipv4: "192.0.2.1".parse().unwrap(),
        port: 8777,
        listener_port: 18777,
        game_service_port: 8777,
        advertised_ipv4: "192.0.2.1".parse().unwrap(),
        route_revision: "sha256:fixture".to_owned(),
        playit: false,
    }
}

fn observed() -> DateTime<Utc> {
    "2026-12-20T00:00:00Z".parse().unwrap()
}

fn registration_json(status: Option<Value>) -> Value {
    let mut value = serde_json::to_value(Registration::requested(
        "factory",
        "operator",
        "a".repeat(64),
        "approved-v1",
    ))
    .unwrap();
    value["metadata"]["uid"] = json!("fixture-uid");
    value["metadata"]["resourceVersion"] = json!("42");
    if let Some(status) = status {
        value["status"] = status;
    }
    value
}

fn starting_status(deadline: DateTime<Utc>) -> Value {
    json!({
        "state": "running",
        "stage": "reserve_endpoint",
        "deadline": deadline,
    })
}

#[tokio::test]
async fn records_a_durable_deadline_before_reserving_and_reuses_it_after_restart() {
    let first = FakeBackend::default();
    let now = observed();
    let registration = serde_json::from_value(registration_json(None)).unwrap();
    assert!(reconcile(&first, &registration, now).await.is_ok());
    assert_eq!(first.reserve_calls.load(Relaxed), 0);
    let writes = first.writes.into_inner().unwrap();
    let expected_deadline = now + TimeDelta::minutes(15);
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0]["stage"], "reserve_endpoint");
    assert_eq!(writes[0]["deadline"], json!(expected_deadline));

    let resumed = FakeBackend::default();
    let registration = serde_json::from_value(registration_json(Some(writes[0].clone()))).unwrap();
    assert!(
        reconcile(&resumed, &registration, now + TimeDelta::minutes(1))
            .await
            .is_ok()
    );
    assert_eq!(resumed.reserve_calls.load(Relaxed), 1);
    let writes = resumed.writes.into_inner().unwrap();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0]["stage"], "prepare_resources");
    assert_eq!(writes[0]["deadline"], json!(expected_deadline));
    assert_eq!(
        writes[0]["endpoint"],
        json!({"ipv4":"192.0.2.1", "port":8777})
    );
    assert_eq!(writes[0]["routeRevision"], "sha256:fixture");
    assert_eq!(writes[0]["resourcesPrepared"], false);
    assert_eq!(writes[0]["externalJoin"], "unverified");
    let operation =
        serde_json::from_value::<Registration>(registration_json(Some(writes[0].clone())))
            .unwrap()
            .operation();
    assert_eq!(operation.state, State::Running);
    assert_eq!(
        serde_json::to_value(operation).unwrap()["endpoint"]["port"],
        8777
    );
}

#[tokio::test]
async fn retries_from_a_new_observation_after_a_status_conflict() {
    let backend = FakeBackend::default();
    backend.status_conflict.store(true, Relaxed);
    let now = observed();
    let status = starting_status(now + TimeDelta::minutes(15));
    let readable = serde_json::from_value(registration_json(Some(status))).unwrap();
    assert!(reconcile(&backend, &readable, now).await.is_err());
    assert_eq!(backend.reserve_calls.load(Relaxed), 1);
    assert!(backend.writes.lock().unwrap().is_empty());
    assert!(reconcile(&backend, &readable, now).await.is_ok());
    let saved_status = backend.writes.lock().unwrap()[0].clone();
    let updated = serde_json::from_value(registration_json(Some(saved_status))).unwrap();
    assert!(reconcile(&backend, &updated, now).await.is_ok());
    assert_eq!(backend.reserve_calls.load(Relaxed), 2);
    assert_eq!(backend.writes.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn distinguishes_expiry_conflicts_exhaustion_and_transient_reads() {
    let now = observed();
    for (result, deadline, code) in [
        (
            ReservationError::NoIngressSlot,
            now + TimeDelta::seconds(30),
            Some("no_ingress_slot"),
        ),
        (
            ReservationError::ResourceConflict,
            now + TimeDelta::seconds(30),
            Some("resource_conflict"),
        ),
        (
            ReservationError::InvalidInventory,
            now + TimeDelta::seconds(30),
            None,
        ),
        (
            ReservationError::DeadlineExceeded,
            now + TimeDelta::seconds(30),
            None,
        ),
        (
            ReservationError::Unavailable,
            now,
            Some("provisioning_timeout"),
        ),
    ] {
        let backend = FakeBackend::default();
        backend.errors.lock().unwrap().push(result);
        let registration =
            serde_json::from_value(registration_json(Some(starting_status(deadline)))).unwrap();
        assert!(reconcile(&backend, &registration, now).await.is_ok());
        let writes = backend.writes.into_inner().unwrap();
        assert_eq!(
            backend.reserve_calls.load(Relaxed),
            usize::from(deadline > now)
        );
        if let Some(code) = code {
            assert_eq!(writes.len(), 1);
            assert_eq!(writes[0]["state"], "failed");
            assert_eq!(writes[0]["stage"], "reserve_endpoint");
            assert_eq!(writes[0]["errorCode"], code);
        } else {
            assert!(writes.is_empty());
        }
    }
}

#[tokio::test]
async fn preserves_an_expired_confirmed_assignment_without_allocating() {
    let now = observed();
    let backend = FakeBackend::default();
    let registration =
        serde_json::from_value(registration_json(Some(starting_status(now)))).unwrap();
    *backend.observation.lock().unwrap() = Some(Err(ReservationError::Unavailable));
    assert!(reconcile(&backend, &registration, now).await.is_ok());
    assert!(backend.writes.lock().unwrap().is_empty());

    *backend.observation.lock().unwrap() = Some(Ok(Some(assignment())));
    assert!(reconcile(&backend, &registration, now).await.is_ok());
    assert_eq!(backend.reserve_calls.load(Relaxed), 0);
    assert_eq!(backend.confirm_calls.load(Relaxed), 2);
    let writes = backend.writes.into_inner().unwrap();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0]["state"], "failed");
    assert_eq!(writes[0]["stage"], "reserve_endpoint");
    assert_eq!(writes[0]["errorCode"], "provisioning_timeout");
    assert_eq!(
        writes[0]["endpoint"],
        json!({"ipv4":"192.0.2.1","port":8777})
    );
    assert_eq!(writes[0]["routeRevision"], "sha256:fixture");
    assert_eq!(writes[0]["resourcesPrepared"], false);
}

#[tokio::test]
async fn attaches_an_assignment_committed_after_the_failed_timeout_status() {
    let now = observed();
    let backend = FakeBackend::default();
    let registration =
        serde_json::from_value(registration_json(Some(starting_status(now)))).unwrap();
    assert!(reconcile(&backend, &registration, now).await.is_ok());
    let failed = backend.writes.lock().unwrap()[0].clone();
    assert_eq!(failed["errorCode"], "provisioning_timeout");
    assert!(failed["endpoint"].is_null());
    let terminal = serde_json::from_value(registration_json(Some(failed.clone()))).unwrap();

    let observed_later = now + TimeDelta::seconds(5);
    assert!(reconcile(&backend, &terminal, observed_later).await.is_ok());
    assert_eq!(backend.writes.lock().unwrap().len(), 1);

    *backend.observation.lock().unwrap() = Some(Ok(Some(assignment())));
    assert!(reconcile(&backend, &terminal, observed_later).await.is_ok());
    let writes = backend.writes.into_inner().unwrap();
    assert_eq!(writes.len(), 2);
    for field in [
        "state",
        "stage",
        "errorCode",
        "deadline",
        "resourcesPrepared",
        "externalJoin",
    ] {
        assert_eq!(writes[1][field], failed[field], "{field} changed");
    }
    assert_eq!(
        writes[1]["endpoint"],
        json!({"ipv4":"192.0.2.1","port":8777})
    );
    assert_eq!(writes[1]["routeRevision"], "sha256:fixture");
    assert_eq!(backend.reserve_calls.load(Relaxed), 0);
    assert_eq!(backend.confirm_calls.load(Relaxed), 3);
}

#[tokio::test]
async fn skips_invalid_deleted_and_unversioned_registrations() {
    let now = observed();
    for (field, value) in [
        ("uid", json!("bad\nuid")),
        ("resourceVersion", json!(" ")),
        ("deletionTimestamp", json!(now)),
        ("namespace", json!("foreign")),
    ] {
        let backend = FakeBackend::default();
        let mut raw = registration_json(None);
        raw["metadata"][field] = value;
        let registration = serde_json::from_value(raw).unwrap();
        assert!(reconcile(&backend, &registration, now).await.is_ok());
        assert_eq!(backend.reserve_calls.load(Relaxed), 0);
        assert!(backend.writes.into_inner().unwrap().is_empty());
    }
}
