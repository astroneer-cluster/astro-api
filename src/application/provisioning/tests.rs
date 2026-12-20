use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};

use serde_json::json;

use super::*;
use crate::domain::{
    Permission,
    provisioning::{Stage, State},
};

#[derive(Default)]
struct DurableRegistry {
    stored: Mutex<Option<Registration>>,
    lose_response: AtomicBool,
    paused: AtomicBool,
}

impl Registry for DurableRegistry {
    async fn create(&self, mut requested: Registration) -> Result<Registration, CreateError> {
        if self.paused.load(Ordering::Relaxed) {
            return Err(CreateError::Paused);
        }
        tokio::task::yield_now().await;
        let mut stored = self.stored.lock().unwrap();
        if stored.is_some() {
            return Err(CreateError::Conflict);
        }
        requested.metadata.uid = Some("stable-kubernetes-uid".to_owned());
        *stored = Some(requested.clone());
        if self.lose_response.swap(false, Ordering::Relaxed) {
            Err(CreateError::Unconfirmed)
        } else {
            Ok(requested)
        }
    }

    async fn get(&self, id: &str) -> Result<Option<Registration>, Unavailable> {
        Ok(self
            .stored
            .lock()
            .unwrap()
            .as_ref()
            .filter(|r| r.metadata.name == id)
            .cloned())
    }
}

#[tokio::test]
async fn paused_intake_replays_and_polls_without_creating_another_registration() {
    let registry = DurableRegistry::default();
    let owner = caller("owner", true, false);
    let original = submit(&registry, &owner, "factory", "key", "approved-v1")
        .await
        .unwrap();
    registry.paused.store(true, Ordering::Relaxed);
    let replay = submit(&registry, &owner, "factory", "key", "approved-v1")
        .await
        .unwrap();
    assert_eq!(replay.operation_id, original.operation_id);
    assert!(
        lookup(&registry, &owner, "factory", &original.operation_id)
            .await
            .is_ok()
    );
    assert!(matches!(
        submit(&registry, &owner, "other-server", "new-key", "approved-v1").await,
        Err(IntakeError::Unavailable)
    ));
}

fn caller(id: &str, can_create: bool, can_view: bool) -> Caller {
    Caller {
        id: id.to_owned(),
        permissions: can_view
            .then(|| ("factory".to_owned(), Permission::View))
            .into_iter()
            .collect(),
        can_create,
    }
}

#[tokio::test]
async fn arbitrates_concurrent_creates_and_recovers_a_lost_receipt() {
    let registry = DurableRegistry::default();
    registry.lose_response.store(true, Ordering::Relaxed);
    let owner = caller("owner", true, false);
    let first = submit(&registry, &owner, "factory", "same-key", "template-v1");
    let second = submit(&registry, &owner, "factory", "same-key", "template-v1");
    let (first, second) = tokio::join!(first, second);
    let first = first.unwrap();
    let second = second.unwrap();
    assert_eq!(first.operation_id, second.operation_id);
    assert_eq!(first.state, State::Pending);
    assert_eq!(first.stage, Stage::ReserveEndpoint);
    assert_eq!(
        registry
            .stored
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .spec
            .template_revision,
        "template-v1"
    );

    let restarted = submit(&registry, &owner, "factory", "same-key", "template-v2")
        .await
        .unwrap();
    assert_eq!(restarted.operation_id, first.operation_id);
    let outsider = caller("another", true, false);
    assert!(matches!(
        submit(&registry, &outsider, "factory", "same-key", "template-v2").await,
        Err(IntakeError::Conflict)
    ));
    assert!(matches!(
        submit(&registry, &owner, "factory", "different-key", "template-v2").await,
        Err(IntakeError::Conflict)
    ));
}

#[tokio::test]
async fn operation_lookup_uses_current_create_or_server_view_permission() {
    let registry = DurableRegistry::default();
    let owner = caller("owner", true, false);
    let accepted = submit(&registry, &owner, "factory", "key", "template-v1")
        .await
        .unwrap();
    let lookup = |caller| lookup(&registry, caller, "factory", &accepted.operation_id);
    let viewer = caller("viewer", false, true);
    let revoked_owner = caller("owner", false, false);
    let outsider = caller("other", true, false);
    let viewed = lookup(&viewer).await.unwrap();
    let wire = serde_json::to_value(viewed).unwrap();
    assert_eq!(
        wire,
        json!({"server_id":"factory", "operation_id":accepted.operation_id, "state":"pending", "stage":"reserve_endpoint", "external_join":"unverified"})
    );
    assert_eq!(
        lookup(&owner).await.unwrap().operation_id,
        accepted.operation_id
    );
    assert!(matches!(
        lookup(&revoked_owner).await,
        Err(IntakeError::NotFound)
    ));
    assert!(matches!(
        lookup(&outsider).await,
        Err(IntakeError::NotFound)
    ));
    assert!(matches!(
        super::lookup(&registry, &owner, "second", &accepted.operation_id).await,
        Err(IntakeError::NotFound)
    ));
    assert!(matches!(
        super::lookup(
            &registry,
            &owner,
            "factory",
            "api-550e8400-e29b-41d4-a716-446655440000"
        )
        .await,
        Err(IntakeError::NotFound)
    ));
}

#[tokio::test]
async fn projects_terminal_failure_and_refuses_an_untrusted_registration() {
    let registry = DurableRegistry::default();
    let owner = caller("owner", true, false);
    let accepted = submit(&registry, &owner, "factory", "key", "template-v1")
        .await
        .unwrap();
    let mut record =
        serde_json::to_value(registry.stored.lock().unwrap().as_ref().unwrap()).unwrap();
    record["status"] = json!({
        "state":"failed", "stage":"reserve_endpoint", "deadline":"2026-12-19T00:01:00Z",
        "errorCode":"no_ingress_slot",
    });
    *registry.stored.lock().unwrap() = Some(serde_json::from_value(record.clone()).unwrap());
    let replay = submit(&registry, &owner, "factory", "key", "template-v2")
        .await
        .unwrap();
    assert!(!replay.state.active());
    assert_eq!(
        serde_json::to_value(replay).unwrap(),
        json!({
            "server_id":"factory", "operation_id":accepted.operation_id, "state":"failed",
            "stage":"reserve_endpoint", "error":{"code":"no_ingress_slot"}, "external_join":"unverified",
        })
    );

    record["metadata"]["uid"] = json!("");
    *registry.stored.lock().unwrap() = Some(serde_json::from_value(record).unwrap());
    assert!(matches!(
        lookup(&registry, &owner, "factory", &accepted.operation_id).await,
        Err(IntakeError::Unavailable)
    ));
}

#[tokio::test]
async fn exposes_the_reserved_game_port_and_refuses_zero() {
    let registry = DurableRegistry::default();
    let owner = caller("owner", true, false);
    let accepted = submit(&registry, &owner, "factory", "key", "template-v1")
        .await
        .unwrap();
    let mut record =
        serde_json::to_value(registry.stored.lock().unwrap().as_ref().unwrap()).unwrap();
    record["status"] = json!({
        "state":"running", "stage":"prepare_resources", "deadline":"2026-12-19T00:01:00Z",
        "endpoint":{"ipv4":"192.0.2.3","port":35769},
    });
    *registry.stored.lock().unwrap() = Some(serde_json::from_value(record.clone()).unwrap());
    let observed = lookup(&registry, &owner, "factory", &accepted.operation_id)
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(observed).unwrap()["endpoint"],
        json!({"ipv4":"192.0.2.3","port":35769})
    );

    record["status"]["endpoint"]["port"] = json!(0);
    *registry.stored.lock().unwrap() = Some(serde_json::from_value(record).unwrap());
    assert!(matches!(
        lookup(&registry, &owner, "factory", &accepted.operation_id).await,
        Err(IntakeError::Unavailable)
    ));
}

#[tokio::test]
async fn pending_registration_checks_the_lifecycle_grant_before_its_state() {
    let registry = DurableRegistry::default();
    let owner = caller("owner", true, false);
    submit(&registry, &owner, "factory", "key", "template-v1")
        .await
        .unwrap();
    let registration = registry.stored.lock().unwrap().clone().unwrap();
    assert!(matches!(
        lifecycle_access(Permission::View, Permission::Operate, &registration),
        Err(LifecycleError::Forbidden)
    ));
    assert!(matches!(
        lifecycle_access(Permission::Operate, Permission::Operate, &registration),
        Err(LifecycleError::Pending)
    ));
}
