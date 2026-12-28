use std::{collections::VecDeque, mem};

use http::Method;
use serde_json::{Map, Value};
use vibecord_plugin_api::{
    Dispatch, Effect, Fetch, Fetched, HookContext, Notice, Plugin, PluginMeta, PremiumType,
    RequestFlow, RequestHead, RestRequest, RestResponse, Snowflake, Timestamp,
};

use crate::{background, routes};

const SHORT_LIMIT: usize = 2000;
const LONG_LIMIT: usize = 4000;
const MAX_PIECES: usize = 10;
const MAX_CHAINS: usize = 16;
const ATTEMPTS: u32 = 5;
const FENCE: &str = "```";
const CLOSING: &str = "\n```";
const LONGEST_LANGUAGE: usize = 32;
const CARRIED: &[&str] = &["flags", "tts", "allowed_mentions"];

static META: PluginMeta = PluginMeta {
    id: "split-large-messages",
    name: "Split Large Messages",
    description: "Sends a message over your length limit as several, broken at line or word ends, \
                  with code blocks closed and reopened across the parts.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[],
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    AwaitingFirst { since: Timestamp },
    Sending,
    Retrying { due: Timestamp },
}

struct Chain {
    serial: u64,
    channel: Snowflake,
    first: String,
    rest: VecDeque<Value>,
    total: usize,
    stage: Stage,
    attempts: u32,
}

#[derive(Default)]
pub struct SplitLargeMessages {
    chains: Vec<Chain>,
    serial: u64,
    effects: Vec<Effect>,
}

fn language(after_fence: &str) -> String {
    let word = after_fence.lines().next().unwrap_or_default();
    let named = word.len() <= LONGEST_LANGUAGE
        && word
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"+-._#".contains(&byte));

    if named {
        word.to_owned()
    } else {
        String::new()
    }
}

fn open_block(mut open: Option<String>, piece: &str) -> Option<String> {
    for (position, _) in piece.match_indices(FENCE) {
        open = match open {
            Some(_) => None,
            None => Some(language(&piece[position + FENCE.len()..])),
        };
    }

    open
}

fn break_point(head: &str) -> (usize, usize) {
    let at = |separator: char| head.rfind(separator).filter(|position| *position > 0);

    match at('\n').or_else(|| at(' ')) {
        Some(position) => (position, 1),

        None => {
            let kept = head.trim_end_matches('`').len();

            (if kept == 0 { head.len() } else { kept }, 0)
        }
    }
}

fn split(content: &str, limit: usize) -> Option<Vec<String>> {
    let mut rest = content;
    let mut block: Option<String> = None;
    let mut pieces = Vec::new();

    loop {
        let prefix = block
            .as_ref()
            .map_or_else(String::new, |language| format!("{FENCE}{language}\n"));
        let room = limit.checked_sub(prefix.chars().count())?;

        if rest.chars().count() <= room {
            pieces.push(format!("{prefix}{rest}"));
            break;
        }

        let room = room.checked_sub(CLOSING.len()).filter(|room| *room > 0)?;
        let end = rest
            .char_indices()
            .nth(room)
            .map_or(rest.len(), |(at, _)| at);
        let (cut, skipped) = break_point(&rest[..end]);
        let piece = &rest[..cut];

        block = open_block(block, piece);

        let closing = if block.is_some() { CLOSING } else { "" };

        pieces.push(format!("{prefix}{piece}{closing}"));
        rest = &rest[cut + skipped..];

        if pieces.len() > MAX_PIECES {
            return None;
        }
    }

    pieces.retain(|piece| !piece.trim().is_empty());

    (pieces.len() <= MAX_PIECES).then_some(pieces)
}

impl SplitLargeMessages {
    fn send_next(&mut self, index: usize) {
        let Some(chain) = self.chains.get_mut(index) else {
            return;
        };
        let Some(body) = chain.rest.front() else {
            return;
        };

        chain.stage = Stage::Sending;

        let fetch = Fetch::discord(
            Method::POST,
            format!("/channels/{}/messages", chain.channel),
        )
        .json(body.clone())
        .tagged(chain.serial.to_string());

        self.effects.push(Effect::Fetch(vec![fetch]));
    }

    fn give_up(&mut self, index: usize) {
        let chain = self.chains.remove(index);

        self.effects.push(Effect::Notify(Notice::new(
            "Part of your message was not sent",
            format!(
                "{} of {} parts did not reach the channel.",
                chain.rest.len(),
                chain.total
            ),
        )));
    }

    fn forget_stale(&mut self, now: Timestamp) {
        self.chains.retain(|chain| match chain.stage {
            Stage::AwaitingFirst { since } => background::in_flight(since, now),
            Stage::Sending | Stage::Retrying { .. } => true,
        });
    }
}

impl Plugin for SplitLargeMessages {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        mem::take(&mut self.effects)
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        routes::is_message_send(head)
    }

    fn on_request(&mut self, context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        let limit = match context.session.premium {
            PremiumType::Nitro => LONG_LIMIT,
            _ => SHORT_LIMIT,
        };
        let Some(channel) = routes::channel_of(&request.head) else {
            return RequestFlow::Forward;
        };
        let Some(body) = request.body.as_mut() else {
            return RequestFlow::Forward;
        };

        let Some(pieces) = body
            .get("content")
            .and_then(Value::as_str)
            .filter(|content| content.chars().count() > limit)
            .and_then(|content| split(content, limit))
        else {
            return RequestFlow::Forward;
        };
        let mut pieces = VecDeque::from(pieces);

        let Some(first) = pieces.pop_front() else {
            return RequestFlow::Forward;
        };

        let carried: Map<String, Value> = CARRIED
            .iter()
            .filter_map(|key| Some(((*key).to_owned(), body.get(key)?.clone())))
            .collect();
        let rest: VecDeque<Value> = pieces
            .into_iter()
            .map(|content| {
                let mut body = carried.clone();

                body.insert("content".to_owned(), Value::String(content));
                Value::Object(body)
            })
            .collect();

        body["content"] = Value::String(first.clone());

        self.forget_stale(context.now);

        if !rest.is_empty() {
            self.serial += 1;

            if self.chains.len() >= MAX_CHAINS {
                self.give_up(0);
            }

            self.chains.push(Chain {
                serial: self.serial,
                channel,
                first,
                total: rest.len() + 1,
                rest,
                stage: Stage::AwaitingFirst { since: context.now },
                attempts: 0,
            });
        }

        RequestFlow::Forward
    }

    fn wants_response(&self, head: &RequestHead) -> bool {
        routes::is_message_send(head)
            && self
                .chains
                .iter()
                .any(|chain| matches!(chain.stage, Stage::AwaitingFirst { .. }))
    }

    fn on_response(
        &mut self,
        _context: HookContext<'_>,
        head: &RequestHead,
        response: &mut RestResponse,
    ) {
        let channel = routes::channel_of(head);
        let succeeded = (200..300).contains(&response.status);
        let content = response
            .body
            .as_ref()
            .and_then(|body| body.get("content"))
            .and_then(Value::as_str);

        let waiting = self.chains.iter().position(|chain| {
            Some(chain.channel) == channel
                && matches!(chain.stage, Stage::AwaitingFirst { .. })
                && (!succeeded || content.is_some_and(|sent| sent.trim() == chain.first.trim()))
        });

        match waiting {
            Some(index) if succeeded => self.send_next(index),

            Some(index) => {
                self.chains.remove(index);
            }

            None => {}
        }
    }

    fn on_background_fetched(
        &mut self,
        context: HookContext<'_>,
        fetched: &[Fetched],
    ) -> Vec<Dispatch> {
        for outcome in fetched {
            let Some(index) = self
                .chains
                .iter()
                .position(|chain| chain.serial.to_string() == outcome.fetch.tag)
            else {
                continue;
            };

            if outcome.success().is_some() {
                let chain = &mut self.chains[index];

                chain.rest.pop_front();
                chain.attempts = 0;

                if chain.rest.is_empty() {
                    self.chains.remove(index);
                } else {
                    self.send_next(index);
                }

                continue;
            }

            let chain = &mut self.chains[index];

            chain.attempts += 1;

            if outcome.response().is_some()
                && background::retry_later(outcome)
                && chain.attempts < ATTEMPTS
            {
                let delay = background::retry_delay(outcome);

                chain.stage = Stage::Retrying {
                    due: Timestamp::from_unix_millis(context.now.unix_millis + delay),
                };
                self.effects.push(Effect::Timer {
                    after_millis: delay.unsigned_abs(),
                });
            } else {
                self.give_up(index);
            }
        }

        Vec::new()
    }

    fn on_timer(&mut self, context: HookContext<'_>) {
        let due: Vec<usize> = self
            .chains
            .iter()
            .enumerate()
            .filter(
                |(_, chain)| matches!(chain.stage, Stage::Retrying { due } if due <= context.now),
            )
            .map(|(index, _)| index)
            .collect();

        for index in due {
            self.send_next(index);
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::{FetchResponse, Session};

    use super::*;
    use crate::testing::{NOW, context, head, queued, request};

    const ROUTE: &str = "/api/v9/channels/5/messages";

    fn send(plugin: &mut SplitLargeMessages, session: &Session, body: Value) -> Value {
        let mut sent = request(Method::POST, ROUTE, body);

        assert_eq!(
            plugin.on_request(context(session), &mut sent),
            RequestFlow::Forward
        );

        sent.body.unwrap()
    }

    fn accepted(plugin: &mut SplitLargeMessages, content: &Value, status: u16) {
        let session = Session::default();
        let mut response = RestResponse {
            status,
            body: Some(json!({ "content": content })),
        };

        plugin.on_response(context(&session), &head(Method::POST, ROUTE), &mut response);
    }

    fn answered(
        plugin: &mut SplitLargeMessages,
        fetch: Fetch,
        now: Timestamp,
        status: u16,
        body: Value,
    ) {
        let session = Session::default();

        plugin.on_background_fetched(
            HookContext {
                session: &session,
                now,
            },
            &[Fetched {
                fetch,
                result: Ok(FetchResponse {
                    status,
                    content_type: None,
                    body: body.to_string().into_bytes(),
                }),
            }],
        );
    }

    fn words(count: usize) -> String {
        "word ".repeat(count).trim_end().to_owned()
    }

    #[test]
    fn a_long_message_goes_out_in_order_after_the_first_lands() {
        let session = Session::default();
        let mut plugin = SplitLargeMessages::default();

        let body = send(
            &mut plugin,
            &session,
            json!({ "content": words(1000), "flags": 4096, "nonce": "n" }),
        );

        assert!(body["content"].as_str().unwrap().chars().count() <= SHORT_LIMIT);
        assert_eq!(body["nonce"], json!("n"));
        assert!(queued(&mut plugin).is_empty());

        accepted(&mut plugin, &body["content"], 200);

        let second = queued(&mut plugin).fetches.remove(0);
        let part = second.body.clone().unwrap();

        assert_eq!(part["flags"], json!(4096));
        assert_eq!(part.get("nonce"), None);

        answered(&mut plugin, second, NOW, 200, json!({}));

        let third = queued(&mut plugin).fetches.remove(0);

        answered(&mut plugin, third, NOW, 200, json!({}));

        assert!(queued(&mut plugin).is_empty() && plugin.chains.is_empty());
    }

    #[test]
    fn nitro_sends_up_to_four_thousand_whole_and_short_messages_are_untouched() {
        let nitro = Session {
            premium: PremiumType::Nitro,
            ..Session::default()
        };
        let mut plugin = SplitLargeMessages::default();
        let content = words(700);

        assert_eq!(
            send(&mut plugin, &nitro, json!({ "content": content }))["content"],
            json!(content)
        );
        assert_eq!(
            send(&mut plugin, &Session::default(), json!({ "content": "hi" }))["content"],
            json!("hi")
        );
        assert_eq!(
            send(&mut plugin, &Session::default(), json!({ "content": 4 }))["content"],
            json!(4)
        );
        assert!(plugin.chains.is_empty());
    }

    #[test]
    fn a_refused_first_part_drops_the_rest_and_a_later_failure_is_told() {
        let session = Session::default();
        let mut plugin = SplitLargeMessages::default();

        let body = send(&mut plugin, &session, json!({ "content": words(900) }));

        accepted(&mut plugin, &body["content"], 403);

        assert!(plugin.chains.is_empty());

        let body = send(&mut plugin, &session, json!({ "content": words(900) }));

        accepted(&mut plugin, &body["content"], 200);

        let part = queued(&mut plugin).fetches.remove(0);

        answered(
            &mut plugin,
            part.clone(),
            NOW,
            429,
            json!({ "retry_after": 2.0 }),
        );

        assert_eq!(queued(&mut plugin).timers, vec![2000]);

        plugin.on_timer(HookContext {
            session: &session,
            now: Timestamp::from_unix_millis(NOW.unix_millis + 2000),
        });

        assert_eq!(queued(&mut plugin).fetches, vec![part.clone()]);

        answered(&mut plugin, part, NOW, 403, json!({}));

        let effects = queued(&mut plugin);

        assert_eq!(
            effects.notice_bodies(),
            vec!["2 of 3 parts did not reach the channel."]
        );
        assert!(effects.fetches.is_empty() && plugin.chains.is_empty());
    }

    #[test]
    fn breaks_fall_on_lines_and_words_and_code_blocks_reopen() {
        assert_eq!(
            split("aaaa bbbb\ncccc dddd", 16),
            Some(vec!["aaaa bbbb".to_owned(), "cccc dddd".to_owned()])
        );
        assert_eq!(
            split("abcdefghijklmnop", 10),
            Some(vec!["abcdef".to_owned(), "ghijklmnop".to_owned()])
        );

        let code = format!("```rust\n{}\n```", "let x = 1;\n".repeat(12));
        let pieces = split(&code, 60).unwrap();

        assert!(pieces.len() > 1);
        assert!(pieces.iter().all(|piece| piece.chars().count() <= 60));
        assert!(pieces.iter().all(|piece| piece.matches(FENCE).count() == 2));
        assert!(
            pieces
                .iter()
                .skip(1)
                .all(|piece| piece.starts_with("```rust\n"))
        );
        assert_eq!(split(&"x".repeat(100_000), SHORT_LIMIT), None);
    }
}
