use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, HookContext, Plugin, PluginMeta, RequestFlow, RequestHead, RestRequest,
    SyntheticResponse,
};

const QUESTS_ROUTE: &str = "quests";
const DECISION_BATCH_SECONDS: u64 = 3600;
const QUEST_DISPATCHES: &[&str] = &[
    "QUESTS_USER_STATUS_UPDATE",
    "QUESTS_USER_COMPLETION_UPDATE",
    "QUEST_PREVIEW_UPDATE",
];

static META: PluginMeta = PluginMeta {
    id: "hide-quests",
    name: "Hide Quests",
    description: "Answers Discord's quest requests locally with nothing, so no quest or orb promo shows and none of them reach Discord.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    settings: &[],
    message_commands: &[],
    chat_commands: &[],
};

pub struct HideQuests;

fn is_quest_route(head: &RequestHead) -> bool {
    head.route_segments()
        .is_some_and(|segments| segments.first() == Some(&QUESTS_ROUTE))
}

fn not_found() -> SyntheticResponse {
    SyntheticResponse::json(404, json!({ "message": "404: Not Found", "code": 0 }))
}

fn empty_answer(head: &RequestHead) -> SyntheticResponse {
    if head.matches(&Method::GET, &[QUESTS_ROUTE, "@me"]) {
        return SyntheticResponse::json(
            200,
            json!({
                "quests": [],
                "excluded_quests": [],
                "quest_enrollment_blocked_until": Value::Null,
                "quest_access_suspended_until": Value::Null,
            }),
        );
    }

    if head.matches(&Method::GET, &[QUESTS_ROUTE, "@me", "claimed"]) {
        return SyntheticResponse::json(200, json!({ "quests": [] }));
    }

    let decisions = [QUESTS_ROUTE, "get-decisions"];

    if head.matches(&Method::GET, &decisions) || head.matches(&Method::POST, &decisions) {
        return SyntheticResponse::json(
            200,
            json!({ "decisions": [], "batch_ttl_seconds": DECISION_BATCH_SECONDS }),
        );
    }

    not_found()
}

impl Plugin for HideQuests {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        is_quest_route(head)
    }

    fn on_request(&mut self, _context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        RequestFlow::Respond(empty_answer(&request.head))
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        QUEST_DISPATCHES.contains(&name)
    }

    fn on_dispatch(&mut self, _context: HookContext<'_>, _event: &mut Dispatch) -> DispatchFlow {
        DispatchFlow::Drop
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{context, head};

    fn answer(method: Method, path: &str) -> SyntheticResponse {
        let session = Session::default();
        let mut request = RestRequest {
            head: head(method, path),
            body: None,
        };

        assert!(HideQuests.wants_request(&request.head));

        match HideQuests.on_request(context(&session), &mut request) {
            RequestFlow::Respond(response) => response,
            RequestFlow::Forward | RequestFlow::Fetch(_) => panic!("{path} reached Discord"),
        }
    }

    #[test]
    fn quest_listings_come_back_empty() {
        let mine = answer(Method::GET, "/api/v9/quests/@me");
        let claimed = answer(Method::GET, "/api/v9/quests/@me/claimed");
        let decisions = answer(Method::POST, "/api/v9/quests/get-decisions");
        let fetched_decisions = answer(Method::GET, "/api/v9/quests/get-decisions");

        assert_eq!(mine.status, 200);
        assert_eq!(mine.body.as_ref().unwrap()["quests"], json!([]));
        assert_eq!(mine.body.as_ref().unwrap()["excluded_quests"], json!([]));
        assert_eq!(claimed.body, Some(json!({ "quests": [] })));
        assert_eq!(decisions.body.as_ref().unwrap()["decisions"], json!([]));
        assert_eq!(fetched_decisions.body, decisions.body);
    }

    #[test]
    fn every_other_quest_call_is_answered_without_discord() {
        for (method, path) in [
            (Method::GET, "/api/v9/quests/decision"),
            (Method::GET, "/api/v9/quests/earned-decision"),
            (Method::POST, "/api/v9/quests/123/enroll"),
            (Method::POST, "/api/v9/quests/123/video-progress"),
            (Method::GET, "/api/v9/quests/preview"),
        ] {
            assert_eq!(answer(method, path).status, 404);
        }
    }

    #[test]
    fn other_routes_and_events_are_left_alone() {
        let session = Session::default();
        let mut status = Dispatch::new("QUESTS_USER_STATUS_UPDATE", Some(4), json!({}));

        assert!(!HideQuests.wants_request(&head(Method::GET, "/api/v9/users/@me")));
        assert!(!HideQuests.wants_request(&head(Method::GET, "/api/v9/questsx")));
        assert!(!HideQuests.wants_dispatch("MESSAGE_CREATE"));
        assert!(HideQuests.wants_dispatch("QUEST_PREVIEW_UPDATE"));
        assert_eq!(
            HideQuests.on_dispatch(context(&session), &mut status),
            DispatchFlow::Drop
        );
    }
}
