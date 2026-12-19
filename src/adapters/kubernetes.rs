use std::{fs, path::PathBuf, time::Duration};

use reqwest::{Certificate, Client, Method, RequestBuilder, Url, header, redirect::Policy};

const ACCOUNT: &str = "/var/run/secrets/kubernetes.io/serviceaccount";

pub(super) struct KubernetesClient {
    client: Client,
    origin: Url,
    token_file: PathBuf,
}

impl KubernetesClient {
    pub(super) fn in_cluster() -> Result<Self, &'static str> {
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
        let origin = Url::parse("https://kubernetes.default.svc")
            .map_err(|_| "invalid internal Kubernetes address")?;
        Ok(Self {
            client,
            origin,
            token_file: format!("{ACCOUNT}/token").into(),
        })
    }

    pub(super) async fn request(&self, method: Method, path: &str) -> Result<RequestBuilder, ()> {
        self.request_with_query(method, path, &[]).await
    }

    pub(super) async fn request_with_query(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<RequestBuilder, ()> {
        let token = tokio::fs::read_to_string(&self.token_file)
            .await
            .map_err(|_| ())?;
        let token = token.trim();
        if token.is_empty() {
            return Err(());
        }
        let mut url = self.origin.clone();
        url.set_path(path);
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        Ok(self
            .client
            .request(method, url)
            .bearer_auth(token)
            .header(header::ACCEPT, "application/json"))
    }

    #[cfg(test)]
    pub(super) fn mock_http(origin: Url, token_file: PathBuf) -> Self {
        Self {
            client: Client::new(),
            origin,
            token_file,
        }
    }
}
