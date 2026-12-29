use http::Method;
use serde_json::{Value, json};
use vibecord_control::known::member_counts;
use vibecord_plugin_api::{
    ControlRefusal, Dispatch, DispatchFlow, HookContext, Options, Plugin, PluginMeta,
    PluginSettings, RequestHead, RestResponse, SettingSpec, Snowflake,
};

use crate::bounded::Bounded;

const READY: &str = "READY";
const GUILD_CREATE: &str = "GUILD_CREATE";
const GUILD_DELETE: &str = "GUILD_DELETE";
const GUILD_MEMBER_LIST_UPDATE: &str = "GUILD_MEMBER_LIST_UPDATE";
const GUILD_MEMBER_ADD: &str = "GUILD_MEMBER_ADD";
const GUILD_MEMBER_REMOVE: &str = "GUILD_MEMBER_REMOVE";
const WATCHED_EVENTS: [&str; 6] = [
    READY,
    GUILD_CREATE,
    GUILD_DELETE,
    GUILD_MEMBER_LIST_UPDATE,
    GUILD_MEMBER_ADD,
    GUILD_MEMBER_REMOVE,
];
const SHOW: &str = "show";
const SHOW_OPTIONS: Options = &[("online", "Online members"), ("total", "Total members")];
const SHOW_ONLINE: u8 = 1 << 0;
const SHOW_TOTAL: u8 = 1 << 1;
const MAX_GUILDS: usize = 512;

static META: PluginMeta = PluginMeta {
    id: member_counts::ID,
    name: "Member Counts",
    description: "Shows a server's online and total member counts at the top of its member list. \
                  Works through the in-client layer (the member-counts hook).",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[SettingSpec::list(
        SHOW,
        "Which counts to show at the top of the member list.",
        &["online", "total"],
        SHOW_OPTIONS,
    )],
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Counts {
    online: Option<u64>,
    total: Option<u64>,
    from_list: bool,
}

pub struct MemberCounts {
    guilds: Bounded<Snowflake, Counts>,
    show: u8,
}

impl Default for MemberCounts {
    fn default() -> Self {
        Self {
            guilds: Bounded::new(MAX_GUILDS),
            show: SHOW_ONLINE | SHOW_TOTAL,
        }
    }
}

fn number(value: &Value, key: &str) -> Option<u64> {
    value.get(key).and_then(Value::as_u64)
}

fn guild_member_count(guild: &Value) -> Option<u64> {
    number(guild, "member_count").or_else(|| {
        guild
            .get("properties")
            .and_then(|props| number(props, "member_count"))
    })
}

fn route_guild(head: &RequestHead) -> Option<Snowflake> {
    head.route_segments()?.get(1)?.parse().ok()
}

fn wants_counts_response(head: &RequestHead) -> bool {
    head.matches(&Method::GET, &["guilds", "*"])
        || head.matches(&Method::GET, &["guilds", "*", "preview"])
        || head.matches(&Method::GET, &["users", "@me", "guilds"])
        || head.matches(&Method::GET, &["invites", "*"])
}

impl MemberCounts {
    fn entry(&mut self, guild: Snowflake) -> &mut Counts {
        if !self.guilds.contains(&guild) {
            self.guilds.insert(guild, Counts::default());
        }

        self.guilds
            .get_mut(&guild)
            .expect("inserted guild entry must exist")
    }

    fn learn_guild_object(&mut self, guild: &Value, fallback_id: Option<Snowflake>) {
        let Some(id) = Snowflake::field(guild, "id").or(fallback_id) else {
            return;
        };

        let member_count = guild_member_count(guild);
        let approx_total = number(guild, "approximate_member_count");
        let approx_online = number(guild, "approximate_presence_count");

        if member_count.is_none() && approx_total.is_none() && approx_online.is_none() {
            return;
        }

        let entry = self.entry(id);

        if !entry.from_list {
            if let Some(total) = member_count.or(approx_total) {
                entry.total = Some(total);
            }

            if let Some(online) = approx_online {
                entry.online = Some(online);
            }
        } else if entry.online.is_none()
            && let Some(online) = approx_online
        {
            entry.online = Some(online);
        }
    }

    fn learn_member_list_update(&mut self, data: &Value) {
        let Some(id) = Snowflake::field(data, "guild_id") else {
            return;
        };

        let online = number(data, "online_count");
        let total = number(data, "member_count");

        if online.is_none() && total.is_none() {
            return;
        }

        let entry = self.entry(id);

        if let Some(online) = online {
            entry.online = Some(online);
        }

        if let Some(total) = total {
            entry.total = Some(total);
            entry.from_list = true;
        }
    }

    fn adjust_total(&mut self, data: &Value, added: bool) {
        let Some(id) = Snowflake::field(data, "guild_id") else {
            return;
        };
        let Some(entry) = self.guilds.get_mut(&id) else {
            return;
        };

        if entry.from_list {
            return;
        }

        if let Some(total) = entry.total.as_mut() {
            *total = if added {
                total.saturating_add(1)
            } else {
                total.saturating_sub(1)
            };
        }
    }

    fn learn_invite(&mut self, body: &Value) {
        let Some(id) = body
            .get("guild")
            .and_then(|guild| Snowflake::field(guild, "id"))
        else {
            return;
        };

        let approx_total = number(body, "approximate_member_count");
        let approx_online = number(body, "approximate_presence_count");

        if approx_total.is_none() && approx_online.is_none() {
            return;
        }

        let entry = self.entry(id);

        if !entry.from_list {
            if let Some(total) = approx_total {
                entry.total = Some(total);
            }

            if let Some(online) = approx_online {
                entry.online = Some(online);
            }
        } else if entry.online.is_none()
            && let Some(online) = approx_online
        {
            entry.online = Some(online);
        }
    }

    fn answer_for(&self, guild: Snowflake) -> Value {
        if self.show == 0 {
            return Value::Null;
        }

        let Some(counts) = self.guilds.get(&guild) else {
            return Value::Null;
        };

        let online = (self.show & SHOW_ONLINE != 0)
            .then_some(counts.online)
            .flatten();
        let total = (self.show & SHOW_TOTAL != 0)
            .then_some(counts.total)
            .flatten();

        if online.is_none() && total.is_none() {
            return Value::Null;
        }

        json!({
            "online": online,
            "total": total,
        })
    }
}

impl Plugin for MemberCounts {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.show = SHOW_OPTIONS
            .iter()
            .enumerate()
            .filter(|(_, (value, _))| settings.contains(SHOW, value))
            .fold(0, |show, (index, _)| show | (1 << index));
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        WATCHED_EVENTS.contains(&name)
    }

    fn on_dispatch(&mut self, _context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        match event.name.as_str() {
            READY => {
                self.guilds.clear();

                if let Some(guilds) = event.data.get("guilds").and_then(Value::as_array) {
                    for guild in guilds {
                        self.learn_guild_object(guild, None);
                    }
                }
            }

            GUILD_CREATE => self.learn_guild_object(&event.data, None),

            GUILD_DELETE => {
                if event.data.get("unavailable").and_then(Value::as_bool) != Some(true)
                    && let Some(id) = Snowflake::field(&event.data, "id")
                {
                    self.guilds.remove(&id);
                }
            }

            GUILD_MEMBER_LIST_UPDATE => self.learn_member_list_update(&event.data),
            GUILD_MEMBER_ADD => self.adjust_total(&event.data, true),
            GUILD_MEMBER_REMOVE => self.adjust_total(&event.data, false),
            _ => {}
        }

        DispatchFlow::Forward
    }

    fn wants_response(&self, head: &RequestHead) -> bool {
        wants_counts_response(head)
    }

    fn on_response(
        &mut self,
        _context: HookContext<'_>,
        head: &RequestHead,
        response: &mut RestResponse,
    ) {
        if !(200..300).contains(&response.status) {
            return;
        }

        let Some(body) = response.body.as_ref() else {
            return;
        };

        if head.matches(&Method::GET, &["users", "@me", "guilds"]) {
            if let Some(guilds) = body.as_array() {
                for guild in guilds {
                    self.learn_guild_object(guild, None);
                }
            }
        } else if head.matches(&Method::GET, &["invites", "*"]) {
            self.learn_invite(body);
        } else {
            self.learn_guild_object(body, route_guild(head));
        }
    }

    fn on_control(
        &mut self,
        context: HookContext<'_>,
        name: &str,
        _input: &Value,
    ) -> Result<Value, ControlRefusal> {
        let mut words = name.split_whitespace();

        if words.next() != Some(member_counts::COUNTS) {
            return Err(ControlRefusal::UnknownControl);
        }

        let Some(id) = words.next().and_then(|word| word.parse::<Snowflake>().ok()) else {
            return Ok(Value::Null);
        };

        if self.guilds.contains(&id) {
            return Ok(self.answer_for(id));
        }

        let Some(guild) = context.session.guild_of_channel(id) else {
            return Ok(Value::Null);
        };

        Ok(self.answer_for(guild))
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{configured, head, reconfigure};

    fn dispatch(plugin: &mut MemberCounts, name: &str, data: Value) {
        let session = Session::default();
        let mut event = Dispatch::new(name, None, data);

        plugin.on_dispatch(HookContext::new(&session), &mut event);
    }

    fn ask(plugin: &mut MemberCounts, session: &Session, question: &str) -> Value {
        plugin
            .on_control(HookContext::new(session), question, &Value::Null)
            .unwrap()
    }

    fn respond(plugin: &mut MemberCounts, route: &str, status: u16, body: Value) {
        let session = Session::default();
        let (path, query) = route
            .split_once('?')
            .map_or((route, None), |(path, query)| {
                (path, Some(query.to_owned()))
            });

        let head = RequestHead {
            query,
            ..head(Method::GET, path)
        };
        let mut response = RestResponse {
            status,
            body: Some(body),
        };

        assert!(plugin.wants_response(&head));

        plugin.on_response(HookContext::new(&session), &head, &mut response);
    }

    #[test]
    fn learns_counts_from_ready_guild_create_and_list_updates() {
        let session = Session::default();
        let mut plugin = MemberCounts::default();

        dispatch(
            &mut plugin,
            READY,
            json!({ "guilds": [
                { "id": "10", "member_count": 200 },
                { "id": "11", "properties": { "member_count": 50 } },
            ] }),
        );

        assert_eq!(
            ask(&mut plugin, &session, "counts 10"),
            json!({ "online": null, "total": 200 })
        );
        assert_eq!(
            ask(&mut plugin, &session, "counts 11"),
            json!({ "online": null, "total": 50 })
        );

        dispatch(
            &mut plugin,
            GUILD_MEMBER_LIST_UPDATE,
            json!({ "guild_id": "10", "online_count": 42, "member_count": 205 }),
        );

        assert_eq!(
            ask(&mut plugin, &session, "counts 10"),
            json!({ "online": 42, "total": 205 })
        );

        dispatch(
            &mut plugin,
            GUILD_CREATE,
            json!({ "id": "12", "member_count": 900 }),
        );

        assert_eq!(
            ask(&mut plugin, &session, "counts 12"),
            json!({ "online": null, "total": 900 })
        );
    }

    #[test]
    fn joins_and_leaves_adjust_total_only_before_list_updates() {
        let session = Session::default();
        let mut plugin = MemberCounts::default();

        dispatch(
            &mut plugin,
            GUILD_CREATE,
            json!({ "id": "10", "member_count": 100 }),
        );
        dispatch(&mut plugin, GUILD_MEMBER_ADD, json!({ "guild_id": "10" }));
        dispatch(&mut plugin, GUILD_MEMBER_ADD, json!({ "guild_id": "10" }));
        dispatch(
            &mut plugin,
            GUILD_MEMBER_REMOVE,
            json!({ "guild_id": "10" }),
        );

        assert_eq!(
            ask(&mut plugin, &session, "counts 10"),
            json!({ "online": null, "total": 101 })
        );

        dispatch(
            &mut plugin,
            GUILD_MEMBER_LIST_UPDATE,
            json!({ "guild_id": "10", "online_count": 12, "member_count": 105 }),
        );
        dispatch(&mut plugin, GUILD_MEMBER_ADD, json!({ "guild_id": "10" }));
        dispatch(
            &mut plugin,
            GUILD_MEMBER_REMOVE,
            json!({ "guild_id": "10" }),
        );

        assert_eq!(
            ask(&mut plugin, &session, "counts 10"),
            json!({ "online": 12, "total": 105 })
        );
    }

    #[test]
    fn reads_approximate_counts_from_guild_and_invite_responses() {
        let session = Session::default();
        let mut plugin = MemberCounts::default();

        respond(
            &mut plugin,
            "/api/v9/guilds/20?with_counts=true",
            200,
            json!({ "id": "20", "approximate_member_count": 5432, "approximate_presence_count": 128 }),
        );
        respond(
            &mut plugin,
            "/api/v9/users/@me/guilds?with_counts=true",
            200,
            json!([{ "id": "21", "approximate_member_count": 80, "approximate_presence_count": 15 }]),
        );
        respond(
            &mut plugin,
            "/api/v9/invites/abc?with_counts=true",
            200,
            json!({ "guild": { "id": "22" }, "approximate_member_count": 300, "approximate_presence_count": 50 }),
        );

        assert_eq!(
            ask(&mut plugin, &session, "counts 20"),
            json!({ "online": 128, "total": 5432 })
        );
        assert_eq!(
            ask(&mut plugin, &session, "counts 21"),
            json!({ "online": 15, "total": 80 })
        );
        assert_eq!(
            ask(&mut plugin, &session, "counts 22"),
            json!({ "online": 50, "total": 300 })
        );
    }

    #[test]
    fn list_setting_filters_shown_counts_and_dms_return_null() {
        let mut session = Session::default();

        session.observe(&Dispatch::new(
            READY,
            None,
            json!({ "guilds": [{ "id": "10", "channels": [{ "id": "100" }] }] }),
        ));

        let mut plugin = configured(MemberCounts::default(), json!({ "show": ["online"] }));

        dispatch(
            &mut plugin,
            GUILD_MEMBER_LIST_UPDATE,
            json!({ "guild_id": "10", "online_count": 12, "member_count": 50 }),
        );

        assert_eq!(
            ask(&mut plugin, &session, "counts 10"),
            json!({ "online": 12, "total": null })
        );
        assert_eq!(
            ask(&mut plugin, &session, "counts 100"),
            json!({ "online": 12, "total": null })
        );
        assert_eq!(ask(&mut plugin, &session, "counts 999"), Value::Null);
        assert_eq!(ask(&mut plugin, &session, "counts"), Value::Null);

        reconfigure(&mut plugin, json!({ "show": ["total"] }));

        assert_eq!(
            ask(&mut plugin, &session, "counts 10"),
            json!({ "online": null, "total": 50 })
        );

        reconfigure(&mut plugin, json!({ "show": [] }));

        assert_eq!(ask(&mut plugin, &session, "counts 10"), Value::Null);
        assert_eq!(
            plugin.on_control(HookContext::new(&session), "other", &Value::Null),
            Err(ControlRefusal::UnknownControl)
        );
    }

    #[test]
    fn ready_clears_state_guild_delete_forgets_and_storage_is_bounded() {
        let session = Session::default();
        let mut plugin = MemberCounts::default();

        for id in 1..=(MAX_GUILDS as u64 + 5) {
            dispatch(
                &mut plugin,
                GUILD_CREATE,
                json!({ "id": id.to_string(), "member_count": id }),
            );
        }

        assert_eq!(ask(&mut plugin, &session, "counts 1"), Value::Null);
        assert_eq!(
            ask(&mut plugin, &session, &format!("counts {}", MAX_GUILDS + 5)),
            json!({ "online": null, "total": MAX_GUILDS + 5 })
        );

        dispatch(
            &mut plugin,
            GUILD_DELETE,
            json!({ "id": (MAX_GUILDS + 5).to_string(), "unavailable": true }),
        );

        assert_ne!(
            ask(&mut plugin, &session, &format!("counts {}", MAX_GUILDS + 5)),
            Value::Null
        );

        dispatch(
            &mut plugin,
            GUILD_DELETE,
            json!({ "id": (MAX_GUILDS + 5).to_string() }),
        );

        assert_eq!(
            ask(&mut plugin, &session, &format!("counts {}", MAX_GUILDS + 5)),
            Value::Null
        );

        dispatch(&mut plugin, READY, json!({}));

        assert_eq!(
            ask(&mut plugin, &session, &format!("counts {}", MAX_GUILDS + 4)),
            Value::Null
        );
    }

    #[test]
    fn ignores_malformed_numbers_and_non_success_responses() {
        let session = Session::default();
        let mut plugin = MemberCounts::default();

        dispatch(
            &mut plugin,
            GUILD_MEMBER_LIST_UPDATE,
            json!({ "guild_id": "10", "online_count": -1, "member_count": "fifty" }),
        );
        respond(
            &mut plugin,
            "/api/v9/guilds/10?with_counts=true",
            403,
            json!({ "id": "10", "approximate_member_count": 50 }),
        );

        assert_eq!(ask(&mut plugin, &session, "counts 10"), Value::Null);
        assert!(!plugin.wants_response(&head(Method::GET, "/api/v9/channels/1/messages")));
    }
}
