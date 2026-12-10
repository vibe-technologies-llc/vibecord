use std::{
    borrow::Cow,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::atomic::{AtomicBool, Ordering},
};

use http::HeaderMap;
use parking_lot::{Mutex, RwLock};
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};
use tracing::{error, warn};
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, GatewayCommand, HookContext, Opcode, Plugin, PluginMeta,
    PluginSettings, RequestFlow, RequestHead, RestRequest, RestResponse, SendFlow, Session,
};

pub struct EnabledPlugin {
    pub plugin: Box<dyn Plugin>,
    pub settings: PluginSettings,
}

struct Slot {
    meta: &'static PluginMeta,
    plugin: Mutex<Box<dyn Plugin>>,
    faulted: AtomicBool,
}

impl Slot {
    fn call<T>(
        &self,
        hook: &'static str,
        fallback: T,
        body: impl FnOnce(&mut dyn Plugin) -> T,
    ) -> T {
        if self.faulted.load(Ordering::Relaxed) {
            return fallback;
        }

        let mut plugin = self.plugin.lock();

        match catch_unwind(AssertUnwindSafe(|| body(plugin.as_mut()))) {
            Ok(value) => value,
            Err(_) => {
                self.faulted.store(true, Ordering::Relaxed);
                error!(
                    plugin = self.meta.id,
                    hook, "plugin panicked and has been disabled for this session"
                );
                fallback
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Inbound {
    Unchanged,
    Rewritten(Vec<String>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outbound {
    Unchanged,
    Rewritten(String),
    Drop,
}

#[derive(Deserialize)]
struct Envelope<'a> {
    op: u8,
    #[serde(borrow, default)]
    t: Option<Cow<'a, str>>,
    #[serde(default)]
    s: Option<u64>,
    #[serde(borrow, default)]
    d: Option<&'a RawValue>,
}

pub struct PluginHost {
    slots: Vec<Slot>,
    session: RwLock<Session>,
}

impl PluginHost {
    pub fn new(plugins: Vec<EnabledPlugin>) -> Self {
        let slots = plugins
            .into_iter()
            .map(|EnabledPlugin { plugin, settings }| {
                let slot = Slot {
                    meta: plugin.meta(),
                    plugin: Mutex::new(plugin),
                    faulted: AtomicBool::new(false),
                };

                slot.call("configure", (), |plugin| plugin.configure(&settings));
                slot
            })
            .collect();

        Self {
            slots,
            session: RwLock::new(Session::default()),
        }
    }

    pub fn enabled(&self) -> impl Iterator<Item = &'static PluginMeta> + '_ {
        self.slots
            .iter()
            .filter(|slot| !slot.faulted.load(Ordering::Relaxed))
            .map(|slot| slot.meta)
    }

    pub fn session(&self) -> Session {
        self.session.read().clone()
    }

    fn wanting<'a>(
        &'a self,
        hook: &'static str,
        wants: impl Fn(&dyn Plugin) -> bool + 'a,
    ) -> impl Iterator<Item = &'a Slot> + 'a {
        self.slots
            .iter()
            .filter(move |slot| slot.call(hook, false, |plugin| wants(plugin)))
    }

    pub fn inbound(&self, text: &str) -> Inbound {
        let Ok(envelope) = serde_json::from_str::<Envelope<'_>>(text) else {
            return Inbound::Unchanged;
        };

        let (Opcode::DISPATCH, Some(name)) = (Opcode(envelope.op), envelope.t) else {
            return Inbound::Unchanged;
        };

        let observed = Session::observes(&name);
        let interested: Vec<&Slot> = self
            .slots
            .iter()
            .filter(|slot| {
                slot.call("wants_dispatch", false, |plugin| {
                    plugin.wants_dispatch(&name)
                })
            })
            .collect();

        if !observed && interested.is_empty() {
            return Inbound::Unchanged;
        }

        let data = match envelope
            .d
            .map(|raw| serde_json::from_str::<Value>(raw.get()))
            .transpose()
        {
            Ok(data) => data.unwrap_or(Value::Null),
            Err(error) => {
                warn!(event = %name, %error, "dispatch payload is not valid JSON; forwarding untouched");
                return Inbound::Unchanged;
            }
        };

        let event = Dispatch::new(name.into_owned(), envelope.s, data);

        if observed {
            self.session.write().observe(&event);
        }

        if interested.is_empty() {
            return Inbound::Unchanged;
        }

        let session = self.session.read();
        let context = HookContext { session: &session };
        let mut events = vec![event];

        for slot in interested {
            let mut next = Vec::with_capacity(events.len());

            for mut event in events {
                if !slot.call("wants_dispatch", false, |plugin| {
                    plugin.wants_dispatch(&event.name)
                }) {
                    next.push(event);
                    continue;
                }

                match slot.call("on_dispatch", DispatchFlow::Forward, |plugin| {
                    plugin.on_dispatch(context, &mut event)
                }) {
                    DispatchFlow::Forward => next.push(event),
                    DispatchFlow::Drop => {}
                    DispatchFlow::Replace(replacements) => next.extend(replacements),
                }
            }

            events = next;
        }

        Inbound::Rewritten(
            events
                .into_iter()
                .map(|event| json!({ "op": Opcode::DISPATCH.0, "t": event.name, "s": event.seq, "d": event.data }).to_string())
                .collect(),
        )
    }

    pub fn outbound(&self, text: &str) -> Outbound {
        let Ok(Value::Object(mut payload)) = serde_json::from_str::<Value>(text) else {
            return Outbound::Unchanged;
        };

        let Some(op) = payload
            .get("op")
            .and_then(Value::as_u64)
            .and_then(|op| u8::try_from(op).ok())
            .map(Opcode)
        else {
            return Outbound::Unchanged;
        };

        let mut command = GatewayCommand {
            op,
            data: payload.remove("d").unwrap_or(Value::Null),
        };

        let mut changed = false;

        if op == Opcode::IDENTIFY
            && command.data.get("compress").and_then(Value::as_bool) == Some(true)
        {
            command.data["compress"] = Value::Bool(false);
            changed = true;
        }

        let session = self.session.read();
        let context = HookContext { session: &session };

        for slot in self.wanting("wants_command", |plugin| plugin.wants_command(op)) {
            changed = true;

            if slot.call("on_command", SendFlow::Forward, |plugin| {
                plugin.on_command(context, &mut command)
            }) == SendFlow::Drop
            {
                return Outbound::Drop;
            }
        }

        if !changed {
            return Outbound::Unchanged;
        }

        payload.insert("op".into(), Value::from(command.op.0));
        payload.insert("d".into(), command.data);

        Outbound::Rewritten(Value::Object(payload).to_string())
    }

    pub fn request_headers(&self, head: &RequestHead, headers: &mut HeaderMap) {
        let session = self.session.read();
        let context = HookContext { session: &session };

        for slot in self.wanting("wants_request_headers", |plugin| {
            plugin.wants_request_headers(head)
        }) {
            slot.call("on_request_headers", (), |plugin| {
                plugin.on_request_headers(context, head, headers)
            });
        }
    }

    pub fn wants_request(&self, head: &RequestHead) -> bool {
        self.wanting("wants_request", |plugin| plugin.wants_request(head))
            .next()
            .is_some()
    }

    pub fn request(&self, request: &mut RestRequest) -> RequestFlow {
        let session = self.session.read();
        let context = HookContext { session: &session };
        let head = request.head.clone();

        for slot in self.wanting("wants_request", |plugin| plugin.wants_request(&head)) {
            if let RequestFlow::Respond(response) =
                slot.call("on_request", RequestFlow::Forward, |plugin| {
                    plugin.on_request(context, request)
                })
            {
                return RequestFlow::Respond(response);
            }
        }

        RequestFlow::Forward
    }

    pub fn wants_response(&self, head: &RequestHead) -> bool {
        self.wanting("wants_response", |plugin| plugin.wants_response(head))
            .next()
            .is_some()
    }

    pub fn response(&self, head: &RequestHead, response: &mut RestResponse) {
        let session = self.session.read();
        let context = HookContext { session: &session };

        for slot in self.wanting("wants_response", |plugin| plugin.wants_response(head)) {
            slot.call("on_response", (), |plugin| {
                plugin.on_response(context, head, response)
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{PluginSettings, SyntheticResponse};

    use super::*;

    static PANICKY: PluginMeta = PluginMeta {
        id: "panicky",
        name: "Panicky",
        description: "",
        authors: &[],
        enabled_by_default: true,
        settings: &[],
    };

    struct Panicky;

    impl Plugin for Panicky {
        fn meta(&self) -> &'static PluginMeta {
            &PANICKY
        }

        fn wants_dispatch(&self, _name: &str) -> bool {
            true
        }

        fn on_dispatch(
            &mut self,
            _context: HookContext<'_>,
            _event: &mut Dispatch,
        ) -> DispatchFlow {
            panic!("boom")
        }
    }

    fn host(plugins: Vec<Box<dyn Plugin>>) -> PluginHost {
        PluginHost::new(
            plugins
                .into_iter()
                .map(|plugin| EnabledPlugin {
                    settings: PluginSettings::defaults(plugin.meta().settings),
                    plugin,
                })
                .collect(),
        )
    }

    #[test]
    fn uninteresting_dispatches_pass_through_byte_for_byte() {
        let host = host(vec![Box::new(vibecord_plugins::SilentTyping)]);

        assert_eq!(
            host.inbound(r#"{"op":0,"t":"TYPING_START","s":5,"d":{"x":1}}"#),
            Inbound::Unchanged
        );
        assert_eq!(host.inbound(r#"{"op":11,"d":null}"#), Inbound::Unchanged);
        assert_eq!(host.inbound("not json"), Inbound::Unchanged);
    }

    #[test]
    fn session_observes_ready_without_rewriting_it() {
        let host = host(Vec::new());

        assert_eq!(
            host.inbound(r#"{"op":0,"t":"READY","s":1,"d":{"user":{"id":"9","premium_type":2}}}"#),
            Inbound::Unchanged
        );
        assert_eq!(
            host.session().user_id,
            Some(vibecord_plugin_api::Snowflake(9))
        );
    }

    #[test]
    fn message_logger_turns_deletes_into_updates() {
        let host = host(vec![Box::new(vibecord_plugins::MessageLogger::default())]);

        host.inbound(r#"{"op":0,"t":"MESSAGE_CREATE","s":2,"d":{"id":"1","channel_id":"3","author":{"id":"4"},"content":"hey"}}"#);

        let Inbound::Rewritten(frames) =
            host.inbound(r#"{"op":0,"t":"MESSAGE_DELETE","s":3,"d":{"id":"1","channel_id":"3"}}"#)
        else {
            panic!("expected a rewrite");
        };

        let frame: Value = serde_json::from_str(&frames[0]).unwrap();

        assert_eq!(frame["t"], json!("MESSAGE_UPDATE"));
        assert_eq!(frame["s"], json!(3));
        assert_eq!(frame["d"]["content"], json!("hey\n-# [deleted]"));
    }

    #[test]
    fn panicking_plugin_is_disabled_and_traffic_continues() {
        let host = host(vec![Box::new(Panicky)]);

        let first = host.inbound(r#"{"op":0,"t":"MESSAGE_CREATE","s":2,"d":{"id":"1"}}"#);
        let second = host.inbound(r#"{"op":0,"t":"MESSAGE_CREATE","s":3,"d":{"id":"2"}}"#);

        assert!(matches!(first, Inbound::Rewritten(ref frames) if frames.len() == 1));
        assert_eq!(second, Inbound::Unchanged);
        assert_eq!(host.enabled().count(), 0);
    }

    #[test]
    fn identify_payload_compression_is_disabled() {
        let host = host(Vec::new());

        let Outbound::Rewritten(text) =
            host.outbound(r#"{"op":2,"d":{"token":"t","compress":true}}"#)
        else {
            panic!("expected a rewrite");
        };

        assert_eq!(
            serde_json::from_str::<Value>(&text).unwrap()["d"]["compress"],
            json!(false)
        );
        assert_eq!(host.outbound(r#"{"op":1,"d":5}"#), Outbound::Unchanged);
    }

    #[test]
    fn request_hooks_can_answer_locally() {
        let host = host(vec![Box::new(vibecord_plugins::SilentTyping)]);
        let head = RequestHead {
            method: http::Method::POST,
            host: "discord.com".into(),
            path: "/api/v9/channels/1/typing".into(),
            query: None,
        };

        assert!(host.wants_request(&head));
        assert_eq!(
            host.request(&mut RestRequest { head, body: None }),
            RequestFlow::Respond(SyntheticResponse::no_content())
        );
    }
}
