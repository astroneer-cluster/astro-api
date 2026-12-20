use std::{net::Ipv4Addr, time::SystemTime};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    management::canonical_uuid,
    reservations::{Reservation, valid_registration_owner},
    valid_caller_id, valid_server_id,
};

pub const GROUP_VERSION: &str = "games.astroneer-cluster.github.io/v1alpha1";
pub const NAMESPACE: &str = "astro-servers";
pub(crate) const PROVISIONER_ACTOR: &str = "astro-provisioner";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateRequest {
    pub server_id: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Registration {
    api_version: String,
    kind: String,
    pub metadata: Metadata,
    pub spec: Specification,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<Status>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Metadata {
    pub name: String,
    namespace: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resource_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    deletion_timestamp: Option<DateTime<Utc>>,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Specification {
    server_id: String,
    pub creator: String,
    pub idempotency_key_digest: String,
    pub template_revision: String,
    pub operation_id: String,
    accepted_at: DateTime<Utc>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Status {
    state: State,
    stage: Stage,
    pub(crate) deadline: DateTime<Utc>,
    endpoint: Option<Endpoint>,
    route_revision: Option<String>,
    #[serde(default)]
    resources_prepared: bool,
    error_code: Option<ErrorCode>,
    #[serde(default)]
    external_join: ExternalJoin,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) startup_operation_id: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Pending,
    Running,
    Succeeded,
    Failed,
}

impl State {
    pub fn active(self) -> bool {
        matches!(self, Self::Pending | Self::Running)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    ReserveEndpoint,
    PrepareResources,
    InstallRoute,
    StartServer,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
struct Endpoint {
    ipv4: Ipv4Addr,
    port: u16,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum ExternalJoin {
    #[default]
    Unverified,
    Verified,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ErrorCode {
    NoIngressSlot,
    ResourceConflict,
    AdmissionDenied,
    RouteRejected,
    ProvisioningTimeout,
}

#[derive(Serialize)]
pub struct Operation {
    server_id: String,
    pub operation_id: String,
    pub state: State,
    pub stage: Stage,
    #[serde(skip_serializing_if = "Option::is_none")]
    endpoint: Option<Endpoint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<OperationError>,
    external_join: ExternalJoin,
}

#[derive(Serialize)]
struct OperationError {
    code: ErrorCode,
}

impl Registration {
    pub fn requested(server_id: &str, creator: &str, digest: String, revision: &str) -> Self {
        Self {
            api_version: GROUP_VERSION.to_owned(),
            kind: "AstroneerServer".to_owned(),
            metadata: Metadata {
                name: server_id.to_owned(),
                namespace: NAMESPACE.to_owned(),
                uid: None,
                resource_version: None,
                deletion_timestamp: None,
            },
            spec: Specification {
                server_id: server_id.to_owned(),
                creator: creator.to_owned(),
                idempotency_key_digest: digest,
                template_revision: revision.to_owned(),
                operation_id: format!("api-{}", Uuid::new_v4()),
                accepted_at: SystemTime::now().into(),
            },
            status: None,
        }
    }

    pub fn valid_for(&self, server_id: &str) -> bool {
        let spec = &self.spec;
        self.api_version == GROUP_VERSION
            && self.kind == "AstroneerServer"
            && self.metadata.namespace == NAMESPACE
            && self.metadata.name == server_id
            && self
                .metadata
                .uid
                .as_deref()
                .is_some_and(|id| !id.trim().is_empty())
            && spec.server_id == server_id
            && valid_server_id(server_id)
            && valid_caller_id(&spec.creator)
            && valid_caller_id(&spec.template_revision)
            && spec
                .operation_id
                .strip_prefix("api-")
                .is_some_and(canonical_uuid)
            && spec.idempotency_key_digest.len() == 64
            && spec
                .idempotency_key_digest
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            && self.status.as_ref().is_none_or(Status::valid)
    }

    pub(crate) fn reservation_work(&self) -> Option<ReservationWork<'_>> {
        let identity = self.worker_identity()?;
        let phase = match &self.status {
            None => ReservationPhase::Initialize,
            Some(status)
                if status.stage == Stage::ReserveEndpoint
                    && status.endpoint.is_none()
                    && status.route_revision.is_none()
                    && !status.resources_prepared
                    && matches!(status.external_join, ExternalJoin::Unverified) =>
            {
                match (status.state, status.error_code) {
                    (State::Pending | State::Running, None) => {
                        ReservationPhase::ReserveUntil(status.deadline)
                    }
                    (State::Failed, Some(ErrorCode::ProvisioningTimeout)) => {
                        ReservationPhase::ConfirmLateAssignment(status.deadline)
                    }
                    _ => return None,
                }
            }
            Some(_) => return None,
        };
        Some(ReservationWork { identity, phase })
    }

    pub(crate) fn worker_identity(&self) -> Option<RegistrationIdentity<'_>> {
        let id = &self.metadata.name;
        let uid = self.metadata.uid.as_deref()?;
        let resource_version = self.metadata.resource_version.as_deref()?;
        if resource_version.trim().is_empty()
            || self.metadata.deletion_timestamp.is_some()
            || !self.valid_for(id)
            || !valid_registration_owner(id, uid)
        {
            return None;
        }

        Some(RegistrationIdentity {
            id,
            uid,
            resource_version,
        })
    }

    pub(crate) fn active_reconciliation(&self) -> Option<(Stage, &Status)> {
        self.status
            .as_ref()
            .filter(|status| {
                status.state == State::Running && status.stage != Stage::ReserveEndpoint
            })
            .map(|status| (status.stage, status))
    }

    pub fn succeeded(&self) -> bool {
        self.status
            .as_ref()
            .is_some_and(|status| status.state == State::Succeeded)
    }

    pub fn deleting(&self) -> bool {
        self.metadata.deletion_timestamp.is_some()
    }

    pub fn resources_prepared(&self) -> bool {
        self.status
            .as_ref()
            .is_some_and(|status| status.resources_prepared)
    }

    pub fn operation(self) -> Operation {
        let status = self.status;
        Operation {
            server_id: self.spec.server_id,
            operation_id: self.spec.operation_id,
            state: status.as_ref().map_or(State::Pending, |s| s.state),
            stage: status.as_ref().map_or(Stage::ReserveEndpoint, |s| s.stage),
            endpoint: status.as_ref().and_then(|s| s.endpoint),
            error: status
                .as_ref()
                .and_then(|s| s.error_code)
                .map(|code| OperationError { code }),
            external_join: status
                .as_ref()
                .map_or(ExternalJoin::Unverified, |s| s.external_join),
        }
    }
}

pub(crate) struct RegistrationIdentity<'a> {
    pub id: &'a str,
    pub uid: &'a str,
    pub resource_version: &'a str,
}

pub(crate) struct ReservationWork<'a> {
    pub identity: RegistrationIdentity<'a>,
    pub phase: ReservationPhase,
}

#[derive(Clone, Copy)]
pub(crate) enum ReservationPhase {
    Initialize,
    ReserveUntil(DateTime<Utc>),
    ConfirmLateAssignment(DateTime<Utc>),
}

impl Status {
    pub(crate) fn matches_assignment(&self, assignment: &Reservation) -> bool {
        self.endpoint.is_some_and(|endpoint| {
            endpoint.ipv4 == assignment.ipv4 && endpoint.port == assignment.port
        }) && self.route_revision.as_deref() == Some(assignment.route_revision.as_str())
    }

    pub(crate) fn prepared(&self) -> Self {
        Self {
            stage: Stage::InstallRoute,
            resources_prepared: true,
            ..self.clone()
        }
    }

    pub(crate) fn installed(&self) -> Self {
        Self {
            stage: Stage::StartServer,
            ..self.clone()
        }
    }

    pub(crate) fn starting(&self, operation_id: String) -> Self {
        Self {
            startup_operation_id: Some(operation_id),
            ..self.clone()
        }
    }

    pub(crate) fn succeeded(&self) -> Self {
        Self {
            state: State::Succeeded,
            ..self.clone()
        }
    }

    pub(crate) fn failed(&self, code: ErrorCode) -> Self {
        Self {
            state: State::Failed,
            error_code: Some(code),
            ..self.clone()
        }
    }

    pub(crate) fn reserving(deadline: DateTime<Utc>) -> Self {
        Self {
            state: State::Running,
            stage: Stage::ReserveEndpoint,
            deadline,
            endpoint: None,
            route_revision: None,
            resources_prepared: false,
            error_code: None,
            external_join: ExternalJoin::Unverified,
            startup_operation_id: None,
        }
    }

    pub(crate) fn reserved(deadline: DateTime<Utc>, assignment: Reservation) -> Self {
        Self {
            stage: Stage::PrepareResources,
            endpoint: Some(Endpoint {
                ipv4: assignment.ipv4,
                port: assignment.port,
            }),
            route_revision: Some(assignment.route_revision),
            ..Self::reserving(deadline)
        }
    }

    pub(crate) fn reservation_failed(
        deadline: DateTime<Utc>,
        error: ErrorCode,
        assignment: Option<Reservation>,
    ) -> Self {
        let previous = match assignment {
            Some(assignment) => Self::reserved(deadline, assignment),
            None => Self::reserving(deadline),
        };
        Self {
            state: State::Failed,
            stage: Stage::ReserveEndpoint,
            error_code: Some(error),
            ..previous
        }
    }

    fn valid(&self) -> bool {
        self.endpoint.is_none_or(|endpoint| endpoint.port != 0)
            && self
                .route_revision
                .as_deref()
                .is_none_or(|revision| !revision.is_empty())
            && (!self.resources_prepared
                || (self.endpoint.is_some() && self.route_revision.is_some()))
            && (!matches!(self.stage, Stage::InstallRoute | Stage::StartServer)
                || self.resources_prepared)
            && (self.state != State::Succeeded || self.stage == Stage::StartServer)
            && (self.state == State::Failed) == self.error_code.is_some()
            && self.startup_operation_id.as_deref().is_none_or(|id| {
                self.stage == Stage::StartServer
                    && id.strip_prefix("router-").is_some_and(canonical_uuid)
            })
    }
}
