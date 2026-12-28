use reqwest::{Client, Method, StatusCode, Url};

use super::{
    config::RouterSettings,
    internal::{self, MAX_RESULT_BYTES, Scope},
};
use crate::domain::{
    lifecycle::{Action, Operation},
    management::OperationRef,
};

mod acl;
mod provisioning;

pub(super) enum RouterError {
    InvalidInput,
    Conflict,
    NotFound,
    Unavailable,
}

pub(super) struct RouterClient {
    origin: Url,
    client: Client,
}

impl RouterClient {
    pub(super) fn new(settings: RouterSettings) -> Result<Self, &'static str> {
        let client = internal::client(settings.tls)?;
        Ok(Self {
            origin: settings.origin,
            client,
        })
    }

    pub(super) async fn submit(
        &self,
        scope: &Scope<'_>,
        key: &str,
        action: Action,
    ) -> Result<(StatusCode, Operation), RouterError> {
        let path = format!("/servers/{}/{}", scope.server_id, action.as_str());
        let response = internal::request(&self.client, Method::POST, &self.origin, scope, &path)
            .header("idempotency-key", key)
            .send()
            .await
            .map_err(|_| RouterError::Unavailable)?;
        let code = response.status();
        match code {
            StatusCode::ACCEPTED | StatusCode::OK => {}
            StatusCode::BAD_REQUEST => return Err(RouterError::InvalidInput),
            StatusCode::CONFLICT => return Err(RouterError::Conflict),
            _ => return Err(RouterError::Unavailable),
        }
        let operation: Operation = internal::read_json(response, MAX_RESULT_BYTES)
            .await
            .ok_or(RouterError::Unavailable)?;
        if operation.server_id != scope.server_id
            || operation.action != action
            || !matches!(
                OperationRef::parse(&operation.operation_id),
                Some(OperationRef::Router)
            )
            || operation.state.active() != (code == StatusCode::ACCEPTED)
        {
            return Err(RouterError::Unavailable);
        }
        Ok((code, operation))
    }

    pub(super) async fn operation(
        &self,
        scope: &Scope<'_>,
        id: &str,
    ) -> Result<Operation, RouterError> {
        let path = format!("/operations/{id}");
        let response = internal::request(&self.client, Method::GET, &self.origin, scope, &path)
            .send()
            .await
            .map_err(|_| RouterError::Unavailable)?;
        match response.status() {
            StatusCode::OK => {}
            StatusCode::NOT_FOUND => return Err(RouterError::NotFound),
            _ => return Err(RouterError::Unavailable),
        }
        let operation: Operation = internal::read_json(response, MAX_RESULT_BYTES)
            .await
            .ok_or(RouterError::Unavailable)?;
        if operation.server_id != scope.server_id || operation.operation_id != id {
            return Err(RouterError::Unavailable);
        }
        Ok(operation)
    }
}
