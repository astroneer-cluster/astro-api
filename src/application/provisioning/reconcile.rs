use std::time::Instant;

use chrono::{DateTime, Utc};

use crate::domain::{
    lifecycle::State as LifecycleState,
    provisioning::{ErrorCode, Registration, RegistrationIdentity, Stage, Status},
    reservations::{Reservation, ReservationError},
};

use super::Unavailable;

pub(crate) trait Backend: Send + Sync {
    fn assigned(
        &self,
        identity: &RegistrationIdentity<'_>,
        deadline: Instant,
    ) -> impl Future<Output = Result<Option<Reservation>, ReservationError>> + Send;

    fn prepare(
        &self,
        identity: &RegistrationIdentity<'_>,
        template_revision: &str,
        assignment: &Reservation,
    ) -> impl Future<Output = Result<(), StageError>> + Send;

    fn route(
        &self,
        identity: &RegistrationIdentity<'_>,
        revision: &str,
    ) -> impl Future<Output = Result<RouteProgress, StageError>> + Send;

    fn start(
        &self,
        identity: &RegistrationIdentity<'_>,
        revision: &str,
        key: &str,
    ) -> impl Future<Output = Result<InitialStart, StageError>> + Send;

    fn operation(
        &self,
        identity: &RegistrationIdentity<'_>,
        revision: &str,
        operation_id: &str,
    ) -> impl Future<Output = Result<InitialStart, StageError>> + Send;

    fn persist(
        &self,
        identity: &RegistrationIdentity<'_>,
        status: Status,
    ) -> impl Future<Output = Result<(), Unavailable>> + Send;
}

pub(crate) enum StageError {
    Retry,
    Failed(ErrorCode),
}

#[derive(PartialEq, Eq)]
pub(crate) enum RouteProgress {
    Pending,
    Installed,
    Ready,
}

pub(crate) struct InitialStart {
    pub operation_id: String,
    pub state: LifecycleState,
    pub failure: Option<ErrorCode>,
}

pub(crate) async fn reconcile(
    backend: &impl Backend,
    registration: &Registration,
    observed_at: DateTime<Utc>,
) -> Result<(), Unavailable> {
    let Some(identity) = registration.worker_identity() else {
        return Ok(());
    };
    let Some((stage, status)) = registration.active_reconciliation() else {
        return Ok(());
    };
    let remaining = (status.deadline - observed_at).to_std().unwrap_or_default();
    if remaining.is_zero() {
        return backend
            .persist(&identity, status.failed(ErrorCode::ProvisioningTimeout))
            .await;
    }
    let deadline = Instant::now() + remaining;
    let result = tokio::time::timeout_at(deadline.into(), async {
        let assignment = match backend.assigned(&identity, deadline).await {
            Ok(Some(assignment)) if status.matches_assignment(&assignment) => assignment,
            Ok(_) | Err(ReservationError::ResourceConflict) => {
                return Err(StageError::Failed(ErrorCode::ResourceConflict));
            }
            Err(_) => return Err(StageError::Retry),
        };
        let revision = &assignment.route_revision;
        match stage {
            Stage::PrepareResources => {
                backend
                    .prepare(&identity, &registration.spec.template_revision, &assignment)
                    .await?;
                Ok(status.prepared())
            }
            Stage::InstallRoute => match backend.route(&identity, revision).await? {
                RouteProgress::Pending => Err(StageError::Retry),
                RouteProgress::Installed | RouteProgress::Ready => Ok(status.installed()),
            },
            Stage::StartServer => {
                reconcile_start(backend, registration, &identity, status, revision).await
            }
            Stage::ReserveEndpoint => Err(StageError::Retry),
        }
    })
    .await;
    let next = match result {
        Ok(Ok(status)) => status,
        Ok(Err(StageError::Failed(error))) => status.failed(error),
        Ok(Err(StageError::Retry)) | Err(_) => return Ok(()),
    };
    backend.persist(&identity, next).await
}

async fn reconcile_start(
    backend: &impl Backend,
    registration: &Registration,
    identity: &RegistrationIdentity<'_>,
    status: &Status,
    revision: &str,
) -> Result<Status, StageError> {
    if let Some(operation_id) = &status.startup_operation_id {
        let operation = backend.operation(identity, revision, operation_id).await?;
        return match operation.state {
            LifecycleState::Succeeded
                if backend.route(identity, revision).await? == RouteProgress::Ready =>
            {
                Ok(status.succeeded())
            }
            LifecycleState::Failed | LifecycleState::Interrupted => Err(StageError::Failed(
                operation.failure.unwrap_or(ErrorCode::ProvisioningTimeout),
            )),
            _ => Err(StageError::Retry),
        };
    }
    if backend.route(identity, revision).await? == RouteProgress::Pending {
        return Err(StageError::Retry);
    }
    let key = format!("provision-start:{}", registration.spec.operation_id);
    let operation = backend.start(identity, revision, &key).await?;
    Ok(status.starting(operation.operation_id))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use serde_json::{Value, json};

    use super::*;
    use crate::domain::reservations::{Inventory, SlotPool};

    const FIXTURE: &str = include_str!("../../../tests/fixtures/first-start.json");
    const DIRECT_INVENTORY: &str = include_str!("../../../tests/fixtures/reservations.json");

    struct TestBackend {
        direct: bool,
        route: Mutex<RouteProgress>,
        keys: Mutex<Vec<String>>,
        writes: Mutex<Vec<Value>>,
        polls: Mutex<Vec<String>>,
        prepared: Mutex<usize>,
    }

    impl Backend for TestBackend {
        async fn assigned(
            &self,
            identity: &RegistrationIdentity<'_>,
            _: Instant,
        ) -> Result<Option<Reservation>, ReservationError> {
            let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
            let registration = &fixture["registration"];
            assert_eq!(identity.uid, registration["metadata"]["uid"]);
            if self.direct {
                return Inventory::parse(DIRECT_INVENTORY)?.confirmed(
                    identity.id,
                    identity.uid,
                    &SlotPool::DirectV1(["slot-03".to_owned()].into()),
                );
            }
            Ok(Some(Reservation {
                slot_id: fixture["slotId"].as_str().unwrap().to_owned(),
                ipv4: "192.0.2.3".parse().unwrap(),
                port: 35769,
                listener_port: 35769,
                game_service_port: 35769,
                advertised_ipv4: "192.0.2.3".parse().unwrap(),
                route_revision: registration["status"]["routeRevision"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
                playit: true,
            }))
        }

        async fn prepare(
            &self,
            _: &RegistrationIdentity<'_>,
            revision: &str,
            _: &Reservation,
        ) -> Result<(), StageError> {
            assert_eq!(
                revision,
                if self.direct {
                    "direct-v1-1"
                } else {
                    "playit-v2-1"
                }
            );
            *self.prepared.lock().unwrap() += 1;
            Ok(())
        }

        async fn route(
            &self,
            _: &RegistrationIdentity<'_>,
            _: &str,
        ) -> Result<RouteProgress, StageError> {
            Ok(match *self.route.lock().unwrap() {
                RouteProgress::Pending => RouteProgress::Pending,
                RouteProgress::Installed => RouteProgress::Installed,
                RouteProgress::Ready => RouteProgress::Ready,
            })
        }

        async fn start(
            &self,
            _: &RegistrationIdentity<'_>,
            _: &str,
            key: &str,
        ) -> Result<InitialStart, StageError> {
            let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
            assert_eq!(key, fixture["idempotencyKey"]);
            let mut keys = self.keys.lock().unwrap();
            keys.push(key.to_owned());
            if keys.len() == 1 {
                return Err(StageError::Retry);
            }
            Ok(InitialStart {
                operation_id: fixture["registration"]["status"]["startupOperationId"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
                state: LifecycleState::Running,
                failure: None,
            })
        }

        async fn operation(
            &self,
            _: &RegistrationIdentity<'_>,
            _: &str,
            id: &str,
        ) -> Result<InitialStart, StageError> {
            self.polls.lock().unwrap().push(id.to_owned());
            Ok(InitialStart {
                operation_id: id.to_owned(),
                state: LifecycleState::Succeeded,
                failure: None,
            })
        }

        async fn persist(
            &self,
            _: &RegistrationIdentity<'_>,
            status: Status,
        ) -> Result<(), Unavailable> {
            self.writes.lock().unwrap().push(json!(status));
            Ok(())
        }
    }

    #[tokio::test]
    async fn playit_restarts_between_stages_and_reuses_the_durable_start() {
        recover_stages(false).await;
    }

    #[tokio::test]
    async fn direct_v1_restarts_between_stages_and_reuses_the_durable_start() {
        recover_stages(true).await;
    }

    async fn recover_stages(direct: bool) {
        let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
        let mut registration = fixture["registration"].clone();
        let operation = registration["status"]
            .as_object_mut()
            .unwrap()
            .remove("startupOperationId")
            .unwrap();
        registration["status"]["stage"] = json!("prepare_resources");
        registration["status"]["resourcesPrepared"] = json!(false);
        if direct {
            registration["spec"]["templateRevision"] = json!("direct-v1-1");
            registration["status"]["endpoint"]["port"] = json!(8777);
            registration["status"]["routeRevision"] =
                json!("sha256:4f869d4f472e11047c633097472045c06dc51379a006ed8e6d6c83abffbf7171");
        }
        let backend = TestBackend {
            direct,
            route: Mutex::new(RouteProgress::Pending),
            keys: Mutex::new(Vec::new()),
            writes: Mutex::new(Vec::new()),
            polls: Mutex::new(Vec::new()),
            prepared: Mutex::new(0),
        };
        let step = |registration: &Value| {
            let observed = "2026-12-19T12:02:00Z".parse().unwrap();
            let registration: Registration = serde_json::from_value(registration.clone()).unwrap();
            let backend = &backend;
            async move {
                assert!(reconcile(backend, &registration, observed).await.is_ok());
            }
        };
        step(&registration).await;
        assert_eq!(*backend.prepared.lock().unwrap(), 1);
        registration["status"] = backend.writes.lock().unwrap().pop().unwrap();
        assert_eq!(registration["status"]["stage"], "install_route");
        step(&registration).await;
        assert!(backend.writes.lock().unwrap().is_empty());
        *backend.route.lock().unwrap() = RouteProgress::Installed;
        step(&registration).await;
        registration["status"] = backend.writes.lock().unwrap().pop().unwrap();
        assert_eq!(registration["status"]["stage"], "start_server");
        step(&registration).await;
        assert!(backend.writes.lock().unwrap().is_empty());
        step(&registration).await;
        registration["status"] = backend.writes.lock().unwrap().pop().unwrap();
        assert_eq!(registration["status"]["startupOperationId"], operation);
        *backend.route.lock().unwrap() = RouteProgress::Pending;
        step(&registration).await;
        assert!(backend.writes.lock().unwrap().is_empty());
        *backend.route.lock().unwrap() = RouteProgress::Ready;
        step(&registration).await;
        let final_status = backend.writes.lock().unwrap().pop().unwrap();
        assert_eq!(final_status["state"], "succeeded");
        assert_eq!(final_status["externalJoin"], "unverified");
        assert_eq!(final_status["startupOperationId"], operation);
        assert_eq!(final_status["deadline"], registration["status"]["deadline"]);
        assert_eq!(backend.keys.lock().unwrap().len(), 2);
        assert_eq!(
            *backend.polls.lock().unwrap(),
            vec![operation.as_str().unwrap(); 2]
        );
    }
}
