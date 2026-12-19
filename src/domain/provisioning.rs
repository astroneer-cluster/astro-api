use std::{net::Ipv4Addr, time::SystemTime};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{management::canonical_uuid, valid_caller_id, valid_server_id};

pub const GROUP_VERSION: &str = "games.astroneer-cluster.github.io/v1alpha1";
pub const NAMESPACE: &str = "astro-servers";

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
pub struct Metadata {
    pub name: String,
    namespace: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uid: Option<String>,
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
struct Status {
    state: State,
    stage: Stage,
    #[serde(rename = "deadline")]
    _deadline: DateTime<Utc>,
    endpoint: Option<Endpoint>,
    route_revision: Option<String>,
    #[serde(default)]
    resources_prepared: bool,
    error_code: Option<ErrorCode>,
    #[serde(default)]
    external_join: ExternalJoin,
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
enum ErrorCode {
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

    pub fn succeeded(&self) -> bool {
        self.status
            .as_ref()
            .is_some_and(|status| status.state == State::Succeeded)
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

impl Status {
    fn valid(&self) -> bool {
        self.endpoint.is_none_or(|endpoint| endpoint.port == 8777)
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
    }
}
