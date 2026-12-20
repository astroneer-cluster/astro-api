use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Start,
    Stop,
}

impl Action {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Queued,
    Running,
    Succeeded,
    Failed,
    Interrupted,
}

impl State {
    pub fn active(&self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }
}

#[derive(Deserialize, Serialize)]
pub struct Operation {
    pub server_id: String,
    pub operation_id: String,
    pub action: Action,
    pub state: State,
    #[serde(deserialize_with = "Option::deserialize")]
    pub reason: Option<Reason>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    Maintenance,
    StartupTimeout,
    StopTimeout,
    Ready,
    Stopped,
    RetryExhausted,
    ResourceConflict,
}
