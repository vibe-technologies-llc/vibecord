use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{
    CommandReply, Dispatch, DispatchFlow, Fetch, Fetched, HookContext, Invocation, MessageCommand,
    MessageInvocation, Plugin, PluginMeta, Snowflake,
};

use crate::{
    markdown,
    message_notice::{self, Names},
    permissions::ChannelAccess,
    target,
    voice_rooms::{self, VoiceRooms, VoiceState},
};

const MENU: &str = "Voice Channel";
const VIEW_CHANNEL: u64 = 1 << 10;
const SERVER_NAME_CHARS: usize = 100;
const LOST: &str = "vibecord lost track of this command.";

static META: PluginMeta = PluginMeta {
    id: "user-voice",
    name: "User Voice",
    description: "Voice Channel under Apps says which voice channel a message's author is in, out \
                  of those you can see.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[MessageCommand {
        name: MENU,
        description: "Which voice channel the author is in.",
        icon: None,
    }],
    chat_commands: &[],
    settings: &[],
};

#[derive(Default)]
pub struct UserVoice {
    rooms: VoiceRooms,
    access: ChannelAccess,
    names: Names,
}

fn flags(state: &VoiceState) -> String {
    let set: Vec<&str> = [
        (state.server_mute || state.self_mute, "muted"),
        (state.server_deaf || state.self_deaf, "deafened"),
        (state.streaming, "streaming"),
        (state.video, "camera on"),
    ]
    .into_iter()
    .filter_map(|(on, label)| on.then_some(label))
    .collect();

    if set.is_empty() {
        String::new()
    } else {
        format!(" They are {}.", set.join(", "))
    }
}

fn company(others: usize) -> String {
    match others {
        0 => "nobody else".to_owned(),
        1 => "1 other".to_owned(),
        _ => format!("{others} others"),
    }
}

fn nowhere(user: Snowflake) -> CommandReply {
    CommandReply::text(format!(
        "<@{user}> is in no voice channel vibecord can see."
    ))
}

fn asked(fetch: &Fetched) -> Option<(Snowflake, Snowflake)> {
    let (user, channel) = fetch.fetch.tag.split_once(':')?;

    Some((user.parse().ok()?, channel.parse().ok()?))
}

impl UserVoice {
    fn described(&self, user: Snowflake, state: &VoiceState) -> CommandReply {
        let place = match state.guild {
            Some(guild) => self
                .names
                .guild_name(guild)
                .map(|name| format!(" in {}", markdown::literal(name, SERVER_NAME_CHARS)))
                .unwrap_or_default(),
            None => " in a direct message call".to_owned(),
        };
        let others = self.rooms.members(state.channel).len().saturating_sub(1);

        CommandReply::text(format!(
            "<@{user}> is in <#{}>{place}, with {}.{}",
            state.channel,
            company(others),
            flags(state)
        ))
    }

    fn answer(&self, own: Snowflake, user: Snowflake) -> CommandReply {
        let Some(state) = self.rooms.state_of(user) else {
            return nowhere(user);
        };
        let Some(guild) = state.guild else {
            return self.described(user, state);
        };
        let channel = state.channel;

        match self.access.in_channel(own, channel) {
            Some(access) if access.guild == guild && access.permissions & VIEW_CHANNEL != 0 => {
                self.described(user, state)
            }

            Some(_) => nowhere(user),
            None => CommandReply::fetching(vec![
                Fetch::discord(Method::GET, format!("/channels/{channel}"))
                    .tagged(format!("{user}:{channel}")),
            ]),
        }
    }
}

impl Plugin for UserVoice {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        voice_rooms::WATCHED.contains(&name)
            || ChannelAccess::wants(name)
            || message_notice::NAME_EVENTS.contains(&name)
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        self.rooms.observe(event);
        self.names.observe(event);

        if let Some(own) = context.session.user_id {
            let data: &Value = &event.data;

            self.access.observe(own, &event.name, data);
        }

        DispatchFlow::Forward
    }

    fn on_message_command(
        &mut self,
        context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        let Some(author) = target::author_of(invocation) else {
            return CommandReply::text(target::UNAVAILABLE);
        };
        let Some(own) = context.session.user_id else {
            return CommandReply::text("vibecord does not know your account yet.");
        };

        self.answer(own, author)
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        _invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let Some((outcome, (user, channel))) = fetched
            .first()
            .and_then(|outcome| Some((outcome, asked(outcome)?)))
        else {
            return CommandReply::text(LOST);
        };

        let state = self
            .rooms
            .state_of(user)
            .filter(|state| state.channel == channel);

        match state {
            Some(state) if outcome.success().is_some() => self.described(user, state),
            _ => nowhere(user),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::{FetchError, FetchTarget, Session};

    use super::*;
    use crate::testing::{context, fetched};

    fn session() -> Session {
        Session {
            user_id: Some(Snowflake(1)),
            ..Session::default()
        }
    }

    fn event(plugin: &mut UserVoice, name: &str, data: Value) {
        assert!(plugin.wants_dispatch(name));

        plugin.on_dispatch(context(&session()), &mut Dispatch::new(name, None, data));
    }

    fn voice(plugin: &mut UserVoice, user: &str, channel: Option<&str>, extra: Value) {
        let mut data = json!({ "user_id": user, "guild_id": "7", "channel_id": channel });

        if let (Some(data), Value::Object(extra)) = (data.as_object_mut(), extra) {
            data.extend(extra);
        }

        event(plugin, "VOICE_STATE_UPDATE", data);
    }

    fn plugin() -> UserVoice {
        let mut plugin = UserVoice::default();
        let hidden =
            json!([{ "id": "7", "type": 0, "allow": "0", "deny": VIEW_CHANNEL.to_string() }]);

        event(
            &mut plugin,
            "READY",
            json!({ "guilds": [{
                "id": "7",
                "owner_id": "99",
                "properties": { "name": "The *Den*" },
                "roles": [{ "id": "7", "permissions": VIEW_CHANNEL.to_string() }],
                "members": [{ "user_id": "1", "roles": [] }],
                "channels": [
                    { "id": "200", "type": 2, "permission_overwrites": [] },
                    { "id": "300", "type": 2, "permission_overwrites": hidden },
                ],
            }] }),
        );

        plugin
    }

    fn reply(plugin: &mut UserVoice, author: &str) -> CommandReply {
        let message = json!({ "author": { "id": author } });
        let invocation = MessageInvocation {
            command: MENU,
            message_id: Snowflake(9),
            channel_id: Snowflake(5),
            guild_id: None,
            message: Some(&message),
        };

        plugin.on_message_command(context(&session()), &invocation)
    }

    fn ask(plugin: &mut UserVoice, author: &str) -> String {
        let reply = reply(plugin, author);

        assert!(reply.fetches.is_empty());
        reply.content
    }

    fn asked_about(plugin: &mut UserVoice, author: &str) -> Fetch {
        let mut fetches = reply(plugin, author).fetches;

        assert_eq!(fetches.len(), 1);
        fetches.remove(0)
    }

    fn answered(plugin: &mut UserVoice, answer: Fetched) -> String {
        let invocation = MessageInvocation {
            command: MENU,
            message_id: Snowflake(9),
            channel_id: Snowflake(5),
            guild_id: None,
            message: None,
        };

        plugin
            .on_fetched(
                context(&session()),
                Invocation::Message(invocation),
                &[answer],
            )
            .content
    }

    fn partial() -> UserVoice {
        let mut plugin = UserVoice::default();

        event(
            &mut plugin,
            "READY",
            json!({ "guilds": [{ "id": "7", "data_mode": "partial" }] }),
        );
        voice(&mut plugin, "2", Some("200"), json!({}));

        plugin
    }

    const NOWHERE: &str = "<@2> is in no voice channel vibecord can see.";

    #[test]
    fn it_names_the_channel_the_server_and_the_company() {
        let mut plugin = plugin();

        voice(&mut plugin, "2", Some("200"), json!({}));

        assert_eq!(
            ask(&mut plugin, "2"),
            "<@2> is in <#200> in The \\*Den\\*, with nobody else."
        );

        voice(&mut plugin, "3", Some("200"), json!({}));

        assert!(ask(&mut plugin, "2").ends_with("with 1 other."));

        voice(&mut plugin, "4", Some("200"), json!({}));

        assert!(ask(&mut plugin, "2").ends_with("with 2 others."));
    }

    #[test]
    fn mute_deafen_stream_and_camera_are_told() {
        let mut plugin = plugin();

        voice(
            &mut plugin,
            "2",
            Some("200"),
            json!({ "self_mute": true, "deaf": true, "self_stream": true, "self_video": true }),
        );

        assert!(ask(&mut plugin, "2").ends_with("They are muted, deafened, streaming, camera on."));
    }

    #[test]
    fn hidden_and_absent_read_the_same() {
        let mut plugin = plugin();

        assert_eq!(ask(&mut plugin, "2"), NOWHERE);

        voice(&mut plugin, "2", Some("300"), json!({}));

        assert_eq!(ask(&mut plugin, "2"), NOWHERE);

        voice(&mut plugin, "2", Some("200"), json!({}));
        voice(&mut plugin, "2", None, json!({}));

        assert_eq!(ask(&mut plugin, "2"), NOWHERE);
    }

    #[test]
    fn an_unknown_channel_is_asked_of_discord_and_named_only_on_success() {
        let mut plugin = partial();

        let fetch = asked_about(&mut plugin, "2");

        assert_eq!(
            fetch.target,
            FetchTarget::Discord {
                route: "/channels/200".into()
            }
        );
        assert_eq!(
            answered(&mut plugin, fetched(fetch, 200)),
            "<@2> is in <#200>, with nobody else."
        );

        for status in [403, 404] {
            let fetch = asked_about(&mut plugin, "2");

            assert_eq!(answered(&mut plugin, fetched(fetch, status)), NOWHERE);
        }

        let unanswered = Fetched {
            fetch: asked_about(&mut plugin, "2"),
            result: Err(FetchError::Connect {
                host: "discord.com".into(),
            }),
        };

        assert_eq!(answered(&mut plugin, unanswered), NOWHERE);
    }

    #[test]
    fn an_author_who_moved_meanwhile_is_not_named_where_they_went() {
        let mut plugin = partial();

        let fetch = asked_about(&mut plugin, "2");

        voice(&mut plugin, "2", Some("300"), json!({}));

        assert_eq!(answered(&mut plugin, fetched(fetch, 200)), NOWHERE);
    }

    #[test]
    fn a_partial_ready_after_a_reconnect_forgets_what_it_saw() {
        let mut plugin = plugin();

        event(
            &mut plugin,
            "READY",
            json!({ "guilds": [{ "id": "7", "data_mode": "partial" }] }),
        );
        voice(&mut plugin, "2", Some("300"), json!({}));

        let fetch = asked_about(&mut plugin, "2");

        assert_eq!(answered(&mut plugin, fetched(fetch, 403)), NOWHERE);
    }

    #[test]
    fn a_direct_message_call_has_no_server() {
        let mut plugin = plugin();

        event(
            &mut plugin,
            "CALL_CREATE",
            json!({ "channel_id": "400", "voice_states": [{ "user_id": "2" }] }),
        );

        assert_eq!(
            ask(&mut plugin, "2"),
            "<@2> is in <#400> in a direct message call, with nobody else."
        );
    }

    #[test]
    fn a_message_that_is_gone_is_said_to_be() {
        let mut plugin = plugin();
        let invocation = MessageInvocation {
            command: MENU,
            message_id: Snowflake(9),
            channel_id: Snowflake(5),
            guild_id: None,
            message: None,
        };

        let answer = plugin.on_message_command(context(&session()), &invocation);

        assert_eq!(answer.content, target::UNAVAILABLE);
    }
}
