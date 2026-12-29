use serde_json::Value;

use crate::{Fetch, GatewayCommand};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub title: String,
    pub body: String,
}

impl Notice {
    pub fn new(title: impl Into<String>, body: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            body: body.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SocketRequest {
    Open { port: u16 },
    Send(String),
    Close,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SocketEvent {
    Opened,
    Text(String),
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SteamStatus {
    Online,
    Away,
    Busy,
    Invisible,
    Offline,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    Notify(Notice),
    Save(Value),
    Fetch(Vec<Fetch>),
    Gateway(GatewayCommand),
    Timer { after_millis: u64 },
    Socket(SocketRequest),
    TurnOff,
    SteamStatus(SteamStatus),
}
