use http::Method;
use serde_json::{Map, Value};
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, HookContext, Plugin, PluginMeta, RequestHead, RestResponse,
};

use crate::routes;

const VERIFIED_ADULT: u64 = 3;

static META: PluginMeta = PluginMeta {
    id: "nsfw-gate-bypass",
    name: "NSFW Gate Bypass",
    description: "Tells this client that your account may see age-restricted channels and servers. Discord still decides what it sends: where it checks age itself, those channels stay empty.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[],
};

pub struct NsfwGateBypass;

fn allow(user: &mut Map<String, Value>) {
    user.insert("nsfw_allowed".into(), Value::Bool(true));
    user.insert(
        "age_verification_status".into(),
        Value::from(VERIFIED_ADULT),
    );
}

impl Plugin for NsfwGateBypass {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        routes::is_user_carrier(name)
    }

    fn on_dispatch(&mut self, _context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        if let Some(user) = routes::user_object(event).and_then(Value::as_object_mut) {
            allow(user);
        }

        DispatchFlow::Forward
    }

    fn wants_response(&self, head: &RequestHead) -> bool {
        head.matches(&Method::GET, &["users", "@me"])
    }

    fn on_response(
        &mut self,
        _context: HookContext<'_>,
        _head: &RequestHead,
        response: &mut RestResponse,
    ) {
        if let Some(user) = response.body.as_mut().and_then(Value::as_object_mut) {
            allow(user);
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{context, head};

    #[test]
    fn the_account_is_an_adult_in_ready_updates_and_its_own_profile() {
        let session = Session::default();
        let mut ready = Dispatch::new(
            "READY",
            Some(1),
            json!({ "user": { "id": "1", "nsfw_allowed": false, "age_verification_status": 1 } }),
        );
        let mut update = Dispatch::new("USER_UPDATE", Some(2), json!({ "id": "1" }));
        let mut own = RestResponse {
            status: 200,
            body: Some(json!({ "id": "1", "nsfw_allowed": null })),
        };
        let me = head(Method::GET, "/api/v9/users/@me");

        NsfwGateBypass.on_dispatch(context(&session), &mut ready);
        NsfwGateBypass.on_dispatch(context(&session), &mut update);
        NsfwGateBypass.on_response(context(&session), &me, &mut own);

        let body = own.body.unwrap();

        assert_eq!(ready.data["user"]["nsfw_allowed"], json!(true));
        assert_eq!(ready.data["user"]["age_verification_status"], json!(3));
        assert_eq!(update.data["nsfw_allowed"], json!(true));
        assert_eq!(body["nsfw_allowed"], json!(true));
        assert!(NsfwGateBypass.wants_response(&me));
        assert!(!NsfwGateBypass.wants_response(&head(Method::GET, "/api/v9/users/5")));
        assert!(!NsfwGateBypass.wants_response(&head(Method::GET, "/api/v9/users/@me/guilds")));
    }
}
