use std::{fs, time::Duration};

use reqwest::{Certificate, Client, Identity, StatusCode, Url, header, redirect::Policy};

use crate::domain::{Caller, Permission, Status};

use super::config::CheckerTls;

const MAX_STATUS_BYTES: usize = 64 * 1024;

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
            .timeout(Duration::from_secs(3))
            .build()
            .map_err(|_| "invalid checker HTTPS configuration")?;
        Ok(Self(client))
    }

    pub(super) async fn status(
        &self,
        url: &Url,
        caller: &Caller,
        permission: Permission,
        server_id: &str,
    ) -> Option<Status> {
        let mut response = self
            .0
            .get(url.clone())
            .header(header::ACCEPT, "application/json")
            .header("x-astro-actor", &caller.id)
            .header("x-astro-permission", permission.as_str())
            .header("x-astro-server-id", server_id)
            .send()
            .await
            .ok()?;
        if response.status() != StatusCode::OK {
            return None;
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if chunk.len() > MAX_STATUS_BYTES - body.len() {
                return None;
            }
            body.extend_from_slice(&chunk);
        }
        let status: Status = serde_json::from_slice(&body).ok()?;
        (status.server_id == server_id).then_some(status)
    }
}
