use std::collections::BTreeMap;

use chrono::{DateTime, FixedOffset};
use serde::{Deserialize, Serialize};

pub mod lifecycle;
pub mod management;
pub mod provisioning;
pub mod reservations;

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    View,
    Operate,
}

impl Permission {
    pub fn allows(self, required: Self) -> bool {
        !matches!((self, required), (Self::View, Self::Operate))
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::View => "view",
            Self::Operate => "operate",
        }
    }
}

pub struct Caller {
    pub id: String,
    pub permissions: BTreeMap<String, Permission>,
    pub can_create: bool,
}

pub fn valid_server_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    (1..=40).contains(&bytes.len())
        && id != "servers"
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|&byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && !id.ends_with('-')
}

pub fn valid_caller_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:@-".contains(&byte))
}

#[derive(Deserialize, Serialize)]
pub struct Status {
    pub server_id: String,
    local: Local,
    external: External,
    #[serde(deserialize_with = "Option::deserialize")]
    server_name: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    build: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    average_fps: Option<f64>,
    #[serde(deserialize_with = "Option::deserialize")]
    access: Option<Access>,
    #[serde(deserialize_with = "Option::deserialize")]
    world: Option<World>,
}

#[derive(Deserialize, Serialize)]
struct Local {
    state: LocalState,
    #[serde(deserialize_with = "Option::deserialize")]
    checked_at: Option<DateTime<FixedOffset>>,
    udp_bound: bool,
    rcon_responded: bool,
    #[serde(deserialize_with = "Option::deserialize")]
    reason: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum LocalState {
    Starting,
    Ready,
    Degraded,
}

#[derive(Deserialize, Serialize)]
struct External {
    state: ExternalState,
    checked_at: (),
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum ExternalState {
    Unknown,
}

#[derive(Deserialize, Serialize)]
struct Access {
    #[serde(deserialize_with = "Option::deserialize")]
    has_password: Option<bool>,
    #[serde(deserialize_with = "Option::deserialize")]
    whitelist_only: Option<bool>,
}

#[derive(Deserialize, Serialize)]
struct World {
    #[serde(deserialize_with = "Option::deserialize")]
    name: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    online_players: Option<u64>,
    #[serde(deserialize_with = "Option::deserialize")]
    max_players: Option<u32>,
    #[serde(deserialize_with = "Option::deserialize")]
    creative_mode: Option<bool>,
}
