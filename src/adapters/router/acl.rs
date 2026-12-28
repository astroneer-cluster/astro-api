use super::{MAX_RESULT_BYTES, RouterClient, Scope, internal};
use crate::{
    adapters::{
        ApiError,
        acl::{Edit, json_content},
    },
    domain::acl::{Change, Object, Policy},
};
use reqwest::{Method, StatusCode, header};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ErrorBody {
    code: String,
}

impl RouterClient {
    pub(in crate::adapters) async fn acl(
        &self,
        scope: &Scope<'_>,
        edit: Option<&Edit<'_>>,
    ) -> Result<(StatusCode, Policy), ApiError> {
        let (method, suffix, body) = match edit.map(|edit| &edit.mutation.change) {
            None => (Method::GET, String::new(), None),
            Some(Change::Add(add)) => (
                Method::POST,
                "/entries".into(),
                Some(serde_json::to_string(add)),
            ),
            Some(Change::Remove(id)) => (Method::DELETE, format!("/entries/{id}"), None),
            Some(Change::SetMode(mode)) => (
                Method::PUT,
                "/mode".into(),
                Some(serde_json::to_string(mode)),
            ),
        };
        let path = format!("/servers/{}/ip-acl{suffix}", scope.server_id);
        let mut request = internal::request(&self.client, method, &self.origin, scope, &path);
        if let Some(edit) = edit {
            request = request
                .header("idempotency-key", edit.key)
                .header(header::IF_MATCH, edit.tag);
        }
        if let Some(body) = body {
            request = request
                .header(header::CONTENT_TYPE, "application/json")
                .body(body.map_err(|_| ApiError::Upstream)?);
        }
        let response = request.send().await.map_err(|_| ApiError::Upstream)?;
        let status = response.status();
        if !json_content(response.headers()) {
            return Err(ApiError::Upstream);
        }
        if matches!(status, StatusCode::OK | StatusCode::ACCEPTED) {
            let Object(policy): Object<Policy> = internal::read_json(response, MAX_RESULT_BYTES)
                .await
                .ok_or(ApiError::Upstream)?;
            let mutation = edit.map(|edit| &edit.mutation);
            if !policy.matches(scope.server_id, mutation, status == StatusCode::ACCEPTED) {
                return Err(ApiError::Upstream);
            }
            return Ok((status, policy));
        }
        let Object(error): Object<ErrorBody> = internal::read_json(response, MAX_RESULT_BYTES)
            .await
            .ok_or(ApiError::Upstream)?;
        Err(
            match (status.as_u16(), error.code.as_str(), edit.is_some()) {
                (404, "not_found", _) => ApiError::NotFound,
                (400, "invalid_acl_request", true) => ApiError::InvalidAcl,
                (409, "idempotency_conflict", true) => ApiError::Conflict,
                (409, "acl_conflict", true) => ApiError::AclConflict,
                (409, "acl_unsupported", true) => ApiError::AclUnsupported,
                (412, "stale_revision", true) => ApiError::StaleRevision,
                _ => ApiError::Upstream,
            },
        )
    }
}
