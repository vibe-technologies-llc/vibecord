use http::Method;
use serde_json::json;
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, ChatOption, ChatOptionKind, CommandReply, Fetch, Fetched,
    HookContext, Invocation, Plugin, PluginMeta,
};

const MESSAGE: &str = "message";
const SEND_TAG: &str = "send";

const MESSAGE_OPTION: &[ChatOption] = &[ChatOption {
    name: MESSAGE,
    description: "Text to send before the kaomoji",
    kind: ChatOptionKind::Text,
    required: false,
}];

const KAOMOJI: &[(&str, &str)] = &[
    ("dissatisfaction", "＞﹏＜"),
    ("smug", "ಠ_ಠ"),
    ("happy", "ヽ(´▽`)/"),
    ("crying", "ಥ_ಥ"),
    ("angry", "ヽ(｀Д´)ﾉ"),
    ("anger", "ヽ(o｀皿′o)ﾉ"),
    ("joy", "<(￣︶￣)>"),
    ("blush", "(⁄ ⁄•⁄ω⁄•⁄ ⁄)"),
    ("confused", "(•ิ_•ิ)?"),
    ("sleeping", "(ᴗ_ᴗ)"),
    ("laughing", "o(≧▽≦)o"),
];

const fn command(name: &'static str, description: &'static str) -> ChatCommand {
    ChatCommand {
        name,
        description,
        options: MESSAGE_OPTION,
    }
}

static META: PluginMeta = PluginMeta {
    id: "more-kaomoji",
    name: "More Kaomoji",
    description: "Adds commands like /smug and /happy that send your message with a kaomoji after it, the way /shrug does.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[
        command("dissatisfaction", "Send ＞﹏＜ after your message"),
        command("smug", "Send ಠ_ಠ after your message"),
        command("happy", "Send ヽ(´▽`)/ after your message"),
        command("crying", "Send ಥ_ಥ after your message"),
        command("angry", "Send ヽ(｀Д´)ﾉ after your message"),
        command("anger", "Send ヽ(o｀皿′o)ﾉ after your message"),
        command("joy", "Send <(￣︶￣)> after your message"),
        command("blush", "Send (⁄ ⁄•⁄ω⁄•⁄ ⁄) after your message"),
        command("confused", "Send (•ิ_•ิ)? after your message"),
        command("sleeping", "Send (ᴗ_ᴗ) after your message"),
        command("laughing", "Send o(≧▽≦)o after your message"),
    ],
    settings: &[],
};

pub struct MoreKaomoji;

fn kaomoji(command: &str) -> Option<&'static str> {
    KAOMOJI
        .iter()
        .find(|(name, _)| *name == command)
        .map(|(_, face)| *face)
}

impl Plugin for MoreKaomoji {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn on_chat_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        let Some(face) = kaomoji(invocation.command) else {
            return CommandReply::default();
        };

        let content = match invocation.text(MESSAGE).map(str::trim) {
            Some(text) if !text.is_empty() => format!("{text} {face}"),
            _ => face.to_owned(),
        };

        CommandReply::fetching(vec![
            Fetch::discord(
                Method::POST,
                format!("/channels/{}/messages", invocation.channel_id),
            )
            .json(json!({ "content": content }))
            .tagged(SEND_TAG),
        ])
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        _invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let Some(result) = Fetched::tagged(fetched, SEND_TAG).map(|fetched| &fetched.result) else {
            return CommandReply::text("The message was never sent.");
        };

        match result {
            Ok(response) if response.is_success() => CommandReply::quiet(),
            Ok(response) => CommandReply::text(format!(
                "Discord refused the message (HTTP {}).",
                response.status
            )),
            Err(error) => CommandReply::text(format!("Sending failed: {error}.")),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;
    use vibecord_plugin_api::{Session, Snowflake};

    use super::*;
    use crate::testing::context;

    fn sent(command: &str, message: Option<&str>) -> Option<Value> {
        let session = Session::default();
        let options: Vec<(String, Value)> = message
            .map(|text| vec![(MESSAGE.to_owned(), json!(text))])
            .unwrap_or_default();

        MoreKaomoji
            .on_chat_command(
                context(&session),
                &ChatInvocation {
                    command,
                    channel_id: Snowflake(50),
                    guild_id: None,
                    options: &options,
                },
            )
            .fetches
            .first()
            .and_then(|fetch| fetch.body.clone())
    }

    #[test]
    fn the_kaomoji_follows_the_message() {
        assert_eq!(
            sent("smug", Some("sure ")),
            Some(json!({ "content": "sure ಠ_ಠ" }))
        );
        assert_eq!(sent("happy", None), Some(json!({ "content": "ヽ(´▽`)/" })));
        assert_eq!(sent("unknown", None), None);
    }

    #[test]
    fn every_command_has_its_kaomoji() {
        for command in META.chat_commands {
            assert!(kaomoji(command.name).is_some(), "{}", command.name);
            assert!(command.description.contains(kaomoji(command.name).unwrap()));
        }

        assert_eq!(META.chat_commands.len(), KAOMOJI.len());
    }
}
