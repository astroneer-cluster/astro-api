mod acl;
mod auth;
mod checker;
mod config;
mod internal;
mod kubernetes;
mod provisioning;
pub(crate) mod reservations;
mod router;

use std::{collections::BTreeMap, future::Future, path::Path, sync::Arc};

use axum::{
    Json, Router,
    body::to_bytes,
    extract::{
        DefaultBodyLimit, FromRequest, Path as AxumPath, Request, State, rejection::PathRejection,
    },
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use reqwest::Url;
use serde_json::json;
use tokio::{net::TcpListener, signal};

use crate::{
    application::{AccessDenied, provisioning as intake, registered_target},
    domain::{
        Caller, Permission,
        lifecycle::Action as LifecycleAction,
        management::{Action, OperationRef, public_reason},
        provisioning::CreateRequest,
        valid_server_id,
    },
};

use self::{
    auth::Credentials,
    checker::{CheckerClient, CheckerError, MAX_ACTION_BYTES},
    config::Settings,
    internal::Scope,
    provisioning::{KubernetesRegistry, ProvisioningWorker},
    reservations::Reservations,
    router::{RouterClient, RouterError},
};

struct App {
    registry: BTreeMap<String, Url>,
    credentials: Credentials,
    checker: CheckerClient,
    router: Option<RouterClient>,
    provisioning: Option<KubernetesRegistry>,
}

impl App {
    fn identify(&self, headers: &HeaderMap) -> Result<&Caller, ApiError> {
        self.credentials
            .authenticate(headers)
            .ok_or(ApiError::Unauthenticated)
    }

    fn scope<'a>(&'a self, caller: &'a Caller, id: &'a str) -> Result<Scope<'a>, ApiError> {
        let (origin, permission) =
            registered_target(&self.registry, caller, id).map_err(|error| match error {
                AccessDenied::UnknownServer => ApiError::NotFound,
                AccessDenied::Forbidden => ApiError::Forbidden,
            })?;
        Ok(Scope {
            origin: origin.clone(),
            caller,
            permission,
            server_id: id,
        })
    }

    fn router(&self) -> Result<&RouterClient, ApiError> {
        self.router.as_ref().ok_or(ApiError::Upstream)
    }

    async fn checker_scope<'a>(
        &'a self,
        caller: &'a Caller,
        id: &'a str,
        required: Permission,
    ) -> Result<Scope<'a>, ApiError> {
        if self.registry.contains_key(id) {
            let scope = self.scope(caller, id)?;
            return scope
                .permission
                .allows(required)
                .then_some(scope)
                .ok_or(ApiError::Forbidden);
        }
        let registry = self
            .provisioning
            .as_ref()
            .filter(|_| valid_server_id(id))
            .ok_or(ApiError::NotFound)?;
        let registration = intake::read(registry, id)
            .await?
            .filter(|registration| !registration.deleting())
            .ok_or(ApiError::NotFound)?;
        let permission = *caller
            .permissions
            .get(id)
            .filter(|grant| grant.allows(required))
            .ok_or(ApiError::Forbidden)?;
        if matches!(required, Permission::Operate) && !registration.succeeded() {
            return Err(ApiError::ProvisioningIncomplete);
        }
        if !registration.resources_prepared() {
            return Err(ApiError::Upstream);
        }
        dynamic_scope(caller, permission, id)
    }

    async fn lifecycle_scope<'a>(
        &'a self,
        caller: &'a Caller,
        id: &'a str,
        required: Permission,
    ) -> Result<Scope<'a>, ApiError> {
        if self.registry.contains_key(id) {
            return self.scope(caller, id);
        }
        let Some(registry) = self.provisioning.as_ref().filter(|_| valid_server_id(id)) else {
            return Err(ApiError::NotFound);
        };
        let permission = *caller.permissions.get(id).ok_or(ApiError::NotFound)?;
        let registered = intake::read(registry, id)
            .await?
            .ok_or(ApiError::NotFound)?;
        intake::lifecycle_access(permission, required, &registered).map_err(
            |error| match error {
                intake::LifecycleError::Forbidden => ApiError::Forbidden,
                intake::LifecycleError::Pending => ApiError::ProvisioningIncomplete,
            },
        )?;
        dynamic_scope(caller, permission, id)
    }
}

fn dynamic_scope<'a>(
    caller: &'a Caller,
    permission: Permission,
    id: &'a str,
) -> Result<Scope<'a>, ApiError> {
    let origin = Url::parse(&format!("https://{id}-checker.astro-servers.svc:8444"))
        .map_err(|_| ApiError::Upstream)?;
    Ok(Scope {
        origin,
        caller,
        permission,
        server_id: id,
    })
}

pub async fn serve(config: &Path) -> Result<(), &'static str> {
    let settings = Settings::load(config)?;
    let reservations = settings
        .provisioning
        .as_ref()
        .filter(|config| config.reserve_endpoints)
        .map(|config| Reservations::in_cluster().map(|client| client.with_pool(config.slot_pool())))
        .transpose()?;
    let app = Arc::new(App {
        registry: settings.registry,
        credentials: settings.credentials,
        checker: CheckerClient::new(settings.checker_tls)?,
        router: settings.router_control.map(RouterClient::new).transpose()?,
        provisioning: settings
            .provisioning
            .map(KubernetesRegistry::new)
            .transpose()?,
    });
    let routes = Router::new()
        .merge(acl::routes())
        .route("/api/me", get(me).head(unsupported_method))
        .route(
            "/api/servers",
            post(create_server).fallback(action_method_not_allowed),
        )
        .route("/api/{server}/status", get(status).head(unsupported_method))
        .route(
            "/api/{server}/players",
            get(players).head(unsupported_method),
        )
        .route("/api/{server}/saves", get(saves).head(unsupported_method))
        .route(
            "/api/{server}/actions",
            post(action).fallback(action_method_not_allowed),
        )
        .route(
            "/api/{server}/start",
            post(start).fallback(action_method_not_allowed),
        )
        .route(
            "/api/{server}/stop",
            post(stop).fallback(action_method_not_allowed),
        )
        .route(
            "/api/{server}/operations/{id}",
            get(operation).head(unsupported_method),
        )
        .fallback(not_found)
        .method_not_allowed_fallback(unsupported_method)
        .layer(DefaultBodyLimit::max(MAX_ACTION_BYTES))
        .with_state(app.clone());
    let listener = TcpListener::bind(settings.listen)
        .await
        .map_err(|_| "cannot bind API listener")?;
    let shutdown = shutdown_signal()?;
    let worker = reservations.map(|reservations| {
        tokio::spawn(async move {
            if let Some(registry) = &app.provisioning {
                ProvisioningWorker::new(registry, &reservations, app.router.as_ref())
                    .run()
                    .await;
            }
        })
    });
    let stop_worker = worker.as_ref().map(tokio::task::JoinHandle::abort_handle);
    let result = axum::serve(listener, routes)
        .with_graceful_shutdown(async move {
            shutdown.await;
            if let Some(worker) = stop_worker {
                worker.abort();
            }
        })
        .await
        .map_err(|_| "API listener stopped with an error");
    if let Some(worker) = worker {
        worker.abort();
        let _ = worker.await;
    }
    result
}

fn shutdown_signal() -> Result<impl Future<Output = ()>, &'static str> {
    #[cfg(unix)]
    let mut terminate = signal::unix::signal(signal::unix::SignalKind::terminate())
        .map_err(|_| "cannot listen for shutdown signal")?;
    Ok(async move {
        #[cfg(unix)]
        {
            tokio::select! {
                _ = signal::ctrl_c() => {},
                _ = terminate.recv() => {},
            }
        }
        #[cfg(not(unix))]
        let _ = signal::ctrl_c().await;
    })
}

async fn me(State(app): State<Arc<App>>, headers: HeaderMap) -> Result<Response, ApiError> {
    let caller = app.identify(&headers)?;
    let servers: BTreeMap<_, _> = caller
        .permissions
        .iter()
        .map(|(server, permission)| (server, permission.as_str()))
        .collect();
    let cluster_permissions: &[&str] = if caller.can_create {
        &["servers:create"]
    } else {
        &[]
    };
    Ok(no_store(json!({
        "actor": caller.id,
        "cluster_permissions": cluster_permissions,
        "servers": servers,
    })))
}

async fn status(
    State(app): State<Arc<App>>,
    id: Result<AxumPath<String>, PathRejection>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let caller = app.identify(&headers)?;
    let AxumPath(id) = id.map_err(|_| ApiError::NotFound)?;
    Ok(no_store(
        app.checker
            .status(&app.checker_scope(caller, &id, Permission::View).await?)
            .await?,
    ))
}

async fn players(
    State(app): State<Arc<App>>,
    id: Result<AxumPath<String>, PathRejection>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let caller = app.identify(&headers)?;
    let AxumPath(id) = id.map_err(|_| ApiError::NotFound)?;
    Ok(no_store(
        app.checker
            .players(&app.checker_scope(caller, &id, Permission::View).await?)
            .await?,
    ))
}

async fn saves(
    State(app): State<Arc<App>>,
    id: Result<AxumPath<String>, PathRejection>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let caller = app.identify(&headers)?;
    let AxumPath(id) = id.map_err(|_| ApiError::NotFound)?;
    Ok(no_store(
        app.checker
            .saves(&app.checker_scope(caller, &id, Permission::View).await?)
            .await?,
    ))
}

async fn action(
    State(app): State<Arc<App>>,
    id: Result<AxumPath<String>, PathRejection>,
    request: Request,
) -> Result<Response, ApiError> {
    let caller = app.identify(request.headers())?;
    let AxumPath(id) = id.map_err(|_| ApiError::NotFound)?;
    let scope = app.checker_scope(caller, &id, Permission::Operate).await?;
    let key = idempotency_key(request.headers())?.to_owned();
    let Json(action) = Json::<Action>::from_request(request, &())
        .await
        .map_err(|error| {
            if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
                ApiError::PayloadTooLarge
            } else {
                ApiError::InvalidAction
            }
        })?;
    let (status, submission) = app.checker.action(&scope, &key, action).await?;
    let operation_id = format!("checker-{}", submission.operation_id);
    let location = format!("/api/{id}/operations/{operation_id}");
    Ok((
        status,
        [
            (header::LOCATION, location.as_str()),
            (header::CACHE_CONTROL, "no-store"),
        ],
        Json(json!({
            "server_id": id, "operation_id": operation_id, "state": submission.state,
        })),
    )
        .into_response())
}

async fn operation(
    State(app): State<Arc<App>>,
    path: Result<AxumPath<(String, String)>, PathRejection>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let caller = app.identify(&headers)?;
    let AxumPath((server_id, operation_id)) = path.map_err(|_| ApiError::NotFound)?;
    match OperationRef::parse(&operation_id) {
        Some(OperationRef::Checker(checker_id)) => {
            let scope = app
                .checker_scope(caller, &server_id, Permission::View)
                .await
                .map_err(|error| match error {
                    ApiError::Forbidden => ApiError::NotFound,
                    error => error,
                })?;
            let result = app.checker.operation(&scope, checker_id).await?;
            Ok(no_store(json!({
                "server_id": server_id, "operation_id": operation_id, "state": result.state,
                "action": result.action, "updated_at": result.updated_at,
                "reason": result.reason.as_deref().filter(|reason| public_reason(reason)),
            })))
        }
        Some(OperationRef::Router) => {
            let scope = app
                .lifecycle_scope(caller, &server_id, Permission::View)
                .await
                .map_err(|error| match error {
                    ApiError::Upstream => ApiError::Upstream,
                    _ => ApiError::NotFound,
                })?;
            Ok(no_store(
                app.router()?.operation(&scope, &operation_id).await?,
            ))
        }
        Some(OperationRef::Api) if valid_server_id(&server_id) => {
            let registry = app.provisioning.as_ref().ok_or(ApiError::NotFound)?;
            Ok(no_store(
                intake::lookup(registry, caller, &server_id, &operation_id).await?,
            ))
        }
        _ => Err(ApiError::NotFound),
    }
}

async fn create_server(
    State(app): State<Arc<App>>,
    request: Request,
) -> Result<Response, ApiError> {
    let caller = app.identify(request.headers())?;
    let registry = app.provisioning.as_ref().ok_or(ApiError::NotFound)?;
    if !caller.can_create {
        return Err(ApiError::Forbidden);
    }
    let key = idempotency_key(request.headers())?.to_owned();
    let Json(request) = Json::<CreateRequest>::from_request(request, &())
        .await
        .map_err(|_| ApiError::InvalidCreateRequest)?;
    if !valid_server_id(&request.server_id) {
        return Err(ApiError::InvalidCreateRequest);
    }
    if app.registry.contains_key(&request.server_id) {
        return Err(ApiError::ServerAlreadyRegistered);
    }
    let operation = intake::submit(
        registry,
        caller,
        &request.server_id,
        &key,
        &registry.template_revision,
    )
    .await?;
    let location = format!(
        "/api/{}/operations/{}",
        request.server_id, operation.operation_id
    );
    let status = if operation.state.active() {
        StatusCode::ACCEPTED
    } else {
        StatusCode::OK
    };
    Ok((
        status,
        [
            (header::LOCATION, location.as_str()),
            (header::CACHE_CONTROL, "no-store"),
        ],
        Json(operation),
    )
        .into_response())
}

async fn start(
    State(app): State<Arc<App>>,
    id: Result<AxumPath<String>, PathRejection>,
    request: Request,
) -> Result<Response, ApiError> {
    transition(&app, id, request, LifecycleAction::Start).await
}

async fn stop(
    State(app): State<Arc<App>>,
    id: Result<AxumPath<String>, PathRejection>,
    request: Request,
) -> Result<Response, ApiError> {
    transition(&app, id, request, LifecycleAction::Stop).await
}

async fn transition(
    app: &App,
    id: Result<AxumPath<String>, PathRejection>,
    request: Request,
    action: LifecycleAction,
) -> Result<Response, ApiError> {
    let caller = app.identify(request.headers())?;
    let AxumPath(id) = id.map_err(|_| ApiError::NotFound)?;
    let scope = app
        .lifecycle_scope(caller, &id, Permission::Operate)
        .await?;
    if !matches!(scope.permission, Permission::Operate) {
        return Err(ApiError::Forbidden);
    }
    let key = idempotency_key(request.headers())?.to_owned();
    // The initial lifecycle API accepts only an empty body. Limit allocation to zero bytes.
    to_bytes(request.into_body(), 0)
        .await
        .map_err(|_| ApiError::InvalidLifecycle)?;
    let (status, operation) = app.router()?.submit(&scope, &key, action).await?;
    let location = format!("/api/{id}/operations/{}", operation.operation_id);
    Ok((
        status,
        [
            (header::LOCATION, location.as_str()),
            (header::CACHE_CONTROL, "no-store"),
        ],
        Json(operation),
    )
        .into_response())
}

fn idempotency_key(headers: &HeaderMap) -> Result<&str, ApiError> {
    let mut values = headers.get_all("idempotency-key").iter();
    let key = values
        .next()
        .and_then(|value| value.to_str().ok())
        .ok_or(ApiError::InvalidKey)?;
    if values.next().is_some()
        || !(1..=128).contains(&key.len())
        || !key.bytes().all(|byte| byte.is_ascii_graphic())
    {
        return Err(ApiError::InvalidKey);
    }
    Ok(key)
}

fn no_store<T: serde::Serialize>(body: T) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

async fn not_found() -> ApiError {
    ApiError::NotFound
}

async fn unsupported_method() -> ApiError {
    ApiError::MethodNotAllowed("GET")
}

async fn action_method_not_allowed() -> ApiError {
    ApiError::MethodNotAllowed("POST")
}

enum ApiError {
    InvalidAcl,
    AclConflict,
    AclUnsupported,
    StaleRevision,
    PreconditionRequired,
    AclPayloadTooLarge,
    Unauthenticated,
    Forbidden,
    NotFound,
    MethodNotAllowed(&'static str),
    Upstream,
    InvalidKey,
    InvalidAction,
    PayloadTooLarge,
    Conflict,
    InvalidLifecycle,
    LifecycleConflict,
    InvalidCreateRequest,
    ServerAlreadyRegistered,
    ProvisioningIncomplete,
}

impl From<intake::IntakeError> for ApiError {
    fn from(value: intake::IntakeError) -> Self {
        match value {
            intake::IntakeError::Conflict => Self::ServerAlreadyRegistered,
            intake::IntakeError::NotFound => Self::NotFound,
            intake::IntakeError::Unavailable => Self::Upstream,
        }
    }
}

impl From<RouterError> for ApiError {
    fn from(error: RouterError) -> Self {
        match error {
            RouterError::InvalidInput => Self::InvalidLifecycle,
            RouterError::Conflict => Self::LifecycleConflict,
            RouterError::NotFound => Self::NotFound,
            RouterError::Unavailable => Self::Upstream,
        }
    }
}

impl From<CheckerError> for ApiError {
    fn from(error: CheckerError) -> Self {
        match error {
            CheckerError::InvalidAction => Self::InvalidAction,
            CheckerError::PayloadTooLarge => Self::PayloadTooLarge,
            CheckerError::Conflict => Self::Conflict,
            CheckerError::NotFound => Self::NotFound,
            CheckerError::Unavailable => Self::Upstream,
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code) = match self {
            Self::InvalidAcl => (StatusCode::BAD_REQUEST, "invalid_acl_request"),
            Self::AclConflict => (StatusCode::CONFLICT, "acl_conflict"),
            Self::AclUnsupported => (StatusCode::CONFLICT, "acl_unsupported"),
            Self::StaleRevision => (StatusCode::PRECONDITION_FAILED, "stale_revision"),
            Self::PreconditionRequired => {
                (StatusCode::PRECONDITION_REQUIRED, "precondition_required")
            }
            Self::AclPayloadTooLarge => (StatusCode::PAYLOAD_TOO_LARGE, "payload_too_large"),
            Self::Unauthenticated => (StatusCode::UNAUTHORIZED, "unauthenticated"),
            Self::Forbidden => (StatusCode::FORBIDDEN, "forbidden"),
            Self::NotFound => (StatusCode::NOT_FOUND, "not_found"),
            Self::MethodNotAllowed(_) => (StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed"),
            Self::Upstream => (StatusCode::SERVICE_UNAVAILABLE, "upstream_unavailable"),
            Self::InvalidKey => (StatusCode::BAD_REQUEST, "invalid_idempotency_key"),
            Self::InvalidAction => (StatusCode::BAD_REQUEST, "invalid_action"),
            Self::PayloadTooLarge => (StatusCode::PAYLOAD_TOO_LARGE, "action_too_large"),
            Self::Conflict => (StatusCode::CONFLICT, "idempotency_conflict"),
            Self::InvalidLifecycle => (StatusCode::BAD_REQUEST, "invalid_lifecycle_request"),
            Self::LifecycleConflict => (StatusCode::CONFLICT, "lifecycle_conflict"),
            Self::InvalidCreateRequest => (StatusCode::BAD_REQUEST, "invalid_create_request"),
            Self::ServerAlreadyRegistered => (StatusCode::CONFLICT, "server_already_registered"),
            Self::ProvisioningIncomplete => (StatusCode::CONFLICT, "provisioning_incomplete"),
        };
        let mut response = (
            status,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({"code": code})),
        )
            .into_response();
        if status == StatusCode::UNAUTHORIZED {
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        if let Self::MethodNotAllowed(allowed) = self {
            response
                .headers_mut()
                .insert(header::ALLOW, HeaderValue::from_static(allowed));
        }
        response
    }
}
