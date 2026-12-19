use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    net::SocketAddr,
    path::{Path, PathBuf},
};

use reqwest::Url;
use serde::Deserialize;

use crate::domain::{Caller, Permission, valid_caller_id, valid_server_id};

use super::auth::Credentials;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    listen: SocketAddr,
    checker_tls: CheckerTls,
    servers: Vec<ServerConfig>,
    callers: Vec<CallerConfig>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CheckerTls {
    pub(super) ca_file: PathBuf,
    pub(super) cert_file: PathBuf,
    pub(super) key_file: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ServerConfig {
    id: String,
    checker_url: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CallerConfig {
    id: String,
    token_file: PathBuf,
    permissions: BTreeMap<String, Permission>,
}

pub(super) struct Settings {
    pub(super) listen: SocketAddr,
    pub(super) checker_tls: CheckerTls,
    pub(super) registry: BTreeMap<String, Url>,
    pub(super) credentials: Credentials,
}

impl Settings {
    pub(super) fn load(path: &Path) -> Result<Self, &'static str> {
        let file = fs::read(path).map_err(|_| "cannot read configuration file")?;
        let config: Config = serde_json::from_slice(&file).map_err(|_| "invalid configuration")?;
        if [
            &config.checker_tls.ca_file,
            &config.checker_tls.cert_file,
            &config.checker_tls.key_file,
        ]
        .iter()
        .any(|path| !path.is_absolute())
        {
            return Err("checker TLS paths must be absolute");
        }

        let mut registry = BTreeMap::new();
        for ServerConfig { id, checker_url } in config.servers {
            if !valid_server_id(&id) {
                return Err("invalid registered server ID");
            }
            if registry
                .insert(id, checker_status_url(&checker_url)?)
                .is_some()
            {
                return Err("duplicate registered server ID");
            }
        }
        let mut credentials = Credentials::default();
        let mut caller_ids = BTreeSet::new();
        for CallerConfig {
            id,
            token_file,
            permissions,
        } in config.callers
        {
            if !valid_caller_id(&id) || !caller_ids.insert(id.clone()) {
                return Err("invalid or duplicate caller ID");
            }
            if !token_file.is_absolute() {
                return Err("caller token file path must be absolute");
            }
            if permissions
                .keys()
                .any(|server| !registry.contains_key(server))
            {
                return Err("caller grants reference an unknown server ID");
            }
            let token =
                fs::read_to_string(token_file).map_err(|_| "cannot read caller token file")?;
            credentials.insert(Caller { id, permissions }, &token)?;
        }
        Ok(Self {
            listen: config.listen,
            checker_tls: config.checker_tls,
            registry,
            credentials,
        })
    }
}

fn checker_status_url(value: &str) -> Result<Url, &'static str> {
    let mut url = Url::parse(value).map_err(|_| "invalid checker URL")?;
    if url.scheme() != "https"
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("checker URL must be an HTTPS origin");
    }
    url.set_path("/status");
    Ok(url)
}
