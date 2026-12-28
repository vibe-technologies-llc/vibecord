use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, ChatOption, ChatOptionKind, CommandReply, Fetch, Fetched,
    HookContext, Invocation, Plugin, PluginMeta, Timestamp,
};
use vibecord_surface::Surface;

use crate::refusal;

const COMMAND: &str = "qr-login";
const LINK: &str = "link";
const CONFIRM: &str = "confirm";
const CANCEL: &str = "cancel";
const PATH: &str = "/ra/";
const HANDSHAKE_TAG: &str = "handshake";
const FINISH_TAG: &str = "finish";
const CANCEL_TAG: &str = "cancel";
const TOKEN_FIELD: &str = "handshake_token";
const WINDOW_MILLIS: i64 = 120_000;
const MIN_FINGERPRINT: usize = 16;
const MAX_FINGERPRINT: usize = 128;
const MAX_DETAILS: usize = 8;
const MAX_DETAIL_CHARS: usize = 100;

static META: PluginMeta = PluginMeta {
    id: "login-with-qr",
    name: "Login With QR",
    description: "Adds /qr-login, which signs another device in to your account from its QR login link, after you confirm.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[ChatCommand {
        name: COMMAND,
        description: "Approve a QR login link",
        options: &[
            ChatOption {
                name: LINK,
                description: "The https://discord.com/ra/… link behind the QR code",
                kind: ChatOptionKind::Text,
                required: true,
            },
            ChatOption {
                name: CONFIRM,
                description: "Sign the device in; only after the first run",
                kind: ChatOptionKind::Bool,
                required: false,
            },
            ChatOption {
                name: CANCEL,
                description: "Refuse the login you started",
                kind: ChatOptionKind::Bool,
                required: false,
            },
        ],
    }],
    settings: &[],
};

struct Pending {
    fingerprint: String,
    token: String,
    since: Timestamp,
}

pub struct LoginWithQr {
    prefix: String,
    pending: Option<Pending>,
}

fn detail_value(value: &Value) -> Option<String> {
    let text = match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(flag) => flag.to_string(),
        _ => return None,
    };

    Some(clean(&text))
}

fn clean(text: &str) -> String {
    text.chars()
        .filter(|character| !character.is_control() && !matches!(character, '`' | '*' | '<' | '>'))
        .take(MAX_DETAIL_CHARS)
        .collect()
}

fn details(answer: &Value) -> String {
    let lines: Vec<String> = answer
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| !key.ends_with("token"))
        .filter_map(|(key, value)| Some(format!("{}: {}", clean(key), detail_value(value)?)))
        .take(MAX_DETAILS)
        .collect();

    if lines.is_empty() {
        "Discord sent no details about the device.".to_owned()
    } else {
        lines.join("\n")
    }
}

impl LoginWithQr {
    pub fn new(surface: &Surface) -> Self {
        Self {
            prefix: format!("https://{}{PATH}", surface.links.canonical),
            pending: None,
        }
    }

    fn fingerprint<'a>(&self, link: &'a str) -> Option<&'a str> {
        let link = link.trim().trim_start_matches('<').trim_end_matches('>');
        let fingerprint = link.strip_prefix(&self.prefix)?;
        let shaped = (MIN_FINGERPRINT..=MAX_FINGERPRINT).contains(&fingerprint.len())
            && fingerprint
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');

        shaped.then_some(fingerprint)
    }

    fn take_pending(&mut self, fingerprint: &str, now: Timestamp) -> Option<Pending> {
        let live = self.pending.as_ref().is_some_and(|pending| {
            pending.fingerprint == fingerprint
                && (0..=WINDOW_MILLIS).contains(&(now.unix_millis - pending.since.unix_millis))
        });

        live.then(|| self.pending.take()).flatten()
    }

    fn started(&mut self, fingerprint: &str, fetched: &Fetched, now: Timestamp) -> String {
        let Some(answer) = fetched.success_json() else {
            let problem = refusal::of(fetched).unwrap_or_else(|| "an unreadable answer".to_owned());

            return format!("Discord did not accept the link: {problem}.");
        };
        let Some(token) = answer.get(TOKEN_FIELD).and_then(Value::as_str) else {
            return "Discord's answer had nothing to confirm with.".to_owned();
        };

        self.pending = Some(Pending {
            fingerprint: fingerprint.to_owned(),
            token: token.to_owned(),
            since: now,
        });

        format!(
            "**Nothing is signed in yet.**\n{}\n\n⚠️ Approving signs that device in to **your account**, with everything you can do. Never approve a code somebody else sent you.\n\nTo approve, within 2 minutes run `/{COMMAND}` with the same link and `{CONFIRM}: True`. To refuse, use `{CANCEL}: True`.",
            details(&answer)
        )
    }
}

impl Plugin for LoginWithQr {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn on_chat_command(
        &mut self,
        context: HookContext<'_>,
        invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        let Some(fingerprint) = self.fingerprint(invocation.text(LINK).unwrap_or_default()) else {
            return CommandReply::text(format!(
                "Give the whole `{}…` link of a QR login code.",
                self.prefix
            ));
        };
        let cancel = invocation.bool(CANCEL) == Some(true);

        if !cancel && invocation.bool(CONFIRM) != Some(true) {
            self.pending = None;

            return CommandReply::fetching(vec![
                Fetch::discord(Method::POST, "/users/@me/remote-auth")
                    .json(json!({ "fingerprint": fingerprint }))
                    .tagged(HANDSHAKE_TAG),
            ]);
        }

        let Some(pending) = self.take_pending(fingerprint, context.now) else {
            return CommandReply::text(format!(
                "No login of this link is waiting. Run `/{COMMAND}` with the link alone first, then answer within 2 minutes."
            ));
        };
        let (route, tag) = if cancel {
            ("/users/@me/remote-auth/cancel", CANCEL_TAG)
        } else {
            ("/users/@me/remote-auth/finish", FINISH_TAG)
        };

        CommandReply::fetching(vec![
            Fetch::discord(Method::POST, route)
                .json(json!({ TOKEN_FIELD: pending.token }))
                .tagged(tag),
        ])
    }

    fn on_fetched(
        &mut self,
        context: HookContext<'_>,
        invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let Invocation::Chat(invocation) = invocation else {
            return CommandReply::default();
        };
        let Some(item) = fetched.first() else {
            return CommandReply::text("Discord was never asked.");
        };

        let answer = match item.fetch.tag.as_str() {
            HANDSHAKE_TAG => {
                match self.fingerprint(invocation.text(LINK).unwrap_or_default()) {
                    Some(fingerprint) => self.started(fingerprint, item, context.now),
                    None => "The link could not be read again.".to_owned(),
                }
            }

            tag => match refusal::of(item) {
                None if tag == CANCEL_TAG => "Refused; the device was not signed in.".to_owned(),
                None => "Approved; the device is signed in. If that was a mistake, change your password, which signs every device out.".to_owned(),
                Some(problem) => format!("Discord refused: {problem}."),
            },
        };

        CommandReply::text(answer)
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{FetchResponse, FetchTarget, Session, Snowflake};

    use super::*;
    use crate::testing::{NOW, context};

    const URL: &str = "https://discord.com/ra/AbCdEfGhIjKlMnOp_-1234";

    fn plugin() -> LoginWithQr {
        LoginWithQr::new(&Surface::default())
    }

    fn options(link: &str, flags: &[&str]) -> Vec<(String, Value)> {
        let mut options = vec![(LINK.to_owned(), json!(link))];

        options.extend(flags.iter().map(|flag| ((*flag).to_owned(), json!(true))));
        options
    }

    fn command(
        plugin: &mut LoginWithQr,
        options: &[(String, Value)],
        now: Timestamp,
    ) -> CommandReply {
        let session = Session::default();
        let mut context = context(&session);

        context.now = now;

        plugin.on_chat_command(context, &invocation(options))
    }

    fn invocation(options: &[(String, Value)]) -> ChatInvocation<'_> {
        ChatInvocation {
            command: COMMAND,
            channel_id: Snowflake(1),
            guild_id: None,
            options,
        }
    }

    fn answer(
        plugin: &mut LoginWithQr,
        options: &[(String, Value)],
        fetch: Fetch,
        status: u16,
        body: Value,
    ) -> String {
        let session = Session::default();

        plugin
            .on_fetched(
                context(&session),
                Invocation::Chat(invocation(options)),
                &[Fetched {
                    fetch,
                    result: Ok(FetchResponse {
                        status,
                        content_type: None,
                        body: body.to_string().into_bytes(),
                    }),
                }],
            )
            .content
    }

    fn started(plugin: &mut LoginWithQr) -> String {
        let first = options(URL, &[]);
        let asked = command(plugin, &first, NOW).fetches.remove(0);

        assert_eq!(
            asked.body,
            Some(json!({ "fingerprint": "AbCdEfGhIjKlMnOp_-1234" }))
        );

        answer(
            plugin,
            &first,
            asked,
            200,
            json!({ "handshake_token": "secret-token", "os": "Linux" }),
        )
    }

    #[test]
    fn confirming_takes_a_second_run_within_two_minutes() {
        let mut plugin = plugin();

        let shown = started(&mut plugin);

        assert!(shown.contains("os: Linux"));
        assert!(shown.contains("your account"));
        assert!(!shown.contains("secret-token"));

        let confirm = options(URL, &[CONFIRM]);
        let finish = command(&mut plugin, &confirm, NOW).fetches.remove(0);

        assert_eq!(
            finish.target,
            FetchTarget::Discord {
                route: "/users/@me/remote-auth/finish".into()
            }
        );
        assert_eq!(
            finish.body,
            Some(json!({ "handshake_token": "secret-token" }))
        );
        assert!(answer(&mut plugin, &confirm, finish, 204, json!({})).starts_with("Approved"));
        assert!(command(&mut plugin, &confirm, NOW).fetches.is_empty());
    }

    #[test]
    fn a_late_or_different_confirmation_does_nothing() {
        let mut plugin = plugin();
        let confirm = options(URL, &[CONFIRM]);
        let other = options("https://discord.com/ra/ZZZZZZZZZZZZZZZZZZZZ", &[CONFIRM]);
        let late = Timestamp::from_unix_millis(NOW.unix_millis + WINDOW_MILLIS + 1);

        assert!(command(&mut plugin, &confirm, NOW).fetches.is_empty());

        started(&mut plugin);

        assert!(command(&mut plugin, &other, NOW).fetches.is_empty());
        assert!(command(&mut plugin, &confirm, late).fetches.is_empty());
    }

    #[test]
    fn cancelling_uses_the_cancel_route_and_only_exact_links_pass() {
        let mut plugin = plugin();

        started(&mut plugin);

        let cancel = options(URL, &[CANCEL, CONFIRM]);
        let sent = command(&mut plugin, &cancel, NOW).fetches.remove(0);

        assert_eq!(
            sent.target,
            FetchTarget::Discord {
                route: "/users/@me/remote-auth/cancel".into()
            }
        );

        for refused in [
            "https://example.com/ra/AbCdEfGhIjKlMnOp",
            "http://discord.com/ra/AbCdEfGhIjKlMnOp",
            "https://discord.com/ra/AbCdEfGhIjKlMnOp?x=1",
            "https://discord.com/ra/short",
            "AbCdEfGhIjKlMnOpQrSt",
        ] {
            assert!(
                command(&mut plugin, &options(refused, &[]), NOW)
                    .fetches
                    .is_empty(),
                "{refused}"
            );
        }
    }
}
