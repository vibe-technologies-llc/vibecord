use serde_json::Value;

use crate::{Dispatch, Fetch, Snowflake};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MessageCommand {
    pub name: &'static str,
    pub description: &'static str,
    pub icon: Option<MenuIcon>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuIcon {
    Edit,
    Delete,
    Translate,
    Hide,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChatCommand {
    pub name: &'static str,
    pub description: &'static str,
    pub options: &'static [ChatOption],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChatOption {
    pub name: &'static str,
    pub description: &'static str,
    pub kind: ChatOptionKind,
    pub required: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatOptionKind {
    Text,
    Integer,
    Bool,
    Choice { options: &'static [&'static str] },
    User,
}

#[derive(Clone, Copy, Debug)]
pub struct MessageInvocation<'a> {
    pub command: &'a str,
    pub message_id: Snowflake,
    pub channel_id: Snowflake,
    pub guild_id: Option<Snowflake>,
    pub message: Option<&'a Value>,
}

#[derive(Clone, Copy, Debug)]
pub struct ChatInvocation<'a> {
    pub command: &'a str,
    pub channel_id: Snowflake,
    pub guild_id: Option<Snowflake>,
    pub options: &'a [(String, Value)],
}

impl<'a> ChatInvocation<'a> {
    pub fn option(&self, name: &str) -> Option<&'a Value> {
        self.options
            .iter()
            .find(|(option, _)| option == name)
            .map(|(_, value)| value)
    }

    pub fn text(&self, name: &str) -> Option<&'a str> {
        self.option(name).and_then(Value::as_str)
    }

    pub fn integer(&self, name: &str) -> Option<i64> {
        self.option(name).and_then(Value::as_i64)
    }

    pub fn bool(&self, name: &str) -> Option<bool> {
        self.option(name).and_then(Value::as_bool)
    }

    pub fn user(&self, name: &str) -> Option<Snowflake> {
        self.option(name).and_then(Snowflake::from_json)
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Invocation<'a> {
    Message(MessageInvocation<'a>),
    Chat(ChatInvocation<'a>),
}

impl Invocation<'_> {
    pub fn command(&self) -> &str {
        match self {
            Self::Message(invocation) => invocation.command,
            Self::Chat(invocation) => invocation.command,
        }
    }

    pub fn channel_id(&self) -> Snowflake {
        match self {
            Self::Message(invocation) => invocation.channel_id,
            Self::Chat(invocation) => invocation.channel_id,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CommandReply {
    pub content: String,
    pub dispatches: Vec<Dispatch>,
    pub redraws: Vec<Dispatch>,
    pub fetches: Vec<Fetch>,
    pub quiet: bool,
}

impl CommandReply {
    pub fn text(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            ..Self::default()
        }
    }

    pub fn quiet() -> Self {
        Self {
            quiet: true,
            ..Self::default()
        }
    }

    pub fn fetching(fetches: Vec<Fetch>) -> Self {
        Self {
            fetches,
            ..Self::default()
        }
    }

    pub fn fetching_quietly(fetches: Vec<Fetch>) -> Self {
        Self {
            fetches,
            ..Self::quiet()
        }
    }

    pub fn with_dispatch(mut self, dispatch: Dispatch) -> Self {
        self.dispatches.push(dispatch);
        self
    }

    pub fn redrawing(mut self, original: Value) -> Self {
        self.redraws
            .push(Dispatch::new("MESSAGE_UPDATE", None, original));
        self
    }

    pub fn is_deferred(&self) -> bool {
        !self.fetches.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn chat_options_are_read_by_name_and_type() {
        let options = vec![
            ("query".to_owned(), json!("hello")),
            ("count".to_owned(), json!(3)),
            ("loud".to_owned(), json!(true)),
        ];
        let invocation = ChatInvocation {
            command: "find",
            channel_id: Snowflake(1),
            guild_id: None,
            options: &options,
        };

        assert_eq!(invocation.text("query"), Some("hello"));
        assert_eq!(invocation.integer("count"), Some(3));
        assert_eq!(invocation.bool("loud"), Some(true));
        assert_eq!(invocation.text("count"), None);
        assert_eq!(invocation.option("missing"), None);
    }

    #[test]
    fn a_reply_with_fetches_is_deferred() {
        assert!(!CommandReply::text("done").is_deferred());
        assert!(
            CommandReply::fetching(vec![Fetch::web(http::Method::GET, "https://example.com/")])
                .is_deferred()
        );
    }
}
