use std::time::SystemTime;

use chrono::{DateTime, TimeDelta, Utc};
use reqwest::{Method, RequestBuilder, Response, StatusCode, header};
use serde::Deserialize;
use serde_json::json;

use crate::{
    application::provisioning::reconcile::{InitialStart, RouteProgress, StageError},
    domain::{
        Caller, Permission,
        lifecycle::{Action, State},
        management::OperationRef,
        provisioning::{ErrorCode, PROVISIONER_ACTOR, RegistrationIdentity},
    },
};

use super::{
    RouterClient,
    internal::{self, MAX_RESULT_BYTES, Scope},
};

#[derive(Deserialize)]
struct RouterStatus {
    server_id: String,
    registration_uid: String,
    observed_state: String,
    route: Route,
    pod_uid: Option<String>,
    pvc_uid: Option<String>,
    game_started_at: Option<DateTime<Utc>>,
    checked_at: Option<DateTime<Utc>>,
}

#[derive(Deserialize)]
struct Route {
    state: RouteState,
    revision: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum RouteState {
    Pending,
    Installed,
    Rejected,
}

#[derive(Deserialize)]
struct RouterStart {
    server_id: String,
    registration_uid: String,
    route_revision: String,
    operation_id: String,
    action: Action,
    state: State,
    reason: Option<String>,
}

#[derive(Deserialize)]
struct Failure {
    reason: String,
}

impl RouterClient {
    pub(in crate::adapters) async fn route_progress(
        &self,
        identity: &RegistrationIdentity<'_>,
        revision: &str,
    ) -> Result<RouteProgress, StageError> {
        let response = self
            .provisioning_request(
                Method::GET,
                identity.id,
                &format!("/servers/{}", identity.id),
            )
            .send()
            .await
            .map_err(|_| StageError::Retry)?;
        if response.status() != StatusCode::OK {
            return Err(router_failure(response).await);
        }
        let status: RouterStatus = internal::read_json(response, MAX_RESULT_BYTES)
            .await
            .ok_or(StageError::Retry)?;
        if status.server_id != identity.id || status.registration_uid != identity.uid {
            return Err(StageError::Failed(ErrorCode::ResourceConflict));
        }
        match status.route.state {
            RouteState::Pending => Ok(RouteProgress::Pending),
            RouteState::Installed if status.route.revision.as_deref() == Some(revision) => {
                let has_uid = |uid: Option<String>| uid.is_some_and(|uid| !uid.trim().is_empty());
                if status.observed_state == "ready"
                    && has_uid(status.pod_uid)
                    && has_uid(status.pvc_uid)
                    && fresh_observation(status.game_started_at, status.checked_at)
                {
                    Ok(RouteProgress::Ready)
                } else {
                    Ok(RouteProgress::Installed)
                }
            }
            RouteState::Installed | RouteState::Rejected => {
                Err(StageError::Failed(ErrorCode::RouteRejected))
            }
        }
    }

    pub(in crate::adapters) async fn submit_provisioning_start(
        &self,
        identity: &RegistrationIdentity<'_>,
        revision: &str,
        key: &str,
    ) -> Result<InitialStart, StageError> {
        let response = self
            .provisioning_request(
                Method::POST,
                identity.id,
                &format!("/servers/{}/start", identity.id),
            )
            .header(header::CONTENT_TYPE, "application/json")
            .header("idempotency-key", key)
            .body(json!({"route_revision": revision}).to_string())
            .send()
            .await
            .map_err(|_| StageError::Retry)?;
        let status = response.status();
        if !matches!(status, StatusCode::OK | StatusCode::ACCEPTED) {
            return Err(router_failure(response).await);
        }
        let started = read_start(response, identity, revision).await?;
        if started.state.active() != (status == StatusCode::ACCEPTED) {
            return Err(StageError::Retry);
        }
        Ok(started)
    }

    pub(in crate::adapters) async fn provisioning_operation(
        &self,
        identity: &RegistrationIdentity<'_>,
        revision: &str,
        id: &str,
    ) -> Result<InitialStart, StageError> {
        let response = self
            .provisioning_request(Method::GET, identity.id, &format!("/operations/{id}"))
            .send()
            .await
            .map_err(|_| StageError::Retry)?;
        if response.status() != StatusCode::OK {
            return Err(router_failure(response).await);
        }
        let started = read_start(response, identity, revision).await?;
        if started.operation_id != id {
            return Err(StageError::Failed(ErrorCode::ResourceConflict));
        }
        Ok(started)
    }

    fn provisioning_request(&self, method: Method, server_id: &str, path: &str) -> RequestBuilder {
        let actor = Caller {
            id: PROVISIONER_ACTOR.to_owned(),
            can_create: false,
            permissions: Default::default(),
        };
        let scope = Scope {
            origin: self.origin.clone(),
            caller: &actor,
            permission: Permission::Operate,
            server_id,
        };
        internal::request(&self.client, method, &self.origin, &scope, path)
    }
}

fn fresh_observation(started: Option<DateTime<Utc>>, checked: Option<DateTime<Utc>>) -> bool {
    let now = DateTime::<Utc>::from(SystemTime::now());
    matches!((started, checked), (Some(started), Some(checked))
        if started < checked && checked <= now && now - checked <= TimeDelta::seconds(30))
}

async fn read_start(
    response: Response,
    identity: &RegistrationIdentity<'_>,
    revision: &str,
) -> Result<InitialStart, StageError> {
    let start: RouterStart = internal::read_json(response, MAX_RESULT_BYTES)
        .await
        .ok_or(StageError::Retry)?;
    if start.server_id != identity.id || start.registration_uid != identity.uid {
        return Err(StageError::Failed(ErrorCode::ResourceConflict));
    }
    if start.route_revision != revision {
        return Err(StageError::Failed(ErrorCode::RouteRejected));
    }
    if start.action != Action::Start
        || !matches!(
            OperationRef::parse(&start.operation_id),
            Some(OperationRef::Router)
        )
    {
        return Err(StageError::Retry);
    }
    Ok(InitialStart {
        operation_id: start.operation_id,
        state: start.state,
        failure: start.reason.as_deref().and_then(failure_code),
    })
}

fn failure_code(reason: &str) -> Option<ErrorCode> {
    match reason {
        "resource_conflict" => Some(ErrorCode::ResourceConflict),
        "route_rejected" => Some(ErrorCode::RouteRejected),
        "provisioning_timeout" | "startup_timeout" => Some(ErrorCode::ProvisioningTimeout),
        _ => None,
    }
}

async fn router_failure(response: Response) -> StageError {
    if response.status() == StatusCode::CONFLICT
        && let Some(failure) = internal::read_json::<Failure>(response, MAX_RESULT_BYTES).await
        && let Some(code) = failure_code(&failure.reason)
    {
        return StageError::Failed(code);
    }
    StageError::Retry
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    use axum::{
        Json, Router,
        extract::State as SharedState,
        http::HeaderMap,
        routing::{get, post},
    };
    use tokio::net::TcpListener;

    use super::*;

    #[tokio::test]
    async fn requires_fresh_ready_evidence_and_sends_the_bound_start_request() {
        const ROUTER_ID: &str = "router-9187b569-d8a9-443e-b811-cef0a63a40d9";
        const KEY: &str = "provision-start:api-f518c362-86c9-441c-9c7b-46fc681a7fd5";
        let stale = Arc::new(AtomicBool::new(false));
        let app = Router::new()
            .route("/servers/world", get(async |SharedState(stale): SharedState<Arc<AtomicBool>>| {
                let now = DateTime::<Utc>::from(SystemTime::now());
                let checked = if stale.load(Ordering::Relaxed) { now - TimeDelta::minutes(1) } else { now };
                Json(json!({"server_id":"world","registration_uid":"fixture-uid","observed_state":"ready",
                    "pod_uid":"game-pod-uid","pvc_uid":"claim-uid","game_started_at":now - TimeDelta::minutes(5),
                    "checked_at":checked,"route":{"state":"installed","revision":"sha256:fixture"}}))
            }))
            .route("/servers/world/start", post(async |headers: HeaderMap, Json(body): Json<serde_json::Value>| {
                assert_eq!(headers["x-astro-actor"], PROVISIONER_ACTOR);
                assert_eq!(headers["x-astro-permission"], "operate");
                assert_eq!(headers["x-astro-server-id"], "world");
                assert_eq!(headers["idempotency-key"], KEY);
                assert_eq!(body, json!({"route_revision":"sha256:fixture"}));
                (StatusCode::ACCEPTED, Json(json!({"server_id":"world","registration_uid":"fixture-uid",
                    "route_revision":"sha256:fixture","operation_id":ROUTER_ID,"action":"start","state":"queued"})))
            }))
            .with_state(stale.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap())
            .parse()
            .unwrap();
        let router = RouterClient {
            origin,
            client: reqwest::Client::new(),
        };
        let task = tokio::spawn(async move { axum::serve(listener, app).await });
        let identity = RegistrationIdentity {
            id: "world",
            uid: "fixture-uid",
            resource_version: "42",
        };
        assert!(matches!(
            router.route_progress(&identity, "sha256:fixture").await,
            Ok(RouteProgress::Ready)
        ));
        stale.store(true, Ordering::Relaxed);
        assert!(matches!(
            router.route_progress(&identity, "sha256:fixture").await,
            Ok(RouteProgress::Installed)
        ));
        assert!(matches!(
            router.route_progress(&identity, "sha256:other").await,
            Err(StageError::Failed(ErrorCode::RouteRejected))
        ));
        let start = router
            .submit_provisioning_start(&identity, "sha256:fixture", KEY)
            .await
            .ok()
            .unwrap();
        assert_eq!(start.operation_id, ROUTER_ID);
        assert!(matches!(start.state, State::Queued));
        task.abort();
    }
}
