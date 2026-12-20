use std::{
    collections::HashSet,
    time::{Duration, Instant, SystemTime},
};

use reqwest::{Method, RequestBuilder, StatusCode, header};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::{MissedTickBehavior, interval};

use crate::{
    application::provisioning::{CreateError, Registry, Unavailable, reconcile, reservation},
    domain::{
        provisioning::{
            ErrorCode, GROUP_VERSION, NAMESPACE, Registration, RegistrationIdentity,
            ReservationWork, Status,
        },
        reservations::{Reservation, ReservationError},
        valid_server_id,
    },
};

mod workloads;
use workloads::{PrepareError, Template};

use super::{
    config::ProvisioningConfig, internal::read_json, kubernetes::KubernetesClient,
    reservations::Reservations, router::RouterClient,
};

const MAX_REGISTRATION_BYTES: usize = 256 * 1024;
const MAX_PAGE_BYTES: usize = 2 * 1024 * 1024;
const PAGE_LIMIT: &str = "32";

fn collection_path() -> String {
    format!("/apis/{GROUP_VERSION}/namespaces/{NAMESPACE}/astroneerservers")
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RegistrationPage {
    api_version: String,
    kind: String,
    metadata: PageMetadata,
    items: Vec<Value>,
}

#[derive(Deserialize)]
struct PageMetadata {
    #[serde(rename = "continue")]
    continuation: Option<String>,
}

pub(super) struct KubernetesRegistry {
    client: KubernetesClient,
    pub template_revision: String,
    allow_new_registrations: bool,
    template: Option<Template>,
}

impl KubernetesRegistry {
    pub(super) fn new(config: ProvisioningConfig) -> Result<Self, &'static str> {
        let template = config
            .template_file
            .as_deref()
            .filter(|_| config.reconcile_servers)
            .map(|path| Template::load(path, &config.template_revision))
            .transpose()?;
        Ok(Self {
            client: KubernetesClient::in_cluster()?,
            template_revision: config.template_revision,
            allow_new_registrations: config.allow_new_registrations,
            template,
        })
    }

    async fn request(
        &self,
        method: Method,
        name: Option<&str>,
    ) -> Result<RequestBuilder, Unavailable> {
        let mut path = collection_path();
        if let Some(name) = name {
            if !valid_server_id(name) {
                return Err(Unavailable);
            }
            path.push('/');
            path.push_str(name);
        }
        self.client
            .request(method, &path)
            .await
            .map_err(|_| Unavailable)
    }

    async fn list_page(&self, continuation: &str) -> Result<RegistrationPage, Unavailable> {
        let first_page = [("limit", PAGE_LIMIT)];
        let next_page = [("limit", PAGE_LIMIT), ("continue", continuation)];
        let query = if continuation.is_empty() {
            &first_page[..]
        } else {
            &next_page
        };
        let response = self
            .client
            .request_with_query(Method::GET, &collection_path(), query)
            .await
            .map_err(|_| Unavailable)?
            .send()
            .await
            .map_err(|_| Unavailable)?;
        if response.status() != StatusCode::OK {
            return Err(Unavailable);
        }
        let page: RegistrationPage = read_json(response, MAX_PAGE_BYTES)
            .await
            .ok_or(Unavailable)?;
        if page.api_version != GROUP_VERSION || page.kind != "AstroneerServerList" {
            return Err(Unavailable);
        }
        Ok(page)
    }

    async fn patch_status(
        &self,
        work: &RegistrationIdentity<'_>,
        status: Status,
    ) -> Result<(), Unavailable> {
        let url_path = format!("{}/{}/status", collection_path(), work.id);
        let response = self
            .client
            .request(Method::PATCH, &url_path)
            .await
            .map_err(|_| Unavailable)?
            .header(header::CONTENT_TYPE, "application/json-patch+json")
            .body(
                serde_json::to_vec(&json!([
                    {"op": "test", "path": "/metadata/uid", "value": work.uid},
                    {"op": "test", "path": "/metadata/resourceVersion", "value": work.resource_version},
                    {"op": "add", "path": "/status", "value": status},
                ]))
                .map_err(|_| Unavailable)?,
            )
            .send()
            .await
            .map_err(|_| Unavailable)?;
        if response.status() != StatusCode::OK {
            return Err(Unavailable);
        }
        Ok(())
    }
}

impl Registry for KubernetesRegistry {
    async fn create(&self, requested: Registration) -> Result<Registration, CreateError> {
        if !self.allow_new_registrations {
            return Err(CreateError::Paused);
        }
        let body = serde_json::to_vec(&requested).map_err(|_| CreateError::Unavailable)?;
        let response = self
            .request(Method::POST, None)
            .await
            .map_err(|_| CreateError::Unavailable)?
            .header(header::CONTENT_TYPE, "application/json")
            .body(body)
            .send()
            .await
            .map_err(|_| CreateError::Unconfirmed)?;
        match response.status() {
            StatusCode::CREATED => read_json(response, MAX_REGISTRATION_BYTES)
                .await
                .ok_or(CreateError::Unconfirmed),
            StatusCode::CONFLICT => Err(CreateError::Conflict),
            code if code.is_server_error() || code == StatusCode::TOO_MANY_REQUESTS => {
                Err(CreateError::Unconfirmed)
            }
            _ => Err(CreateError::Unavailable),
        }
    }

    async fn get(&self, server: &str) -> Result<Option<Registration>, Unavailable> {
        let response = self
            .request(Method::GET, Some(server))
            .await?
            .send()
            .await
            .map_err(|_| Unavailable)?;
        match response.status() {
            StatusCode::OK => read_json(response, MAX_REGISTRATION_BYTES)
                .await
                .map(Some)
                .ok_or(Unavailable),
            StatusCode::NOT_FOUND => Ok(None),
            _ => Err(Unavailable),
        }
    }
}

pub(super) struct ProvisioningWorker<'a> {
    registry: &'a KubernetesRegistry,
    reservations: &'a Reservations,
    router: Option<&'a RouterClient>,
}

impl<'a> ProvisioningWorker<'a> {
    pub(super) fn new(
        registry: &'a KubernetesRegistry,
        reservations: &'a Reservations,
        router: Option<&'a RouterClient>,
    ) -> Self {
        Self {
            registry,
            reservations,
            router,
        }
    }

    fn router(&self) -> Result<&RouterClient, reconcile::StageError> {
        self.router.ok_or(reconcile::StageError::Retry)
    }

    pub(super) async fn run(self) {
        let mut poll = interval(Duration::from_secs(2));
        poll.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            poll.tick().await;
            let _ = self.pass().await;
        }
    }

    async fn pass(&self) -> Result<(), Unavailable> {
        let mut continuation = String::new();
        let mut visited = HashSet::new();
        loop {
            let page = self.registry.list_page(&continuation).await?;
            for item in page.items {
                if let Ok(registration) = serde_json::from_value::<Registration>(item) {
                    let observed_at = SystemTime::now().into();
                    let _ = reservation::reconcile(self, &registration, observed_at).await;
                    if self.registry.template.is_some() {
                        let _ = reconcile::reconcile(self, &registration, observed_at).await;
                    }
                }
            }
            let Some(next) = page.metadata.continuation.filter(|value| !value.is_empty()) else {
                return Ok(());
            };
            if !visited.insert(next.clone()) {
                return Err(Unavailable);
            }
            continuation = next;
        }
    }
}

impl reconcile::Backend for ProvisioningWorker<'_> {
    async fn assigned(
        &self,
        identity: &RegistrationIdentity<'_>,
        deadline: Instant,
    ) -> Result<Option<Reservation>, ReservationError> {
        self.reservations
            .confirm(identity.id, identity.uid, deadline)
            .await
    }

    async fn prepare(
        &self,
        identity: &RegistrationIdentity<'_>,
        revision: &str,
        assignment: &Reservation,
    ) -> Result<(), reconcile::StageError> {
        let template = self
            .registry
            .template
            .as_ref()
            .ok_or(reconcile::StageError::Retry)?;
        template
            .prepare(&self.registry.client, identity, revision, assignment)
            .await
            .map_err(stage_error)
    }

    async fn route(
        &self,
        identity: &RegistrationIdentity<'_>,
        revision: &str,
    ) -> Result<reconcile::RouteProgress, reconcile::StageError> {
        self.router()?.route_progress(identity, revision).await
    }

    async fn start(
        &self,
        identity: &RegistrationIdentity<'_>,
        revision: &str,
        key: &str,
    ) -> Result<reconcile::InitialStart, reconcile::StageError> {
        workloads::verify_ready_credential(&self.registry.client, identity)
            .await
            .map_err(stage_error)?;
        self.router()?
            .submit_provisioning_start(identity, revision, key)
            .await
    }

    async fn operation(
        &self,
        identity: &RegistrationIdentity<'_>,
        revision: &str,
        operation_id: &str,
    ) -> Result<reconcile::InitialStart, reconcile::StageError> {
        self.router()?
            .provisioning_operation(identity, revision, operation_id)
            .await
    }

    async fn persist(
        &self,
        identity: &RegistrationIdentity<'_>,
        status: Status,
    ) -> Result<(), Unavailable> {
        self.registry.patch_status(identity, status).await
    }
}

fn stage_error(error: PrepareError) -> reconcile::StageError {
    match error {
        PrepareError::Unavailable => reconcile::StageError::Retry,
        PrepareError::ResourceConflict => {
            reconcile::StageError::Failed(ErrorCode::ResourceConflict)
        }
        PrepareError::AdmissionDenied => reconcile::StageError::Failed(ErrorCode::AdmissionDenied),
    }
}

impl reservation::Backend for ProvisioningWorker<'_> {
    async fn reserve(
        &self,
        work: &ReservationWork<'_>,
        deadline: Instant,
    ) -> Result<Reservation, ReservationError> {
        self.reservations
            .reserve(work.identity.id, work.identity.uid, deadline)
            .await
    }

    async fn confirm(
        &self,
        work: &ReservationWork<'_>,
        deadline: Instant,
    ) -> Result<Option<Reservation>, ReservationError> {
        self.reservations
            .confirm(work.identity.id, work.identity.uid, deadline)
            .await
    }

    async fn persist(&self, work: &ReservationWork<'_>, status: Status) -> Result<(), Unavailable> {
        self.registry.patch_status(&work.identity, status).await
    }
}

#[cfg(test)]
mod tests;
