use std::{fs, time::Duration};

use reqwest::{Certificate, Client, Method, RequestBuilder, StatusCode, header, redirect::Policy};

use crate::{
    application::provisioning::{CreateError, Registry, Unavailable},
    domain::provisioning::{GROUP_VERSION, NAMESPACE, Registration},
};

use super::{config::ProvisioningConfig, internal::read_json};

const ACCOUNT: &str = "/var/run/secrets/kubernetes.io/serviceaccount";
const MAX_REGISTRATION_BYTES: usize = 256 * 1024;

pub(super) struct KubernetesRegistry {
    client: Client,
    pub template_revision: String,
}

impl KubernetesRegistry {
    pub(super) fn new(config: ProvisioningConfig) -> Result<Self, &'static str> {
        let ca = fs::read(format!("{ACCOUNT}/ca.crt"))
            .map_err(|_| "cannot read provisioning service account CA")?;
        let roots = Certificate::from_pem_bundle(&ca)
            .map_err(|_| "invalid provisioning service account CA")?;
        if roots.is_empty() {
            return Err("provisioning service account CA is empty");
        }
        let client = Client::builder()
            .tls_certs_only(roots)
            .https_only(true)
            .no_proxy()
            .redirect(Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(3))
            .build()
            .map_err(|_| "invalid provisioning Kubernetes client configuration")?;
        Ok(Self {
            client,
            template_revision: config.template_revision,
        })
    }

    async fn request(
        &self,
        method: Method,
        name: Option<&str>,
    ) -> Result<RequestBuilder, Unavailable> {
        let token = tokio::fs::read_to_string(format!("{ACCOUNT}/token"))
            .await
            .map_err(|_| Unavailable)?;
        let token = token.trim();
        if token.is_empty() {
            return Err(Unavailable);
        }
        let mut url = format!(
            "https://kubernetes.default.svc/apis/{GROUP_VERSION}/namespaces/{NAMESPACE}/astroneerservers"
        );
        if let Some(name) = name {
            if !crate::domain::valid_server_id(name) {
                return Err(Unavailable);
            }
            url.push('/');
            url.push_str(name);
        }
        Ok(self
            .client
            .request(method, url)
            .bearer_auth(token)
            .header(header::ACCEPT, "application/json"))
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
