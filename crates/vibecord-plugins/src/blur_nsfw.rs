use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, HookContext, Plugin, PluginMeta, PluginSettings, RequestHead,
    RestResponse, Session, SettingSpec, Snowflake,
};

use crate::{carriers, routes, terms};

const SPOILER_PREFIX: &str = "SPOILER_";
const SPOILER_FLAG: u64 = 1 << 3;
const AGE_RESTRICTED: u64 = 3;
const WATCHED: &[&str] = &[
    "READY",
    "GUILD_CREATE",
    "GUILD_UPDATE",
    "CHANNEL_CREATE",
    "CHANNEL_UPDATE",
    "THREAD_CREATE",
    "THREAD_UPDATE",
    "MESSAGE_CREATE",
    "MESSAGE_UPDATE",
];

static META: PluginMeta = PluginMeta {
    id: "blur-nsfw",
    name: "Blur NSFW",
    description: "Hides files in age-restricted channels and servers behind a spoiler until you click them.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec::bool(
            "everywhere",
            "Spoil files in every channel, age-restricted or not.",
            false,
        ),
        SettingSpec::text(
            "skip_channels",
            "Channel ids whose files are left as they are, separated by commas.",
            "",
        ),
    ],
};

#[derive(Default)]
pub struct BlurNsfw {
    channels: HashSet<Snowflake>,
    guilds: HashSet<Snowflake>,
    parents: HashMap<Snowflake, Snowflake>,
    everywhere: bool,
    skipped: HashSet<Snowflake>,
}

fn array<'a>(object: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    object
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

fn spoil(message: &mut Value) {
    for attachment in message
        .get_mut("attachments")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        if let Some(name) = attachment.get("filename").and_then(Value::as_str)
            && !name.starts_with(SPOILER_PREFIX)
        {
            attachment["filename"] = json!(format!("{SPOILER_PREFIX}{name}"));
        }

        let flags = attachment.get("flags").and_then(Value::as_u64).unwrap_or(0);

        attachment["flags"] = json!(flags | SPOILER_FLAG);
    }
}

impl BlurNsfw {
    fn learn_channel(&mut self, channel: &Value) {
        let Some(id) = Snowflake::field(channel, "id") else {
            return;
        };

        if let Some(parent) = Snowflake::field(channel, "parent_id") {
            self.parents.insert(id, parent);
        }

        match channel.get("nsfw").and_then(Value::as_bool) {
            Some(true) => {
                self.channels.insert(id);
            }

            Some(false) => {
                self.channels.remove(&id);
            }

            None => {}
        }
    }

    fn learn_guild(&mut self, guild: &Value) {
        let Some(id) = Snowflake::field(guild, "id") else {
            return;
        };
        let level = guild
            .get("nsfw_level")
            .or_else(|| guild.get("properties")?.get("nsfw_level"))
            .and_then(Value::as_u64);

        match level {
            Some(AGE_RESTRICTED) => {
                self.guilds.insert(id);
            }

            Some(_) => {
                self.guilds.remove(&id);
            }

            None => {}
        }

        for channel in array(guild, "channels").chain(array(guild, "threads")) {
            self.learn_channel(channel);
        }
    }

    fn is_restricted(
        &self,
        session: &Session,
        channel: Snowflake,
        guild: Option<Snowflake>,
    ) -> bool {
        let parent = self.parents.get(&channel).copied();

        if self.skipped.contains(&channel)
            || parent.is_some_and(|parent| self.skipped.contains(&parent))
        {
            return false;
        }

        if self.everywhere {
            return true;
        }

        let guild = guild
            .or_else(|| session.guild_of_channel(channel))
            .or_else(|| parent.and_then(|parent| session.guild_of_channel(parent)));

        self.channels.contains(&channel)
            || parent.is_some_and(|parent| self.channels.contains(&parent))
            || guild.is_some_and(|guild| self.guilds.contains(&guild))
    }

    fn on_message(&self, session: &Session, message: &mut Value) {
        let Some(channel) = Snowflake::field(message, "channel_id") else {
            return;
        };

        if self.is_restricted(session, channel, Snowflake::field(message, "guild_id")) {
            spoil(message);
        }
    }
}

impl Plugin for BlurNsfw {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.everywhere = settings.bool("everywhere");
        self.skipped = terms::ids(settings.text("skip_channels"));
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        WATCHED.contains(&name)
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        match event.name.as_str() {
            "READY" => {
                for guild in array(&event.data, "guilds") {
                    self.learn_guild(guild);
                }
            }

            "GUILD_CREATE" | "GUILD_UPDATE" => self.learn_guild(&event.data),

            "MESSAGE_CREATE" | "MESSAGE_UPDATE" => {
                self.on_message(context.session, &mut event.data)
            }

            _ => self.learn_channel(&event.data),
        }

        DispatchFlow::Forward
    }

    fn wants_response(&self, head: &RequestHead) -> bool {
        (self.everywhere || !self.channels.is_empty() || !self.guilds.is_empty())
            && routes::is_message_list(head)
    }

    fn on_response(
        &mut self,
        context: HookContext<'_>,
        head: &RequestHead,
        response: &mut RestResponse,
    ) {
        let Some(channel) = routes::channel_of(head) else {
            return;
        };

        if !self.is_restricted(context.session, channel, None) {
            return;
        }

        for message in carriers::page_messages(response) {
            spoil(message);
        }
    }
}

#[cfg(test)]
mod tests {
    use http::Method;

    use super::*;
    use crate::testing::{configured, context, head};

    fn run(plugin: &mut BlurNsfw, session: &Session, name: &str, data: Value) -> Value {
        let mut event = Dispatch::new(name, Some(1), data);

        plugin.on_dispatch(context(session), &mut event);

        event.data
    }

    fn message(channel: &str) -> Value {
        json!({
            "id": "1",
            "channel_id": channel,
            "attachments": [
                { "filename": "photo.png", "flags": 0 },
                { "filename": "SPOILER_already.png" },
            ],
        })
    }

    fn names(message: &Value) -> Vec<&str> {
        array(message, "attachments")
            .filter_map(|attachment| attachment["filename"].as_str())
            .collect()
    }

    fn ready() -> Value {
        json!({
            "guilds": [
                {
                    "id": "1",
                    "properties": { "nsfw_level": 0 },
                    "channels": [{ "id": "10", "nsfw": true }, { "id": "11", "nsfw": false }],
                    "threads": [{ "id": "12", "parent_id": "10" }],
                },
                { "id": "2", "properties": { "nsfw_level": 3 }, "channels": [{ "id": "20" }] },
            ],
        })
    }

    #[test]
    fn files_in_restricted_channels_threads_and_servers_become_spoilers() {
        let mut plugin = BlurNsfw::default();
        let mut session = Session::default();

        session.channel_guilds.insert(Snowflake(20), Snowflake(2));

        run(&mut plugin, &session, "READY", ready());

        let restricted = run(&mut plugin, &session, "MESSAGE_CREATE", message("10"));
        let thread = run(&mut plugin, &session, "MESSAGE_CREATE", message("12"));
        let server = run(&mut plugin, &session, "MESSAGE_CREATE", message("20"));
        let open = run(&mut plugin, &session, "MESSAGE_CREATE", message("11"));

        assert_eq!(
            names(&restricted),
            vec!["SPOILER_photo.png", "SPOILER_already.png"]
        );
        assert_eq!(restricted["attachments"][0]["flags"], json!(SPOILER_FLAG));
        assert_eq!(restricted["attachments"][1]["flags"], json!(SPOILER_FLAG));
        assert_eq!(names(&thread)[0], "SPOILER_photo.png");
        assert_eq!(names(&server)[0], "SPOILER_photo.png");
        assert_eq!(open, message("11"));
    }

    #[test]
    fn channel_updates_and_loaded_pages_follow_the_flag() {
        let mut plugin = BlurNsfw::default();
        let session = Session::default();
        let page = head(Method::GET, "/api/v9/channels/11/messages");

        run(&mut plugin, &session, "READY", ready());
        run(
            &mut plugin,
            &session,
            "CHANNEL_UPDATE",
            json!({ "id": "11", "nsfw": true }),
        );
        run(
            &mut plugin,
            &session,
            "CHANNEL_UPDATE",
            json!({ "id": "10", "nsfw": false }),
        );

        let mut response = RestResponse {
            status: 200,
            body: Some(json!([message("11")])),
        };

        assert!(plugin.wants_response(&page));

        plugin.on_response(context(&session), &page, &mut response);

        assert_eq!(names(&response.body.unwrap()[0])[0], "SPOILER_photo.png");
        assert_eq!(
            run(&mut plugin, &session, "MESSAGE_CREATE", message("10")),
            message("10")
        );
    }

    #[test]
    fn everywhere_spoils_open_channels_except_the_skipped_ones_and_their_threads() {
        let mut plugin = configured(
            BlurNsfw::default(),
            json!({ "everywhere": true, "skip_channels": "10" }),
        );
        let session = Session::default();

        run(&mut plugin, &session, "READY", ready());

        assert_eq!(
            names(&run(&mut plugin, &session, "MESSAGE_CREATE", message("11")))[0],
            "SPOILER_photo.png"
        );
        assert_eq!(
            run(&mut plugin, &session, "MESSAGE_CREATE", message("10")),
            message("10")
        );
        assert_eq!(
            run(&mut plugin, &session, "MESSAGE_CREATE", message("12")),
            message("12")
        );
        assert!(plugin.wants_response(&head(Method::GET, "/api/v9/channels/99/messages")));
    }

    #[test]
    fn by_default_open_channels_and_nothing_skipped() {
        let mut plugin = configured(BlurNsfw::default(), json!({}));
        let session = Session::default();

        assert!(!plugin.wants_response(&head(Method::GET, "/api/v9/channels/11/messages")));
        assert_eq!(
            run(&mut plugin, &session, "MESSAGE_CREATE", message("11")),
            message("11")
        );
    }
}
