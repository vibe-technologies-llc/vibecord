use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
};

use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, ChatOption, ChatOptionKind, CommandReply, Dispatch, DispatchFlow,
    Effect, Fetch, Fetched, HookContext, Invocation, Notice, Plugin, PluginMeta, PluginSettings,
    SettingKind, SettingSpec, Timestamp, TimestampStyle,
};

use crate::background;

const SESSIONS: &str = "sessions";
const SESSION_NAME: &str = "session-name";
const SESSION: &str = "session";
const NAME: &str = "name";
const SESSIONS_ROUTE: &str = "/auth/sessions";
const SESSIONS_TAG: &str = "sessions";
const SAVED_VERSION: u64 = 1;
const SHORT_ID: usize = 8;
const MAX_NOTICES: usize = 3;
const MAX_NAME_CHARS: usize = 64;

static META: PluginMeta = PluginMeta {
    id: "better-sessions",
    name: "Better Sessions",
    description: "Adds /sessions, which lists where your account is logged in, and /session-name to name them; tells you at startup about logins that are new since the last check.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[
        ChatCommand {
            name: SESSIONS,
            description: "List the devices your account is logged in on",
            options: &[],
        },
        ChatCommand {
            name: SESSION_NAME,
            description: "Name one of your sessions, or clear its name",
            options: &[
                ChatOption {
                    name: SESSION,
                    description: "The start of the session's id, as /sessions shows it",
                    kind: ChatOptionKind::Text,
                    required: true,
                },
                ChatOption {
                    name: NAME,
                    description: "Its name; leave it out to clear it",
                    kind: ChatOptionKind::Text,
                    required: false,
                },
            ],
        },
    ],
    settings: &[SettingSpec {
        key: "notify_new",
        description: "Check for new logins at startup and tell you about them.",
        kind: SettingKind::Bool { default: true },
    }],
};

#[derive(Default)]
pub struct BetterSessions {
    notify_new: bool,
    known: Option<BTreeSet<String>>,
    names: BTreeMap<String, String>,
    effects: Vec<Effect>,
}

struct Login {
    id: String,
    platform: String,
    last_used: Option<Timestamp>,
}

fn text<'a>(object: &'a Value, key: &str) -> Option<&'a str> {
    object.get(key)?.as_str().filter(|value| !value.is_empty())
}

fn logins(answer: &Value) -> Vec<Login> {
    let mut logins: Vec<Login> = answer
        .get("user_sessions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|session| {
            let info = session.get("client_info").unwrap_or(&Value::Null);
            let mut parts = Vec::new();

            match (text(info, "platform"), text(info, "os")) {
                (Some(platform), Some(os)) => parts.push(format!("{platform} on {os}")),
                (Some(only), None) | (None, Some(only)) => parts.push(only.to_owned()),
                (None, None) => parts.push("an unknown client".to_owned()),
            }

            if let Some(location) = text(info, "location") {
                parts.push(format!("from {location}"));
            }

            Some(Login {
                id: text(session, "id_hash")?.to_owned(),
                platform: parts.join(" "),
                last_used: text(session, "approx_last_used_time")
                    .and_then(Timestamp::parse_iso8601),
            })
        })
        .collect();

    logins.sort_by_key(|login| Reverse(login.last_used));
    logins
}

fn short(id: &str) -> &str {
    id.get(..SHORT_ID).unwrap_or(id)
}

fn fetch_sessions() -> Fetch {
    Fetch::discord(Method::GET, SESSIONS_ROUTE).tagged(SESSIONS_TAG)
}

fn answer_of(fetched: &[Fetched]) -> Option<Value> {
    Fetched::tagged(fetched, SESSIONS_TAG)?
        .response()
        .filter(|response| response.is_success())?
        .json()
}

impl BetterSessions {
    fn save(&mut self) {
        self.effects.push(Effect::Save(json!({
            "version": SAVED_VERSION,
            "known": self.known.iter().flatten().collect::<Vec<_>>(),
            "names": self.names,
        })));
    }

    fn label(&self, login: &Login) -> String {
        match self.names.get(&login.id) {
            Some(name) => format!("**{name}** ({})", login.platform),
            None => login.platform.clone(),
        }
    }

    fn remember(&mut self, logins: &[Login]) -> Vec<String> {
        let current: BTreeSet<String> = logins.iter().map(|login| login.id.clone()).collect();
        let new = match &self.known {
            Some(known) => current.difference(known).cloned().collect(),
            None => Vec::new(),
        };

        self.names.retain(|id, _| current.contains(id));
        self.known = Some(current);
        self.save();

        new
    }

    fn listing(&mut self, answer: &Value) -> String {
        let logins = logins(answer);
        let new = self.remember(&logins);

        if logins.is_empty() {
            return "Discord listed no sessions.".to_owned();
        }

        let mut lines = vec![format!("**{} sessions**", logins.len())];

        for login in &logins {
            let used = login.last_used.map_or_else(
                || "never used".to_owned(),
                |used| format!("used {}", used.markdown(TimestampStyle::Relative)),
            );
            let fresh = if new.contains(&login.id) {
                " · new"
            } else {
                ""
            };

            lines.push(format!(
                "`{}` {} · {used}{fresh}",
                short(&login.id),
                self.label(login)
            ));
        }

        lines.join("\n")
    }

    fn rename(&mut self, invocation: &ChatInvocation<'_>) -> String {
        let Some(known) = &self.known else {
            return "Run /sessions first, so vibecord knows your sessions.".to_owned();
        };
        let wanted = invocation.text(SESSION).unwrap_or_default().trim();

        let matching: Vec<&String> = known
            .iter()
            .filter(|id| !wanted.is_empty() && id.starts_with(wanted))
            .collect();

        let id = match matching.as_slice() {
            [id] => (*id).clone(),
            [] => return format!("No session starts with `{wanted}`; /sessions lists them."),
            _ => return format!("More than one session starts with `{wanted}`; give more of it."),
        };
        let name: String = invocation
            .text(NAME)
            .unwrap_or_default()
            .trim()
            .chars()
            .take(MAX_NAME_CHARS)
            .collect();

        let answer = if name.is_empty() {
            self.names.remove(&id);
            format!("Cleared the name of `{}`.", short(&id))
        } else {
            let answer = format!("Named `{}` **{name}**.", short(&id));

            self.names.insert(id, name);
            answer
        };

        self.save();
        answer
    }
}

impl Plugin for BetterSessions {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.notify_new = settings.bool("notify_new");
    }

    fn restore(&mut self, saved: &Value) {
        if saved.get("version").and_then(Value::as_u64) != Some(SAVED_VERSION) {
            return;
        }

        self.known = saved.get("known").and_then(Value::as_array).map(|known| {
            known
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        });
        self.names = saved
            .get("names")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter_map(|(id, name)| Some((id.clone(), name.as_str()?.to_owned())))
            .collect();
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        self.notify_new && name == "READY"
    }

    fn on_dispatch(&mut self, _context: HookContext<'_>, _event: &mut Dispatch) -> DispatchFlow {
        background::queue(&mut self.effects, vec![fetch_sessions()]);

        DispatchFlow::Forward
    }

    fn on_background_fetched(
        &mut self,
        _context: HookContext<'_>,
        fetched: &[Fetched],
    ) -> Vec<Dispatch> {
        let Some(answer) = answer_of(fetched) else {
            return Vec::new();
        };

        let logins = logins(&answer);
        let new = self.remember(&logins);

        let described: Vec<String> = logins
            .iter()
            .filter(|login| new.contains(&login.id))
            .map(|login| login.platform.clone())
            .collect();

        for platform in described.iter().take(MAX_NOTICES) {
            self.effects.push(Effect::Notify(Notice::new(
                "New login on your Discord account",
                format!("{platform}. Run /sessions to see every session."),
            )));
        }

        if described.len() > MAX_NOTICES {
            self.effects.push(Effect::Notify(Notice::new(
                "New logins on your Discord account",
                format!("{} more; run /sessions.", described.len() - MAX_NOTICES),
            )));
        }

        Vec::new()
    }

    fn on_chat_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        match invocation.command {
            SESSION_NAME => CommandReply::text(self.rename(invocation)),
            _ => CommandReply::fetching(vec![fetch_sessions()]),
        }
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        _invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        match answer_of(fetched) {
            Some(answer) => CommandReply::text(self.listing(&answer)),
            None => CommandReply::text("Discord did not list your sessions."),
        }
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{FetchResponse, Session, Snowflake};

    use super::*;
    use crate::testing::{configured, context};

    fn sessions(ids: &[&str]) -> Value {
        json!({
            "user_sessions": ids.iter().enumerate().map(|(index, id)| json!({
                "id_hash": id,
                "approx_last_used_time": format!("2025-12-0{}T10:00:00+00:00", index + 1),
                "client_info": { "os": "Linux", "platform": "Discord Client", "location": "Prague, Czechia" },
            })).collect::<Vec<_>>(),
        })
    }

    fn answered(body: &Value) -> Vec<Fetched> {
        vec![Fetched {
            fetch: fetch_sessions(),
            result: Ok(FetchResponse {
                status: 200,
                content_type: Some("application/json".into()),
                body: body.to_string().into_bytes(),
            }),
        }]
    }

    fn notices(effects: &[Effect]) -> Vec<&str> {
        effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Notify(notice) => Some(notice.body.as_str()),
                Effect::Save(_) | Effect::Fetch(_) | Effect::Gateway(_) | Effect::Timer { .. } => {
                    None
                }
            })
            .collect()
    }

    fn chat<'a>(command: &'a str, options: &'a [(String, Value)]) -> ChatInvocation<'a> {
        ChatInvocation {
            command,
            channel_id: Snowflake(1),
            guild_id: None,
            options,
        }
    }

    #[test]
    fn new_logins_since_the_last_check_are_reported() {
        let mut plugin = configured(BetterSessions::default(), json!({}));
        let session = Session::default();
        let mut ready = Dispatch::new("READY", Some(1), json!({}));

        assert!(plugin.wants_dispatch("READY"));

        plugin.on_dispatch(context(&session), &mut ready);

        assert!(matches!(
            plugin.take_effects().as_slice(),
            [Effect::Fetch(fetches)] if fetches[0] == fetch_sessions()
        ));

        plugin.on_background_fetched(context(&session), &answered(&sessions(&["aaaa1111zz"])));

        assert!(notices(&plugin.take_effects()).is_empty());

        let mut later = configured(BetterSessions::default(), json!({}));

        later.restore(&json!({ "version": 1, "known": ["aaaa1111zz"], "names": {} }));
        later.on_background_fetched(
            context(&session),
            &answered(&sessions(&["aaaa1111zz", "bbbb2222zz"])),
        );

        assert_eq!(
            notices(&later.take_effects()),
            vec![
                "Discord Client on Linux from Prague, Czechia. Run /sessions to see every session."
            ]
        );
    }

    #[test]
    fn sessions_are_listed_newest_first_with_their_names() {
        let mut plugin = configured(BetterSessions::default(), json!({}));
        let session = Session::default();

        plugin.restore(
            &json!({ "version": 1, "known": ["aaaa1111zz"], "names": { "aaaa1111zz": "Laptop" } }),
        );

        let reply = plugin.on_fetched(
            context(&session),
            Invocation::Chat(chat(SESSIONS, &[])),
            &answered(&sessions(&["aaaa1111zz", "bbbb2222zz"])),
        );

        assert_eq!(
            reply.content,
            "**2 sessions**\n`bbbb2222` Discord Client on Linux from Prague, Czechia · used <t:1764669600:R> · new\n`aaaa1111` **Laptop** (Discord Client on Linux from Prague, Czechia) · used <t:1764583200:R>"
        );
    }

    #[test]
    fn sessions_are_named_by_the_start_of_their_id() {
        let mut plugin = configured(BetterSessions::default(), json!({}));
        let session = Session::default();

        let before = plugin.on_chat_command(
            context(&session),
            &chat(SESSION_NAME, &[(SESSION.into(), json!("aa"))]),
        );

        assert!(before.content.starts_with("Run /sessions first"));

        plugin.restore(&json!({ "version": 1, "known": ["aaaa1111zz", "aabb"], "names": {} }));

        let ambiguous = plugin.on_chat_command(
            context(&session),
            &chat(SESSION_NAME, &[(SESSION.into(), json!("aa"))]),
        );
        let named = plugin.on_chat_command(
            context(&session),
            &chat(
                SESSION_NAME,
                &[
                    (SESSION.into(), json!("aaaa")),
                    (NAME.into(), json!(" Phone ")),
                ],
            ),
        );

        assert!(ambiguous.content.starts_with("More than one session"));
        assert_eq!(named.content, "Named `aaaa1111` **Phone**.");
        assert!(matches!(
            plugin.take_effects().last(),
            Some(Effect::Save(saved)) if saved["names"]["aaaa1111zz"] == json!("Phone")
        ));
    }
}
