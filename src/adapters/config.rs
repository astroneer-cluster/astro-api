use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, fs,
    net::SocketAddr,
    path::{Path, PathBuf},
};

use reqwest::Url;
use serde::{
    Deserialize, Deserializer,
    de::{Error, MapAccess, Visitor},
};

use crate::domain::{
    Caller, Permission, provisioning::PROVISIONER_ACTOR, reservations::SlotPool, valid_caller_id,
    valid_server_id,
};

use super::auth::Credentials;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    listen: SocketAddr,
    checker_tls: TlsFiles,
    router_control: Option<RouterConfig>,
    provisioning: Option<ProvisioningConfig>,
    servers: Vec<ServerConfig>,
    callers: Vec<CallerConfig>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TlsFiles {
    pub(super) ca_file: PathBuf,
    pub(super) cert_file: PathBuf,
    pub(super) key_file: PathBuf,
}

impl TlsFiles {
    fn absolute(&self) -> bool {
        [
            self.ca_file.as_path(),
            self.cert_file.as_path(),
            self.key_file.as_path(),
        ]
        .iter()
        .all(|path| path.is_absolute())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RouterConfig {
    url: String,
    tls: TlsFiles,
}

pub(super) struct RouterSettings {
    pub origin: Url,
    pub tls: TlsFiles,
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
    #[serde(deserialize_with = "read_permissions")]
    permissions: BTreeMap<String, Permission>,
    #[serde(default)]
    cluster_permissions: Vec<ClusterPermission>,
}

fn read_permissions<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, Permission>, D::Error> {
    struct Permissions;

    impl<'de> Visitor<'de> for Permissions {
        type Value = BTreeMap<String, Permission>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("an object with one grant per server ID")
        }

        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
            let mut permissions = BTreeMap::new();
            while let Some((server, grant)) = map.next_entry()? {
                if permissions.insert(server, grant).is_some() {
                    return Err(M::Error::custom("duplicate server grant"));
                }
            }
            Ok(permissions)
        }
    }

    deserializer.deserialize_map(Permissions)
}

#[derive(Deserialize)]
enum ClusterPermission {
    #[serde(rename = "servers:create")]
    CreateServer,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProvisioningConfig {
    pub template_revision: String,
    #[serde(default = "accept_registrations")]
    pub allow_new_registrations: bool,
    #[serde(default)]
    pub reserve_endpoints: bool,
    #[serde(default)]
    pub playit_slots: Vec<String>,
    #[serde(default)]
    pub direct_slots: Vec<String>,
    pub template_file: Option<PathBuf>,
    #[serde(default)]
    pub reconcile_servers: bool,
}

impl ProvisioningConfig {
    pub(super) fn slot_pool(&self) -> SlotPool {
        if !self.direct_slots.is_empty() {
            SlotPool::DirectV1(self.direct_slots.iter().cloned().collect())
        } else if !self.playit_slots.is_empty() {
            SlotPool::PlayitV2(self.playit_slots.iter().cloned().collect())
        } else {
            SlotPool::Legacy
        }
    }
}

fn valid_slots(slots: &[String]) -> bool {
    slots.iter().all(|slot| valid_server_id(slot))
        && slots.iter().collect::<BTreeSet<_>>().len() == slots.len()
}

fn accept_registrations() -> bool {
    true
}

pub(super) struct Settings {
    pub(super) listen: SocketAddr,
    pub(super) checker_tls: TlsFiles,
    pub(super) router_control: Option<RouterSettings>,
    pub(super) provisioning: Option<ProvisioningConfig>,
    pub(super) registry: BTreeMap<String, Url>,
    pub(super) credentials: Credentials,
}

impl Settings {
    pub(super) fn load(path: &Path) -> Result<Self, &'static str> {
        let file = fs::read(path).map_err(|_| "cannot read configuration file")?;
        let config: Config = serde_json::from_slice(&file).map_err(|_| "invalid configuration")?;
        let provisioning = config.provisioning;
        if provisioning
            .as_ref()
            .is_some_and(|config| !valid_caller_id(&config.template_revision))
        {
            return Err("invalid provisioning template revision");
        }
        if provisioning.as_ref().is_some_and(|config| {
            !valid_slots(&config.playit_slots)
                || !valid_slots(&config.direct_slots)
                || (!config.playit_slots.is_empty() && !config.direct_slots.is_empty())
        }) {
            return Err("invalid provisioning slots");
        }
        if provisioning.as_ref().is_some_and(|provision| {
            provision
                .template_file
                .as_ref()
                .is_some_and(|path| !path.is_absolute())
                || (provision.reconcile_servers
                    && (!provision.reserve_endpoints
                        || (provision.playit_slots.is_empty()
                            && provision.direct_slots.is_empty())
                        || provision.template_file.is_none()
                        || config.router_control.is_none()))
        }) {
            return Err("invalid server reconciliation configuration");
        }
        if !config.checker_tls.absolute() {
            return Err("checker TLS paths must be absolute");
        }
        let router_control = match config.router_control {
            Some(router) if router.tls.absolute() => Some(RouterSettings {
                origin: https_origin(&router.url).ok_or("router URL must be an HTTPS origin")?,
                tls: router.tls,
            }),
            Some(_) => return Err("router TLS paths must be absolute"),
            None => None,
        };

        let mut registry = BTreeMap::new();
        for ServerConfig { id, checker_url } in config.servers {
            if !valid_server_id(&id) {
                return Err("invalid registered server ID");
            }
            let origin = https_origin(&checker_url).ok_or("checker URL must be an HTTPS origin")?;
            if registry.insert(id, origin).is_some() {
                return Err("duplicate registered server ID");
            }
        }
        let mut credentials = Credentials::default();
        let mut caller_ids = BTreeSet::new();
        for CallerConfig {
            id,
            token_file,
            permissions,
            cluster_permissions,
        } in config.callers
        {
            if !valid_caller_id(&id) || id == PROVISIONER_ACTOR || !caller_ids.insert(id.clone()) {
                return Err("invalid or duplicate caller ID");
            }
            if !token_file.is_absolute() {
                return Err("caller token file path must be absolute");
            }
            if permissions.keys().any(|server| {
                !valid_server_id(server)
                    || (provisioning.is_none() && !registry.contains_key(server))
            }) {
                return Err("caller grants reference an unknown server ID");
            }
            let token =
                fs::read_to_string(token_file).map_err(|_| "cannot read caller token file")?;
            let can_create = cluster_permissions
                .iter()
                .any(|permission| matches!(permission, ClusterPermission::CreateServer));
            credentials.insert(
                Caller {
                    id,
                    permissions,
                    can_create,
                },
                &token,
            )?;
        }
        Ok(Self {
            listen: config.listen,
            checker_tls: config.checker_tls,
            router_control,
            provisioning,
            registry,
            credentials,
        })
    }
}

fn https_origin(value: &str) -> Option<Url> {
    let url = Url::parse(value).ok()?;
    if url.scheme() != "https"
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    Some(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "viewer-fixture-token-00000000000000001";

    fn write_config(directory: &Path, grants: &str) -> PathBuf {
        let config = directory.join("config.json");
        let token = directory.join("token");
        fs::write(&token, TOKEN).unwrap();
        // Keep the permissions object as raw JSON so duplicate keys reach the parser.
        let input = format!(
            r#"{{
                "listen":"127.0.0.1:0",
                "checker_tls":{{"ca_file":"/ca","cert_file":"/cert","key_file":"/key"}},
                "provisioning":{{"template_revision":"approved-v1"}},
                "servers":[{{"id":"factory","checker_url":"https://factory.example"}}],
                "callers":[{{"id":"viewer","token_file":{},"permissions":{grants}}}]
            }}"#,
            serde_json::to_string(&token).unwrap()
        );
        fs::write(&config, input).unwrap();
        config
    }

    #[tokio::test]
    async fn duplicate_grants_fail_before_startup_without_echoing_input() {
        let directory = tempfile::tempdir().unwrap();
        for grants in [
            r#"{"factory":"view","factory":"view"}"#,
            r#"{"factory":"view","factory":"operate"}"#,
            r#"{"factory":"operate","factory":"view"}"#,
            r#"{"factory":"view","\u0066actory":"operate"}"#,
            r#"{"future":"operate","future":"operate"}"#,
        ] {
            let config = write_config(directory.path(), grants);
            assert_eq!(crate::serve(&config).await, Err("invalid configuration"));
        }
    }

    #[test]
    fn preserves_distinct_static_and_preassigned_grants() {
        let directory = tempfile::tempdir().unwrap();
        let config = write_config(directory.path(), r#"{"factory":"view","future":"operate"}"#);
        let settings = Settings::load(&config).unwrap();
        let mut headers = axum::http::HeaderMap::new();
        headers.insert("authorization", format!("Bearer {TOKEN}").parse().unwrap());
        let caller = settings.credentials.authenticate(&headers).unwrap();
        assert_eq!(caller.permissions["factory"].as_str(), "view");
        assert_eq!(caller.permissions["future"].as_str(), "operate");
        assert!(!settings.registry.contains_key("future"));
    }

    #[test]
    fn reservation_worker_is_disabled_unless_explicitly_selected() {
        let compatible: ProvisioningConfig =
            serde_json::from_str(r#"{"template_revision":"approved-v1"}"#).unwrap();
        assert!(!compatible.reserve_endpoints);
        assert!(!compatible.reconcile_servers);
        assert!(compatible.playit_slots.is_empty());
        assert!(compatible.allow_new_registrations);
        let enabled: ProvisioningConfig =
            serde_json::from_str(r#"{"template_revision":"approved-v1","reserve_endpoints":true}"#)
                .unwrap();
        assert!(enabled.reserve_endpoints);
    }

    #[test]
    fn rejects_a_public_credential_for_the_internal_provisioner() {
        let directory = tempfile::tempdir().unwrap();
        let config = directory.path().join("config.json");
        fs::write(
            &config,
            r#"{
            "listen":"127.0.0.1:8080",
            "checker_tls":{"ca_file":"/ca","cert_file":"/cert","key_file":"/key"},
            "servers":[],
            "callers":[{"id":"astro-provisioner","token_file":"/token","permissions":{}}]
        }"#,
        )
        .unwrap();
        assert!(matches!(
            Settings::load(&config),
            Err("invalid or duplicate caller ID")
        ));
    }
}
