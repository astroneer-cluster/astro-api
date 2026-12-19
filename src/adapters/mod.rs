mod auth;
mod checker;
mod config;

use std::{collections::BTreeMap, future::Future, path::Path, sync::Arc};

use axum::{
    Json, Router,
    extract::{Path as AxumPath, State, rejection::PathRejection},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use reqwest::Url;
use serde_json::json;
use tokio::{net::TcpListener, signal};

use crate::application::{AccessDenied, status_target};

use self::{auth::Credentials, checker::CheckerClient, config::Settings};

struct App {
    registry: BTreeMap<String, Url>,
    credentials: Credentials,
    checker: CheckerClient,
}

pub async fn serve(config: &Path) -> Result<(), &'static str> {
    let settings = Settings::load(config)?;
    let app = Arc::new(App {
        registry: settings.registry,
        credentials: settings.credentials,
        checker: CheckerClient::new(settings.checker_tls)?,
    });
    let routes = Router::new()
        .route("/api/{server}/status", get(status).head(unsupported_method))
        .fallback(not_found)
        .method_not_allowed_fallback(unsupported_method)
        .with_state(app);
    let listener = TcpListener::bind(settings.listen)
        .await
        .map_err(|_| "cannot bind API listener")?;
    axum::serve(listener, routes)
        .with_graceful_shutdown(shutdown_signal()?)
        .await
        .map_err(|_| "API listener stopped with an error")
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

async fn status(
    State(app): State<Arc<App>>,
    id: Result<AxumPath<String>, PathRejection>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let caller = app
        .credentials
        .authenticate(&headers)
        .ok_or(ApiError::Unauthenticated)?;
    let AxumPath(id) = id.map_err(|_| ApiError::NotFound)?;
    let (url, permission) =
        status_target(&app.registry, caller, &id).map_err(|error| match error {
            AccessDenied::UnknownServer => ApiError::NotFound,
            AccessDenied::Forbidden => ApiError::Forbidden,
        })?;
    let status = app
        .checker
        .status(url, caller, permission, &id)
        .await
        .ok_or(ApiError::Upstream)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(status)).into_response())
}

async fn not_found() -> ApiError {
    ApiError::NotFound
}

async fn unsupported_method() -> ApiError {
    ApiError::MethodNotAllowed
}

enum ApiError {
    Unauthenticated,
    Forbidden,
    NotFound,
    MethodNotAllowed,
    Upstream,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code) = match self {
            Self::Unauthenticated => (StatusCode::UNAUTHORIZED, "unauthenticated"),
            Self::Forbidden => (StatusCode::FORBIDDEN, "forbidden"),
            Self::NotFound => (StatusCode::NOT_FOUND, "not_found"),
            Self::MethodNotAllowed => (StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed"),
            Self::Upstream => (StatusCode::SERVICE_UNAVAILABLE, "upstream_unavailable"),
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
        if status == StatusCode::METHOD_NOT_ALLOWED {
            response
                .headers_mut()
                .insert(header::ALLOW, HeaderValue::from_static("GET"));
        }
        response
    }
}
