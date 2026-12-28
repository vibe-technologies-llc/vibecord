use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, HookContext, Plugin, PluginMeta, PluginSettings, SettingSpec, Snowflake,
};

use crate::{
    permissions::{MANAGE_CHANNELS, Member, channel_permissions, server_permissions},
    terms,
};

const SKIP_SERVERS: &str = "skip_servers";
const WATCHED: &[&str] = &[
    "READY",
    "GUILD_CREATE",
    "GUILD_UPDATE",
    "GUILD_ROLE_CREATE",
    "GUILD_ROLE_UPDATE",
    "GUILD_ROLE_DELETE",
    "GUILD_MEMBER_UPDATE",
    "CHANNEL_CREATE",
    "CHANNEL_UPDATE",
];

static META: PluginMeta = PluginMeta {
    id: "clean-channel-names",
    name: "Clean Channel Names",
    description: "Shows channel names without emojis and decoration. Channels you can manage keep their names, and names Discord already cached change after a resync.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[SettingSpec::text(
        SKIP_SERVERS,
        "Ids of servers to leave alone, separated by commas.",
        "",
    )],
};

#[derive(Default)]
struct Guild {
    info: Value,
    own_roles: Option<Vec<Snowflake>>,
}

#[derive(Default)]
pub struct CleanChannelNames {
    skip: HashSet<Snowflake>,
    guilds: HashMap<Snowflake, Guild>,
}

fn is_emoji(c: char) -> bool {
    matches!(c,
        '\u{1F000}'..='\u{1FAFF}'
        | '\u{2190}'..='\u{21FF}'
        | '\u{2300}'..='\u{23FF}'
        | '\u{2460}'..='\u{24FF}'
        | '\u{2600}'..='\u{27BF}'
        | '\u{2B00}'..='\u{2BFF}'
        | '\u{FE00}'..='\u{FE0F}'
        | '\u{E0020}'..='\u{E007F}'
        | '\u{200D}'
        | '\u{20E3}')
}

fn is_decoration(c: char) -> bool {
    is_emoji(c)
        || matches!(
            c,
            '\u{2500}'
                ..='\u{25FF}'
                    | '|'
                    | '¦'
                    | '‖'
                    | '丨'
                    | '︱'
                    | '︳'
                    | '｜'
                    | '￨'
                    | '•'
                    | '‣'
                    | '·'
                    | '∙'
                    | '・'
                    | '【'
                    | '】'
                    | '〖'
                    | '〗'
        )
}

fn is_separator(c: char) -> bool {
    c.is_whitespace() || matches!(c, '-' | '_' | '—' | '–' | '~' | '=' | ':')
}

fn joiner(gap: &str) -> &str {
    if !gap.chars().any(is_decoration) {
        gap
    } else if gap.contains(char::is_whitespace) {
        " "
    } else {
        "-"
    }
}

fn cleaned(name: &str) -> Option<String> {
    if !name.chars().any(is_decoration) {
        return None;
    }

    let mut output = String::with_capacity(name.len());
    let mut gap = String::new();

    for current in name.chars() {
        if is_decoration(current) || is_separator(current) {
            gap.push(current);
            continue;
        }

        if !output.is_empty() {
            output.push_str(joiner(&gap));
        }

        gap.clear();
        output.push(current);
    }

    (output.chars().any(char::is_alphanumeric) && output != name).then_some(output)
}

fn items<'a>(object: &'a mut Value, key: &str) -> impl Iterator<Item = &'a mut Value> {
    object
        .get_mut(key)
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
}

fn property<'a>(guild: &'a Value, key: &str) -> Option<&'a Value> {
    guild.get(key).or_else(|| guild.get("properties")?.get(key))
}

fn roles_of(member: &Value) -> Vec<Snowflake> {
    member
        .get("roles")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Snowflake::from_json)
        .collect()
}

fn own_roles<'a>(
    own: Snowflake,
    members: impl IntoIterator<Item = &'a Value>,
) -> Option<Vec<Snowflake>> {
    members
        .into_iter()
        .find(|member| {
            Snowflake::field(member, "user_id").or_else(|| {
                member
                    .get("user")
                    .and_then(|user| Snowflake::field(user, "id"))
            }) == Some(own)
        })
        .map(roles_of)
}

impl CleanChannelNames {
    fn learn_guild(&mut self, own: Option<Snowflake>, guild: &Value, merged: Option<&Value>) {
        let Some(id) = Snowflake::field(guild, "id") else {
            return;
        };
        let known = self.guilds.entry(id).or_default();

        if !known.info.is_object() {
            known.info = json!({});
        }

        for key in ["owner_id", "roles"] {
            if let Some(value) = property(guild, key) {
                known.info[key] = value.clone();
            }
        }

        let members = [guild.get("members"), merged]
            .into_iter()
            .filter_map(|list| list?.as_array())
            .flatten();

        if let Some(roles) = own.and_then(|own| own_roles(own, members)) {
            known.own_roles = Some(roles);
        }
    }

    fn change_role(&mut self, data: &Value, deleted: bool) {
        let Some(guild) =
            Snowflake::field(data, "guild_id").and_then(|id| self.guilds.get_mut(&id))
        else {
            return;
        };
        let Some(role) = Snowflake::field(data, "role_id").or_else(|| {
            data.get("role")
                .and_then(|role| Snowflake::field(role, "id"))
        }) else {
            return;
        };
        let Some(roles) = guild.info.get_mut("roles").and_then(Value::as_array_mut) else {
            return;
        };

        roles.retain(|known| Snowflake::field(known, "id") != Some(role));

        if !deleted && let Some(role) = data.get("role") {
            roles.push(role.clone());
        }
    }

    fn may_manage(&self, own: Snowflake, guild: Snowflake, channel: &Value) -> Option<bool> {
        let known = self.guilds.get(&guild)?;

        if Snowflake::field(&known.info, "owner_id") == Some(own) {
            return Some(true);
        }

        known.info.get("roles")?;

        let member = Member {
            id: own,
            roles: known.own_roles.clone()?,
        };
        let base = server_permissions(&known.info, guild, &member);

        Some(channel_permissions(base, channel, guild, &member) & MANAGE_CHANNELS != 0)
    }

    fn clean(&self, own: Snowflake, guild: Snowflake, channel: &mut Value) {
        if self.skip.contains(&guild) || self.may_manage(own, guild, channel) != Some(false) {
            return;
        }

        if let Some(name) = channel.get_mut("name")
            && let Some(plain) = name.as_str().and_then(cleaned)
        {
            *name = Value::String(plain);
        }
    }

    fn on_guild(&mut self, own: Snowflake, guild: &mut Value, merged: Option<&Value>) {
        self.learn_guild(Some(own), guild, merged);

        let Some(id) = Snowflake::field(guild, "id") else {
            return;
        };

        for channel in items(guild, "channels") {
            self.clean(own, id, channel);
        }

        if let Some(updates) = guild.get_mut("partial_updates") {
            for channel in items(updates, "channels") {
                self.clean(own, id, channel);
            }
        }
    }

    fn on_ready(&mut self, own: Snowflake, data: &mut Value) {
        self.guilds.clear();

        let merged = data.get("merged_members").cloned().unwrap_or_default();

        for (index, guild) in items(data, "guilds").enumerate() {
            self.on_guild(own, guild, merged.get(index));
        }
    }
}

impl Plugin for CleanChannelNames {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.skip = terms::ids(settings.text(SKIP_SERVERS));
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        WATCHED.contains(&name)
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        let Some(own) = context.session.user_id else {
            return DispatchFlow::Forward;
        };
        let data = &mut event.data;

        match event.name.as_str() {
            "READY" => self.on_ready(own, data),
            "GUILD_CREATE" => self.on_guild(own, data, None),
            "GUILD_UPDATE" => self.learn_guild(Some(own), data, None),
            "GUILD_ROLE_CREATE" | "GUILD_ROLE_UPDATE" => self.change_role(data, false),
            "GUILD_ROLE_DELETE" => self.change_role(data, true),

            "GUILD_MEMBER_UPDATE" => {
                let is_self = data
                    .get("user")
                    .and_then(|user| Snowflake::field(user, "id"))
                    == Some(own);

                if is_self
                    && let Some(guild) =
                        Snowflake::field(data, "guild_id").and_then(|id| self.guilds.get_mut(&id))
                {
                    guild.own_roles = Some(roles_of(data));
                }
            }

            _ => {
                if let Some(guild) = Snowflake::field(data, "guild_id") {
                    self.clean(own, guild, data);
                }
            }
        }

        DispatchFlow::Forward
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{configured, context};

    fn session() -> Session {
        Session {
            user_id: Some(Snowflake(1)),
            ..Session::default()
        }
    }

    fn run(plugin: &mut CleanChannelNames, name: &str, data: Value) -> Value {
        let mut event = Dispatch::new(name, Some(1), data);

        plugin.on_dispatch(context(&session()), &mut event);

        event.data
    }

    fn guild(id: &str, owner: &str) -> Value {
        json!({
            "id": id,
            "properties": { "owner_id": owner },
            "roles": [{ "id": id, "permissions": "0" }],
            "channels": [
                { "id": "10", "name": "🎮・general-chat" },
                { "id": "11", "name": "🔧｜mine", "permission_overwrites": [
                    { "id": "1", "type": 1, "allow": "16", "deny": "0" },
                ] },
                { "id": "12", "name": "🔥🔥" },
            ],
        })
    }

    fn name(data: &Value, channel: usize) -> &str {
        data["guilds"][0]["channels"][channel]["name"]
            .as_str()
            .unwrap()
    }

    #[test]
    fn decorations_go_and_what_would_vanish_stays() {
        let cases = [
            ("🎮・general", Some("general")),
            ("┃📢┃news-and-more", Some("news-and-more")),
            ("【🔥】 Voice Lounge 1️⃣", Some("Voice Lounge 1")),
            ("chat•off", Some("chat-off")),
            ("plain_name_", None),
            ("✨✨", None),
        ];

        for (input, expected) in cases {
            assert_eq!(cleaned(input).as_deref(), expected, "{input}");

            if let Some(plain) = expected {
                assert_eq!(cleaned(plain), None);
            }
        }
    }

    #[test]
    fn channels_are_cleaned_unless_you_can_manage_them() {
        let mut plugin = CleanChannelNames::default();
        let ready = json!({
            "guilds": [guild("2", "9")],
            "merged_members": [[{ "user_id": "1", "roles": [] }]],
        });

        let once = run(&mut plugin, "READY", ready);
        let twice = run(&mut plugin, "READY", {
            let mut again = once.clone();

            again["merged_members"] = json!([[{ "user_id": "1", "roles": [] }]]);
            again
        });

        assert_eq!(name(&once, 0), "general-chat");
        assert_eq!(name(&once, 1), "🔧｜mine");
        assert_eq!(name(&once, 2), "🔥🔥");
        assert_eq!(once["guilds"], twice["guilds"]);

        let renamed = json!({ "id": "10", "guild_id": "2", "name": "💬 talk" });

        assert_eq!(
            run(&mut plugin, "CHANNEL_UPDATE", renamed.clone())["name"],
            "talk"
        );

        run(
            &mut plugin,
            "GUILD_ROLE_UPDATE",
            json!({ "guild_id": "2", "role": { "id": "2", "permissions": "16" } }),
        );

        assert_eq!(run(&mut plugin, "CHANNEL_UPDATE", renamed.clone()), renamed);
    }

    #[test]
    fn owned_skipped_and_unknown_servers_are_left_alone() {
        let mut plugin = configured(CleanChannelNames::default(), json!({ "skip_servers": "3" }));
        let channel = json!({ "guild_id": "4", "name": "🎮 games" });

        let owned = run(&mut plugin, "GUILD_CREATE", guild("2", "1"));
        let mut skipped = guild("3", "9");

        skipped["members"] = json!([{ "user": { "id": "1" }, "roles": [] }]);

        let skipped_after = run(&mut plugin, "GUILD_CREATE", skipped.clone());

        assert_eq!(owned, guild("2", "1"));
        assert_eq!(skipped_after, skipped);
        assert_eq!(run(&mut plugin, "CHANNEL_CREATE", channel.clone()), channel);
        assert_eq!(
            run(&mut plugin, "READY", json!({ "guilds": 5 })),
            json!({ "guilds": 5 })
        );
    }
}
