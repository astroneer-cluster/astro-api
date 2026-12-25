use reqwest::{Client, Method, RequestBuilder, StatusCode, header};
use serde::de::DeserializeOwned;

use crate::domain::{
    Status,
    management::{Action, CheckerOperation, CheckerSubmission, Player, Saves, canonical_uuid},
};

use super::{
    config::TlsFiles,
    internal::{self, MAX_RESULT_BYTES, Scope},
};

const MAX_LIST_BYTES: usize = 512 * 1024;
pub(super) const MAX_ACTION_BYTES: usize = 4096;

pub(super) enum CheckerError {
    InvalidAction,
    PayloadTooLarge,
    Conflict,
    NotFound,
    Unavailable,
}

pub(super) struct CheckerClient(Client);

impl CheckerClient {
    pub(super) fn new(tls: TlsFiles) -> Result<Self, &'static str> {
        internal::client(tls).map(Self)
    }

    #[cfg(test)]
    pub(super) fn from_test_client(client: Client) -> Self {
        Self(client)
    }

    fn request(&self, method: Method, scope: &Scope<'_>, path: &str) -> RequestBuilder {
        internal::request(&self.0, method, &scope.origin, scope, path)
    }

    pub(super) async fn status(&self, scope: &Scope<'_>) -> Result<Status, CheckerError> {
        let status: Status = self.read(scope, "/status", MAX_RESULT_BYTES).await?;
        if status.server_id != scope.server_id || !status.valid_history() {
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
    response: reqwest::Response,
    limit: usize,
) -> Result<T, CheckerError> {
    internal::read_json(response, limit)
        .await
        .ok_or(CheckerError::Unavailable)
}
