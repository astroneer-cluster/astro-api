use super::{ApiError, App, idempotency_key, unsupported_method};
use crate::domain::{
    Permission,
    acl::{Change, Mutation, Object},
};
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Path, Request, State, rejection::PathRejection},
    http::{HeaderMap, Method, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use serde::Deserialize;
use std::sync::Arc;

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/{server}/ip-acl", get(handle).head(unsupported_method))
        .route(
            "/api/{server}/ip-acl/entries",
            post(handle).fallback(|| async { ApiError::MethodNotAllowed("POST") }),
        )
        .route(
            "/api/{server}/ip-acl/entries/{entry_id}",
            delete(handle).fallback(|| async { ApiError::MethodNotAllowed("DELETE") }),
        )
        .route(
            "/api/{server}/ip-acl/mode",
            put(handle).fallback(|| async { ApiError::MethodNotAllowed("PUT") }),
        )
}

#[derive(Deserialize)]
struct Target {
    server: String,
    entry_id: Option<String>,
}

pub(super) struct Edit<'a> {
    pub(super) key: &'a str,
    pub(super) tag: &'a str,
    pub(super) mutation: Mutation,
}

fn single<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

pub(super) fn json_content(headers: &HeaderMap) -> bool {
    single(headers, "content-type").is_some_and(|value| {
        let mut parts = value.split(';').map(str::trim);
        parts
            .next()
            .is_some_and(|mime| mime.eq_ignore_ascii_case("application/json"))
            && parts
                .next()
                .is_none_or(|param| param.eq_ignore_ascii_case("charset=utf-8"))
            && parts.next().is_none()
    })
}

async fn handle(
    State(app): State<Arc<App>>,
    path: Result<Path<Target>, PathRejection>,
    request: Request,
) -> Result<Response, ApiError> {
    let caller = app.identify(request.headers())?;
    let Path(target) = path.map_err(|_| ApiError::NotFound)?;
    let scope = app.scope(caller, &target.server)?;
    if !scope.permission.allows(Permission::Operate) {
        return Err(ApiError::Forbidden);
    }
    let (parts, body) = request.into_parts();
    let headers = &parts.headers;
    if parts.uri.query().is_some()
        || ["x-astro-actor", "x-astro-permission", "x-astro-server-id"]
            .iter()
            .any(|name| headers.contains_key(*name))
    {
        return Err(ApiError::InvalidAcl);
    }
    let bytes = to_bytes(body, 4096)
        .await
        .map_err(|_| ApiError::AclPayloadTooLarge)?;
    let change = match parts.method {
        Method::GET if bytes.is_empty() => None,
        Method::POST if json_content(headers) => {
            let Object(add) = serde_json::from_slice(&bytes).map_err(|_| ApiError::InvalidAcl)?;
            Some(Change::Add(add))
        }
        Method::PUT if json_content(headers) => {
            let Object(mode) = serde_json::from_slice(&bytes).map_err(|_| ApiError::InvalidAcl)?;
            Some(Change::SetMode(mode))
        }
        Method::DELETE if bytes.is_empty() => {
            Some(Change::Remove(target.entry_id.ok_or(ApiError::InvalidAcl)?))
        }
        _ => return Err(ApiError::InvalidAcl),
    };
    let edit = if let Some(change) = change {
        let key = idempotency_key(headers)?;
        if !headers.contains_key(header::IF_MATCH) {
            return Err(ApiError::PreconditionRequired);
        }
        let tag = single(headers, "if-match").ok_or(ApiError::InvalidAcl)?;
        let mutation = Mutation::new(tag, change).ok_or(ApiError::InvalidAcl)?;
        Some(Edit { key, tag, mutation })
    } else {
        None
    };
    let (status, policy) = app.router()?.acl(&scope, edit.as_ref()).await?;
    Ok((status, [(header::CACHE_CONTROL, "no-store")], Json(policy)).into_response())
}
