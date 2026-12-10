use serde_json::Value;

use crate::{Dispatch, Snowflake};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MessageCommand {
    pub name: &'static str,
    pub description: &'static str,
}

#[derive(Clone, Copy, Debug)]
pub struct MessageInvocation<'a> {
    pub command: &'a str,
    pub message_id: Snowflake,
    pub channel_id: Snowflake,
    pub guild_id: Option<Snowflake>,
    pub message: Option<&'a Value>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CommandReply {
    pub content: String,
    pub dispatches: Vec<Dispatch>,
}

impl CommandReply {
    pub fn text(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            dispatches: Vec::new(),
        }
    }

    pub fn with_dispatch(mut self, dispatch: Dispatch) -> Self {
        self.dispatches.push(dispatch);
        self
    }
}
