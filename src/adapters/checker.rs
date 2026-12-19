use std::{fs, time::Duration};

use reqwest::{
    Certificate, Client, Identity, Method, RequestBuilder, StatusCode, Url, header,
    redirect::Policy,
};
use serde::de::DeserializeOwned;

use crate::domain::{
    Caller, Permission, Status,
    management::{Action, CheckerOperation, CheckerSubmission, Player, Saves, canonical_uuid},
};

use super::config::CheckerTls;

const MAX_RESULT_BYTES: usize = 64 * 1024;
const MAX_LIST_BYTES: usize = 512 * 1024;
pub(super) const MAX_ACTION_BYTES: usize = 4096;

pub(super) struct Scope<'a> {
    pub origin: &'a Url,
    pub caller: &'a Caller,
    pub permission: Permission,
    pub server_id: &'a str,
}

pub(super) enum CheckerError {
    InvalidAction,
    PayloadTooLarge,
    Conflict,
    NotFound,
    Unavailable,
}

pub(super) struct CheckerClient(Client);

impl CheckerClient {
    pub(super) fn new(tls: CheckerTls) -> Result<Self, &'static str> {
        let ca = fs::read(tls.ca_file).map_err(|_| "cannot read checker CA file")?;
        let roots = Certificate::from_pem_bundle(&ca).map_err(|_| "invalid checker CA file")?;
        if roots.is_empty() {
            return Err("checker CA file is empty");
        }
        let mut pem =
            fs::read(tls.cert_file).map_err(|_| "cannot read checker client cert file")?;
        pem.push(b'\n');
        pem.extend(fs::read(tls.key_file).map_err(|_| "cannot read checker client key file")?);
        let identity = Identity::from_pem(&pem).map_err(|_| "invalid checker client identity")?;
        let client = Client::builder()
            .tls_certs_only(roots)
            .identity(identity)
            .https_only(true)
            .no_proxy()
            .redirect(Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(3))
            .build()
            .map_err(|_| "invalid checker HTTPS configuration")?;
        Ok(Self(client))
    }

    fn request(&self, method: Method, scope: &Scope<'_>, path: &str) -> RequestBuilder {
        let mut url = scope.origin.clone();
        url.set_path(path);
        self.0
            .request(method, url)
            .header(header::ACCEPT, "application/json")
            .header("x-astro-actor", &scope.caller.id)
            .header("x-astro-permission", scope.permission.as_str())
            .header("x-astro-server-id", scope.server_id)
    }

    pub(super) async fn status(&self, scope: &Scope<'_>) -> Result<Status, CheckerError> {
        let status: Status = self.read(scope, "/status", MAX_RESULT_BYTES).await?;
        if status.server_id != scope.server_id {
            return Err(CheckerError::Unavailable);
        }
        Ok(status)
    }

    pub(super) async fn players(&self, scope: &Scope<'_>) -> Result<Vec<Player>, CheckerError> {
        self.read(scope, "/players", MAX_LIST_BYTES).await
    }

    pub(super) async fn saves(&self, scope: &Scope<'_>) -> Result<Saves, CheckerError> {
        self.read(scope, "/saves", MAX_LIST_BYTES).await
    }

    async fn read<T: DeserializeOwned>(
        &self,
        scope: &Scope<'_>,
        path: &str,
        limit: usize,
    ) -> Result<T, CheckerError> {
        let response = self
            .request(Method::GET, scope, path)
            .send()
            .await
            .map_err(|_| CheckerError::Unavailable)?;
        if response.status() != StatusCode::OK {
            return Err(CheckerError::Unavailable);
        }
        read_json(response, limit).await
    }

    pub(super) async fn action(
        &self,
        scope: &Scope<'_>,
        key: &str,
        action: Action,
    ) -> Result<(StatusCode, CheckerSubmission), CheckerError> {
        let body = serde_json::to_vec(&action).map_err(|_| CheckerError::InvalidAction)?;
        if body.len() > MAX_ACTION_BYTES {
            return Err(CheckerError::PayloadTooLarge);
        }
        let response = self
            .request(Method::POST, scope, "/actions")
            .header(header::CONTENT_TYPE, "application/json")
            .header("idempotency-key", key)
            .body(body)
            .send()
            .await
            .map_err(|_| CheckerError::Unavailable)?;
        let code = response.status();
        match code {
            StatusCode::ACCEPTED | StatusCode::OK => {}
            StatusCode::BAD_REQUEST => return Err(CheckerError::InvalidAction),
            StatusCode::CONFLICT => {
                #[derive(serde::Deserialize)]
                struct ErrorBody {
                    code: String,
                }
                let error: ErrorBody = read_json(response, MAX_RESULT_BYTES).await?;
                return Err(if error.code == "idempotency_conflict" {
                    CheckerError::Conflict
                } else {
                    CheckerError::Unavailable
                });
            }
            _ => return Err(CheckerError::Unavailable),
        }
        let result: CheckerSubmission = read_json(response, MAX_RESULT_BYTES).await?;
        if !canonical_uuid(&result.operation_id) {
            return Err(CheckerError::Unavailable);
        }
        Ok((code, result))
    }

    pub(super) async fn operation(
        &self,
        scope: &Scope<'_>,
        id: &str,
    ) -> Result<CheckerOperation, CheckerError> {
        let response = self
            .request(Method::GET, scope, &format!("/operations/{id}"))
            .send()
            .await
            .map_err(|_| CheckerError::Unavailable)?;
        match response.status() {
            StatusCode::OK => {}
            StatusCode::NOT_FOUND => return Err(CheckerError::NotFound),
            _ => return Err(CheckerError::Unavailable),
        }
        let result: CheckerOperation = read_json(response, MAX_RESULT_BYTES).await?;
        if result.operation_id != id {
            return Err(CheckerError::Unavailable);
        }
        Ok(result)
    }
}

async fn read_json<T: DeserializeOwned>(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<T, CheckerError> {
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| CheckerError::Unavailable)?
    {
        if chunk.len() > limit - body.len() {
            return Err(CheckerError::Unavailable);
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| CheckerError::Unavailable)
}
