use std::collections::BTreeMap;

use chrono::{DateTime, FixedOffset};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    View,
    Operate,
}

impl Permission {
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
    server_name: Option<String>,
    build: Option<String>,
    average_fps: Option<f64>,
    access: Option<Access>,
    world: Option<World>,
}

#[derive(Deserialize, Serialize)]
struct Local {
    state: LocalState,
    checked_at: Option<DateTime<FixedOffset>>,
    udp_bound: bool,
    rcon_responded: bool,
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
    has_password: Option<bool>,
    whitelist_only: Option<bool>,
}

#[derive(Deserialize, Serialize)]
struct World {
    name: Option<String>,
    online_players: Option<u64>,
    max_players: Option<u32>,
    creative_mode: Option<bool>,
}
