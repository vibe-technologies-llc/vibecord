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

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    Notify(Notice),
    Save(Value),
    Fetch(Vec<Fetch>),
    Gateway(GatewayCommand),
    Timer { after_millis: u64 },
}
