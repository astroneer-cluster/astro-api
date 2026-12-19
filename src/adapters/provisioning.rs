use reqwest::{Method, RequestBuilder, StatusCode, header};

use crate::{
    application::provisioning::{CreateError, Registry, Unavailable},
    domain::provisioning::{GROUP_VERSION, NAMESPACE, Registration},
};

use super::{config::ProvisioningConfig, internal::read_json, kubernetes::KubernetesClient};

const MAX_REGISTRATION_BYTES: usize = 256 * 1024;

pub(super) struct KubernetesRegistry {
    client: KubernetesClient,
    pub template_revision: String,
}

impl KubernetesRegistry {
    pub(super) fn new(config: ProvisioningConfig) -> Result<Self, &'static str> {
        Ok(Self {
            client: KubernetesClient::in_cluster()?,
            template_revision: config.template_revision,
        })
    }

    async fn request(
        &self,
        method: Method,
        name: Option<&str>,
    ) -> Result<RequestBuilder, Unavailable> {
        let mut path = format!("/apis/{GROUP_VERSION}/namespaces/{NAMESPACE}/astroneerservers");
        if let Some(name) = name {
            if !crate::domain::valid_server_id(name) {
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
}

impl Registry for KubernetesRegistry {
    async fn create(&self, requested: Registration) -> Result<Registration, CreateError> {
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
