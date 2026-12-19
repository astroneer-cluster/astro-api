use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
pub struct Player {
    id: String,
    name: String,
    #[serde(deserialize_with = "Option::deserialize")]
    category: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub struct Saves {
    #[serde(deserialize_with = "Option::deserialize")]
    active_save_name: Option<String>,
    game_list: Vec<Save>,
}

#[derive(Deserialize, Serialize)]
struct Save {
    name: String,
    date: String,
    #[serde(deserialize_with = "Option::deserialize")]
    creative_mode: Option<bool>,
    #[serde(deserialize_with = "Option::deserialize")]
    glitchwalkers_save: Option<bool>,
    #[serde(deserialize_with = "Option::deserialize")]
    megatech_save: Option<bool>,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    SaveWorld {
        name: Option<String>,
    },
    CreateWorld {
        name: String,
        #[serde(default)]
        mode: WorldMode,
    },
    LoadWorld {
        name: String,
    },
    KickPlayer {
        player_id: String,
    },
    SetPlayerCategory {
        player_name: String,
        category: Category,
    },
    SetWhitelist {
        enabled: bool,
    },
    ShutdownServer {},
}

#[derive(Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorldMode {
    #[default]
    Standard,
    Glitchwalkers,
    Megatech,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Unlisted,
    Whitelisted,
    Blacklisted,
    Admin,
    Pending,
    Owner,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionType {
    SaveWorld,
    CreateWorld,
    LoadWorld,
    KickPlayer,
    SetPlayerCategory,
    SetWhitelist,
    ShutdownServer,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationState {
    Queued,
    Dispatching,
    Sent,
    Succeeded,
    Failed,
    Unknown,
    Cancelled,
}

#[derive(Deserialize)]
pub struct CheckerSubmission {
    pub operation_id: String,
    pub state: OperationState,
}

#[derive(Deserialize)]
pub struct CheckerOperation {
    pub operation_id: String,
    pub state: OperationState,
    pub action: ActionType,
    #[serde(deserialize_with = "Option::deserialize")]
    pub reason: Option<String>,
    pub updated_at: DateTime<Utc>,
}

pub enum OperationRef<'a> {
    Checker(&'a str),
    Router,
    Api,
}

impl<'a> OperationRef<'a> {
    pub fn parse(value: &'a str) -> Option<Self> {
        let (owner, uuid) = value.split_once('-')?;
        if !canonical_uuid(uuid) {
            return None;
        }
        match owner {
            "checker" => Some(Self::Checker(uuid)),
            "router" => Some(Self::Router),
            "api" => Some(Self::Api),
            _ => None,
        }
    }
}

pub fn canonical_uuid(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte),
        })
}

pub fn public_reason(reason: &str) -> bool {
    matches!(
        reason,
        "already_active"
            | "already_configured"
            | "command_delivery_uncertain"
            | "checker_restarted"
            | "invalid_arguments"
            | "no_active_world"
            | "operation_store_unavailable"
            | "player_list_unavailable"
            | "player_not_online"
            | "queue_deadline_expired"
            | "rcon_auth_or_statistics_failed"
            | "rcon_unavailable"
            | "rcon_rejected"
            | "rcon_stopped"
            | "result_not_confirmed"
            | "save_already_exists"
            | "save_could_be_automatic"
            | "save_list_unavailable"
            | "save_not_found"
            | "settings_unavailable"
            | "state_observed"
    )
}
