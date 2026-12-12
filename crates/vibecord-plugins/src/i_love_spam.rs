use serde_json::Value;
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, HookContext, Plugin, PluginMeta, RequestHead, RestResponse,
};

use crate::routes;

const SPAMMER: u64 = 1 << 20;
const FLAG_FIELDS: &[&str] = &["public_flags", "flags"];

static META: PluginMeta = PluginMeta {
    id: "i-love-spam",
    name: "iLoveSpam",
    description: "Shows messages from people Discord marks as likely spammers instead of hiding them behind a notice.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[],
};

fn clear_spammer(user: Option<&mut Value>) {
    let Some(user) = user.and_then(Value::as_object_mut) else {
        return;
    };

    for field in FLAG_FIELDS {
        if let Some(flags) = user.get(*field).and_then(Value::as_u64)
            && flags & SPAMMER != 0
        {
            user.insert((*field).to_owned(), Value::from(flags & !SPAMMER));
        }
    }
}

fn clear_message(message: &mut Value) {
    clear_spammer(message.get_mut("author"));

    if let Some(referenced) = message.get_mut("referenced_message") {
        clear_spammer(referenced.get_mut("author"));
    }
}

pub struct ILoveSpam;

impl Plugin for ILoveSpam {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        matches!(name, "MESSAGE_CREATE" | "MESSAGE_UPDATE")
    }

    fn on_dispatch(&mut self, _context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        clear_message(&mut event.data);

        DispatchFlow::Forward
    }

    fn wants_response(&self, head: &RequestHead) -> bool {
        routes::is_message_list(head)
    }

    fn on_response(
        &mut self,
        _context: HookContext<'_>,
        _head: &RequestHead,
        response: &mut RestResponse,
    ) {
        if let Some(Value::Array(page)) = response.body.as_mut() {
            page.iter_mut().for_each(clear_message);
        }
    }
}

#[cfg(test)]
mod tests {
    use http::Method;
    use serde_json::json;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{context, head};

    fn flagged() -> Value {
        json!({
            "author": { "id": "1", "public_flags": SPAMMER | 64 },
            "referenced_message": { "author": { "id": "2", "public_flags": SPAMMER, "flags": SPAMMER | 1 } },
        })
    }

    #[test]
    fn spammer_flags_leave_live_messages() {
        let session = Session::default();
        let mut event = Dispatch::new("MESSAGE_CREATE", Some(1), flagged());

        assert!(ILoveSpam.wants_dispatch("MESSAGE_UPDATE"));
        assert_eq!(
            ILoveSpam.on_dispatch(context(&session), &mut event),
            DispatchFlow::Forward
        );
        assert_eq!(event.data["author"]["public_flags"], json!(64));
        assert_eq!(
            event.data["referenced_message"]["author"],
            json!({ "id": "2", "public_flags": 0, "flags": 1 })
        );
    }

    #[test]
    fn spammer_flags_leave_loaded_pages() {
        let session = Session::default();
        let listing = head(Method::GET, "/api/v9/channels/5/messages");
        let mut response = RestResponse {
            status: 200,
            body: Some(json!([flagged(), { "author": { "id": "3" } }])),
        };

        assert!(ILoveSpam.wants_response(&listing));

        ILoveSpam.on_response(context(&session), &listing, &mut response);

        let page = response.body.unwrap();

        assert_eq!(page[0]["author"]["public_flags"], json!(64));
        assert_eq!(page[1], json!({ "author": { "id": "3" } }));
    }
}
