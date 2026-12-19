use std::{fs, time::Duration};

use reqwest::{
    Certificate, Client, Identity, Method, RequestBuilder, Url, header, redirect::Policy,
};
use serde::de::DeserializeOwned;

use super::config::TlsFiles;
use crate::domain::{Caller, Permission};

pub(super) const MAX_RESULT_BYTES: usize = 64 * 1024;

pub(super) struct Scope<'a> {
    pub origin: &'a Url,
    pub caller: &'a Caller,
    pub permission: Permission,
    pub server_id: &'a str,
}

pub(super) fn client(tls: TlsFiles) -> Result<Client, &'static str> {
    let ca = fs::read(tls.ca_file).map_err(|_| "cannot read internal CA file")?;
    let roots = Certificate::from_pem_bundle(&ca).map_err(|_| "invalid internal CA file")?;
    if roots.is_empty() {
        return Err("internal CA file is empty");
    }
    let mut pem = fs::read(tls.cert_file).map_err(|_| "cannot read internal client cert file")?;
    pem.push(b'\n');
    pem.extend(fs::read(tls.key_file).map_err(|_| "cannot read internal client key file")?);
    let identity = Identity::from_pem(&pem).map_err(|_| "invalid internal client identity")?;
    Client::builder()
        .tls_certs_only(roots)
        .identity(identity)
        .https_only(true)
        .no_proxy()
        .redirect(Policy::none())
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(3))
        .build()
        .map_err(|_| "invalid internal HTTPS configuration")
}

pub(super) fn request(
    client: &Client,
    method: Method,
    origin: &Url,
    scope: &Scope<'_>,
    path: &str,
) -> RequestBuilder {
    let mut url = origin.clone();
    url.set_path(path);
    client
        .request(method, url)
        .header(header::ACCEPT, "application/json")
        .header("x-astro-actor", &scope.caller.id)
        .header("x-astro-permission", scope.permission.as_str())
        .header("x-astro-server-id", scope.server_id)
}

pub(super) async fn read_json<T: DeserializeOwned>(
    mut response: reqwest::Response,
    limit: usize,
) -> Option<T> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if chunk.len() > limit - body.len() {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).ok()
}
