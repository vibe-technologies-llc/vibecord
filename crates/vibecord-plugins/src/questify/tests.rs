use vibecord_plugin_api::{ChatInvocation, Fetch, FetchResponse, FetchTarget, Session};

use super::{model::*, settings::STATUS_COMMAND, *};
use crate::testing::{
    NOW, Queued, configured, context, fetches, head, notices, queued, reconfigure, saved, timers,
};

const ACCOUNT: u64 = 42;

fn quest(id: u64, name: &str, reward: u64, task: &str) -> Value {
    json!({
        "id": id.to_string(),
        "config": {
            "expires_at": "2099-01-01T00:00:00+00:00",
            "messages": { "quest_name": name, "game_title": format!("{name} Game"), "game_publisher": "Publisher" },
            "rewards_config": { "rewards": [{ "type": reward, "messages": { "name": "700 Orbs" } }] },
            "task_config_v2": { "join_operator": "or", "tasks": { task: { "type": task, "target": 900 } } },
        },
        "user_status": null,
    })
}

fn listing(quests: Vec<Value>) -> Value {
    json!({ "quests": quests, "excluded_quests": [] })
}

fn session() -> Session {
    Session {
        user_id: Some(Snowflake(ACCOUNT)),
        ..Session::default()
    }
}

fn respond(plugin: &mut Questify, body: Value) -> Value {
    let session = session();
    let mut response = RestResponse {
        status: 200,
        body: Some(body),
    };
    let mine = head(Method::GET, "/api/v9/quests/@me");

    assert!(plugin.wants_response(&mine));

    plugin.on_response(context(&session), &mine, &mut response);

    response.body.unwrap()
}

fn names(body: &Value) -> Vec<&str> {
    body["quests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|quest| quest["config"]["messages"]["quest_name"].as_str().unwrap())
        .collect()
}

#[test]
fn answers_the_promo_placements_with_none() {
    let session = Session::default();
    let mut plugin = Questify::default();
    let mut request = RestRequest {
        head: head(Method::GET, "/api/v9/quests/get-decisions"),
        body: None,
    };

    assert!(plugin.wants_request(&request.head));
    assert!(!plugin.wants_request(&head(Method::GET, "/api/v9/quests/@me")));

    let RequestFlow::Respond(answer) = plugin.on_request(context(&session), &mut request) else {
        panic!("the placement request reached Discord");
    };

    assert_eq!(answer.body.unwrap()["decisions"], json!([]));
    assert!(
        !configured(Questify::default(), json!({ "hide_promos": false }))
            .wants_request(&request.head)
    );
}

#[test]
fn hides_quests_by_reward_task_and_term() {
    let mut plugin = configured(
        Questify::default(),
        json!({ "hidden_rewards": ["orbs"], "hidden_tasks": ["video"], "hidden_terms": "game:blocked, publisher:nobody" }),
    );
    let body = listing(vec![
        quest(1, "Orb Quest", ORBS, "PLAY_ON_DESKTOP"),
        quest(2, "Video Quest", COLLECTIBLE, "WATCH_VIDEO"),
        quest(3, "Blocked", COLLECTIBLE, "PLAY_ON_DESKTOP"),
        quest(4, "Kept", COLLECTIBLE, "PLAY_ON_DESKTOP"),
    ]);

    let filtered = respond(&mut plugin, body);

    assert_eq!(names(&filtered), vec!["Kept"]);
    assert_eq!(filtered["excluded_quests"], json!([]));
}

#[test]
fn keeps_quests_already_in_progress_unless_claimed_ones_are_hidden() {
    let mut started = quest(1, "Started", ORBS, "WATCH_VIDEO");
    let mut claimed = quest(2, "Claimed", COLLECTIBLE, "PLAY_ON_DESKTOP");
    let mut ended = quest(3, "Ended", COLLECTIBLE, "PLAY_ON_DESKTOP");

    started["user_status"] = json!({ "progress": { "WATCH_VIDEO": { "value": 30 } } });
    claimed["user_status"] = json!({ "claimed_at": "2025-01-01T00:00:00+00:00" });
    ended["config"]["expires_at"] = json!("2020-01-01T00:00:00+00:00");

    let relevance = configured(
        Questify::default(),
        json!({ "hidden_rewards": ["orbs"], "hidden_tasks": ["play"] }),
    );
    let status = configured(
        Questify::default(),
        json!({ "hide_claimed": true, "hide_expired": true }),
    );
    let body = listing(vec![started, claimed, ended]);

    assert_eq!(
        names(&respond(&mut { relevance }, body.clone())),
        vec!["Started", "Claimed"]
    );
    assert_eq!(names(&respond(&mut { status }, body)), vec!["Started"]);
}

#[test]
fn a_quest_needing_every_task_is_hidden_by_any_hidden_task() {
    let mut both = quest(1, "Both", COLLECTIBLE, "PLAY_ON_DESKTOP");

    both["config"]["task_config_v2"] = json!({
        "join_operator": "and",
        "tasks": { "PLAY_ON_DESKTOP": { "type": "PLAY_ON_DESKTOP" }, "WATCH_VIDEO": { "type": "WATCH_VIDEO" } },
    });

    let mut either = both.clone();

    either["id"] = json!("2");
    either["config"]["messages"]["quest_name"] = json!("Either");
    either["config"]["task_config_v2"]["join_operator"] = json!("or");

    let mut plugin = configured(Questify::default(), json!({ "hidden_tasks": ["video"] }));

    assert_eq!(
        names(&respond(&mut plugin, listing(vec![both, either]))),
        vec!["Either"]
    );
}

#[test]
fn tells_about_new_quests_after_the_first_listing() {
    let mut plugin = configured(Questify::default(), json!({ "hidden_rewards": ["orbs"] }));

    respond(
        &mut plugin,
        listing(vec![quest(1, "Old", COLLECTIBLE, "PLAY_ON_DESKTOP")]),
    );

    assert!(notices(&mut plugin).is_empty());

    respond(
        &mut plugin,
        listing(vec![
            quest(1, "Old", COLLECTIBLE, "PLAY_ON_DESKTOP"),
            quest(2, "Fresh", COLLECTIBLE, "PLAY_ON_DESKTOP"),
            quest(3, "Hidden", ORBS, "PLAY_ON_DESKTOP"),
        ]),
    );

    assert_eq!(
        notices(&mut plugin),
        vec![Notice::new("New quest", "Fresh: 700 Orbs")]
    );
}

#[test]
fn remembers_seen_quests_across_launches() {
    let mut plugin = Questify::default();

    respond(
        &mut plugin,
        listing(vec![quest(1, "Old", COLLECTIBLE, "PLAY_ON_DESKTOP")]),
    );

    let saved = saved(&mut plugin).unwrap();
    let mut relaunched = Questify::default();

    relaunched.restore(&saved);
    respond(
        &mut relaunched,
        listing(vec![
            quest(1, "Old", COLLECTIBLE, "PLAY_ON_DESKTOP"),
            quest(2, "New", ORBS, "WATCH_VIDEO"),
        ]),
    );

    assert_eq!(
        notices(&mut relaunched),
        vec![Notice::new("New quest", "New: 700 Orbs")]
    );
}

#[test]
fn looks_for_quests_in_the_background_once_per_interval() {
    let session = session();
    let mut plugin = configured(Questify::default(), json!({ "fetch_minutes": 10 }));
    let mut message = Dispatch::new(FETCH_TRIGGER, Some(1), json!({}));
    let later = |minutes: i64| HookContext {
        session: &session,
        now: Timestamp::from_unix_millis(NOW.unix_millis + minutes * MILLIS_PER_MINUTE),
    };

    assert!(plugin.wants_dispatch(FETCH_TRIGGER));

    plugin.on_dispatch(later(0), &mut message);
    plugin.on_dispatch(later(5), &mut message);

    let sent = queued(&mut plugin);

    assert_eq!((sent.count, sent.fetches.len()), (1, 1));

    plugin.on_dispatch(later(10), &mut message);

    assert_eq!(plugin.take_effects().len(), 1);
    assert!(
        !configured(Questify::default(), json!({ "fetch_minutes": 0 }))
            .wants_dispatch(FETCH_TRIGGER)
    );
}

#[test]
fn a_background_listing_notifies_without_rewriting_anything() {
    let session = session();
    let mut plugin = Questify::default();

    respond(&mut plugin, listing(vec![]));
    plugin.take_effects();

    let body =
        serde_json::to_vec(&listing(vec![quest(9, "Background", NITRO, "WATCH_VIDEO")])).unwrap();
    let fetched = [Fetched {
        fetch: Fetch::discord(Method::GET, "/quests/@me").tagged(FETCH_TAG),
        result: Ok(FetchResponse {
            status: 200,
            content_type: Some("application/json".into()),
            body,
        }),
    }];

    assert!(
        plugin
            .on_background_fetched(context(&session), &fetched)
            .is_empty()
    );
    assert_eq!(
        notices(&mut plugin),
        vec![Notice::new("New quest", "Background: 700 Orbs")]
    );
}
fn context_at(session: &Session, millis: i64) -> HookContext<'_> {
    HookContext {
        session,
        now: Timestamp::from_unix_millis(NOW.unix_millis + millis),
    }
}

fn with_task(mut value: Value, task: &str, target: u64) -> Value {
    value["config"]["task_config_v2"]["tasks"][task]["target"] = json!(target);

    value
}

fn configured_quest(id: u64, reward: u64, task: &str, target: u64) -> Value {
    with_task(quest(id, "Test Quest", reward, task), task, target)
}

fn fetched(fetch: Fetch, status: u16, body: Value) -> Fetched {
    let bytes = if body.is_null() {
        Vec::new()
    } else {
        body.to_string().into_bytes()
    };

    Fetched {
        fetch,
        result: Ok(FetchResponse {
            status,
            content_type: Some("application/json".into()),
            body: bytes,
        }),
    }
}

fn deliver(plugin: &mut Questify, fetch: Fetch, status: u16, body: Value) {
    deliver_at(plugin, fetch, status, body, NOW);
}

fn deliver_at(plugin: &mut Questify, fetch: Fetch, status: u16, body: Value, now: Timestamp) {
    let session = session();
    let context_at = HookContext {
        session: &session,
        now,
    };

    plugin.on_background_fetched(context_at, &[fetched(fetch, status, body)]);
}

fn discord_route(fetch: &Fetch) -> &str {
    match &fetch.target {
        FetchTarget::Discord { route } => route,
        other => panic!("expected a Discord fetch, got {other:?}"),
    }
}

fn web_url(fetch: &Fetch) -> &str {
    match &fetch.target {
        FetchTarget::Web { url } => url,
        other => panic!("expected a web fetch, got {other:?}"),
    }
}

fn effect_after(plugin: &mut Questify) -> Option<u64> {
    timers(plugin).first().copied()
}

#[test]
fn auto_completes_a_video_quest_from_enrollment_to_notice() {
    let session = session();
    let mut plugin = configured(
        Questify::default(),
        json!({
            "auto_enroll_quests": true,
            "auto_complete_quests": true,
            "auto_complete_rewards": ["orbs"],
            "auto_complete_tasks": ["watch-video"],
            "complete_video_quests_quicker": true,
            "stagger_sequential_auto_completes": false,
        }),
    );

    respond(
        &mut plugin,
        listing(vec![configured_quest(1, ORBS, "WATCH_VIDEO", 30)]),
    );

    let sent = fetches(&mut plugin);

    assert_eq!(sent.len(), 1);
    assert_eq!(discord_route(&sent[0]), "/quests/1/enroll");
    assert_eq!(sent[0].method, Method::POST);
    assert_eq!(sent[0].body.as_ref().unwrap()["location"], json!(11));

    deliver(
        &mut plugin,
        sent.into_iter().next().unwrap(),
        200,
        json!({ "enrolled_at": "2025-12-10T20:43:20Z" }),
    );

    let sent = fetches(&mut plugin);

    assert_eq!(sent.len(), 1);
    assert_eq!(discord_route(&sent[0]), "/quests/1/video-progress");
    assert_eq!(sent[0].body.as_ref().unwrap()["timestamp"], json!(30));
    assert_eq!(sent[0].body.as_ref().unwrap()["stack_trace"], json!(""));

    deliver(
        &mut plugin,
        sent.into_iter().next().unwrap(),
        200,
        json!({ "completed_at": "2025-12-10T20:53:20Z", "claimed_at": null }),
    );

    assert_eq!(
        notices(&mut plugin),
        vec![Notice::new(
            "Quest Completed!",
            "The TEST Quest has completed."
        )]
    );
    assert!(fetches(&mut plugin).is_empty());

    let _ = session;
}

#[test]
fn auto_enrollment_alone_does_not_queue_auto_completion() {
    let mut plugin = configured(
        Questify::default(),
        json!({
            "auto_enroll_quests": true,
            "auto_complete_quests": false,
            "auto_complete_rewards": ["orbs"],
            "auto_complete_tasks": ["watch-video"],
        }),
    );

    respond(
        &mut plugin,
        listing(vec![configured_quest(1, ORBS, "WATCH_VIDEO", 30)]),
    );

    let sent = fetches(&mut plugin);

    assert_eq!(sent.len(), 1);
    assert_eq!(discord_route(&sent[0]), "/quests/1/enroll");

    deliver(
        &mut plugin,
        sent.into_iter().next().unwrap(),
        200,
        json!({ "enrolled_at": "2025-12-10T20:53:20Z" }),
    );

    assert!(fetches(&mut plugin).is_empty());
}

fn enrolled(mut value: Value) -> Value {
    value["user_status"] = json!({ "enrolled_at": "2025-12-10T20:53:20Z" });

    value
}

fn enrolled_play_quest(id: u64, reward: u64) -> Value {
    let mut value = enrolled(configured_quest(id, reward, "PLAY_ON_DESKTOP", 120));

    value["config"]["task_config_v2"]["tasks"]["PLAY_ON_DESKTOP"]["applications"] =
        json!([{ "id": "99" }]);

    value
}

fn routes(sent: &[Fetch]) -> Vec<&str> {
    sent.iter().map(discord_route).collect()
}

#[test]
fn only_matching_reward_and_task_combinations_are_processed() {
    for (rewards, tasks) in [
        (json!([]), json!([])),
        (json!(["in-game"]), json!(["play-on-desktop"])),
        (json!(["orbs"]), json!(["watch-video"])),
        (json!(["orbs"]), json!([])),
    ] {
        let mut plugin = configured(
            Questify::default(),
            json!({
                "auto_complete_quests": true,
                "auto_complete_rewards": rewards,
                "auto_complete_tasks": tasks,
            }),
        );

        respond(&mut plugin, listing(vec![enrolled_play_quest(1, ORBS)]));

        assert!(fetches(&mut plugin).is_empty(), "{rewards} {tasks}");
    }

    let mut plugin = configured(
        Questify::default(),
        json!({
            "auto_complete_quests": true,
            "auto_complete_rewards": ["orbs"],
        }),
    );

    respond(&mut plugin, listing(vec![enrolled_play_quest(1, ORBS)]));

    assert_eq!(routes(&fetches(&mut plugin)), ["/quests/1/heartbeat"]);
}

#[test]
fn auto_completion_without_auto_enrolment_leaves_unaccepted_quests_alone() {
    let mut plugin = configured(
        Questify::default(),
        json!({
            "auto_complete_quests": true,
            "stagger_sequential_auto_completes": false,
        }),
    );

    respond(
        &mut plugin,
        listing(vec![
            configured_quest(1, ORBS, "WATCH_VIDEO", 30),
            enrolled_play_quest(2, ORBS),
        ]),
    );

    assert_eq!(routes(&fetches(&mut plugin)), ["/quests/2/heartbeat"]);
}

#[test]
fn a_hidden_task_is_never_completed_even_on_a_quest_in_progress() {
    let mut either = enrolled_play_quest(1, ORBS);

    either["config"]["task_config_v2"]["tasks"]["WATCH_VIDEO"] =
        json!({ "type": "WATCH_VIDEO", "target": 30 });
    either["user_status"]["progress"] = json!({ "WATCH_VIDEO": { "value": 3 } });

    let mut plugin = configured(
        Questify::default(),
        json!({
            "hidden_tasks": ["video"],
            "auto_complete_quests": true,
            "stagger_sequential_auto_completes": false,
        }),
    );

    respond(&mut plugin, listing(vec![either]));

    assert_eq!(routes(&fetches(&mut plugin)), ["/quests/1/heartbeat"]);

    let mut plugin = configured(
        Questify::default(),
        json!({
            "hidden_rewards": ["orbs"],
            "auto_enroll_quests": true,
            "auto_complete_quests": true,
        }),
    );
    let mut started = enrolled_play_quest(2, ORBS);

    started["user_status"]["progress"] = json!({ "PLAY_ON_DESKTOP": { "value": 3 } });

    let body = respond(
        &mut plugin,
        listing(vec![started, configured_quest(3, ORBS, "WATCH_VIDEO", 30)]),
    );

    assert_eq!(names(&body), ["Test Quest"]);
    assert!(fetches(&mut plugin).is_empty());
}

#[test]
fn turning_auto_completion_off_stops_a_running_entry() {
    let enabled = json!({
        "auto_complete_quests": true,
        "stagger_sequential_auto_completes": false,
    });
    let mut plugin = configured(Questify::default(), enabled.clone());

    respond(&mut plugin, listing(vec![enrolled_play_quest(1, ORBS)]));

    let beat = fetches(&mut plugin).remove(0);

    reconfigure(&mut plugin, json!({}));
    deliver(&mut plugin, beat, 200, json!({ "progress": {} }));

    assert!(fetches(&mut plugin).is_empty());

    reconfigure(&mut plugin, enabled);
    respond(&mut plugin, listing(vec![enrolled_play_quest(1, ORBS)]));

    assert_eq!(routes(&fetches(&mut plugin)), ["/quests/1/heartbeat"]);
}

#[test]
fn unticking_a_reward_stops_its_entries_and_keeps_the_rest() {
    let session = session();
    let mut plugin = configured(
        Questify::default(),
        json!({
            "auto_complete_quests": true,
            "auto_complete_quests_simultaneously": true,
        }),
    );

    respond(
        &mut plugin,
        listing(vec![
            enrolled_play_quest(1, ORBS),
            enrolled_play_quest(2, NITRO),
        ]),
    );

    let mut beats = fetches(&mut plugin);

    plugin.on_timer(context_at(&session, 1_000));
    beats.extend(fetches(&mut plugin));

    assert_eq!(
        routes(&beats),
        ["/quests/1/heartbeat", "/quests/2/heartbeat"]
    );

    reconfigure(
        &mut plugin,
        json!({
            "auto_complete_quests": true,
            "auto_complete_quests_simultaneously": true,
            "auto_complete_rewards": ["nitro"],
        }),
    );

    let second = beats.remove(1);
    let first = beats.remove(0);

    deliver(&mut plugin, first, 200, json!({ "progress": {} }));

    assert!(fetches(&mut plugin).is_empty());

    deliver(&mut plugin, second, 200, json!({ "progress": {} }));

    assert!(effect_after(&mut plugin).is_some());
}

#[test]
fn hiding_non_auto_completable_quests_waits_for_auto_completion() {
    let mut plugin = configured(
        Questify::default(),
        json!({
            "auto_complete_quests": false,
            "hide_non_auto_completable_quests": true,
        }),
    );

    let body = respond(
        &mut plugin,
        listing(vec![configured_quest(1, ORBS, "STREAM_ON_DESKTOP", 30)]),
    );

    assert_eq!(names(&body), ["Test Quest"]);
}

#[test]
fn a_play_quest_heartbeats_until_target_then_sends_terminal() {
    let session = session();
    let mut value = configured_quest(1, ORBS, "PLAY_ON_DESKTOP", 120);

    value["config"]["task_config_v2"]["tasks"]["PLAY_ON_DESKTOP"]["applications"] =
        json!([{ "id": "99" }]);
    value["user_status"] = json!({
        "enrolled_at": "2025-12-10T20:53:20Z",
        "progress": { "PLAY_ON_DESKTOP": { "value": 0 } },
    });

    let mut plugin = configured(
        Questify::default(),
        json!({
            "auto_complete_quests": true,
            "auto_complete_rewards": ["orbs"],
            "auto_complete_tasks": ["play-on-desktop"],
            "stagger_sequential_auto_completes": false,
        }),
    );

    respond(&mut plugin, listing(vec![value]));

    let sent = fetches(&mut plugin);

    assert_eq!(sent.len(), 1);
    assert_eq!(discord_route(&sent[0]), "/quests/1/heartbeat");
    assert_eq!(
        sent[0].body.as_ref().unwrap()["application_id"],
        json!("99")
    );
    assert_eq!(sent[0].body.as_ref().unwrap()["terminal"], json!(false));

    let now = Timestamp::from_unix_millis(NOW.unix_millis);

    deliver_at(
        &mut plugin,
        sent.into_iter().next().unwrap(),
        200,
        json!({ "progress": { "PLAY_ON_DESKTOP": { "value": 65 } } }),
        now,
    );

    assert_eq!(effect_after(&mut plugin), Some(56_000));

    plugin.on_timer(context_at(&session, 56_000));

    let later = Timestamp::from_unix_millis(NOW.unix_millis + 56_000);
    let sent = fetches(&mut plugin);

    assert_eq!(sent.len(), 1);
    assert_eq!(discord_route(&sent[0]), "/quests/1/heartbeat");
    assert_eq!(sent[0].body.as_ref().unwrap()["terminal"], json!(false));

    deliver_at(
        &mut plugin,
        sent.into_iter().next().unwrap(),
        200,
        json!({ "progress": { "PLAY_ON_DESKTOP": { "value": 120 } }, "completed_at": null }),
        later,
    );

    let sent = fetches(&mut plugin);

    assert_eq!(sent.len(), 1);
    assert_eq!(discord_route(&sent[0]), "/quests/1/heartbeat");
    assert_eq!(sent[0].body.as_ref().unwrap()["terminal"], json!(true));

    deliver_at(
        &mut plugin,
        sent.into_iter().next().unwrap(),
        200,
        json!({ "progress": { "PLAY_ON_DESKTOP": { "value": 120 } }, "completed_at": "2025-12-10T20:54:16Z" }),
        later,
    );

    assert_eq!(
        notices(&mut plugin),
        vec![Notice::new(
            "Quest Completed!",
            "The TEST Quest has completed."
        )]
    );
}

#[test]
fn completes_an_achievement_quest_through_discordsays_and_cleans_up_the_grant() {
    let mut value = configured_quest(1, ORBS, "ACHIEVEMENT_IN_ACTIVITY", 300);

    value["config"]["task_config_v2"]["tasks"]["ACHIEVEMENT_IN_ACTIVITY"]["applications"] =
        json!([{ "id": "99" }]);
    value["user_status"] = json!({ "enrolled_at": "2025-12-10T20:53:20Z" });

    let mut plugin = configured(
        Questify::default(),
        json!({
            "auto_complete_quests": true,
            "auto_complete_rewards": ["orbs"],
            "auto_complete_tasks": ["achievement-in-activity"],
            "stagger_sequential_auto_completes": false,
        }),
    );

    respond(&mut plugin, listing(vec![value]));

    let sent = fetches(&mut plugin);

    assert_eq!(sent.len(), 1);
    assert_eq!(discord_route(&sent[0]), "/oauth2/tokens");

    deliver(
        &mut plugin,
        sent.into_iter().next().unwrap(),
        200,
        json!([]),
    );

    let sent = fetches(&mut plugin);

    assert_eq!(sent.len(), 1);
    assert!(discord_route(&sent[0]).starts_with("/oauth2/authorize?client_id=99"));
    assert!(discord_route(&sent[0]).contains("scope=identify%20applications.entitlements"));
    assert_eq!(sent[0].body.as_ref().unwrap()["authorize"], json!(true));

    deliver(
        &mut plugin,
        sent.into_iter().next().unwrap(),
        200,
        json!({ "location": "https://discord.com/oauth2/authorized?code=abc123&state=" }),
    );

    let sent = fetches(&mut plugin);

    assert_eq!(sent.len(), 1);
    assert_eq!(discord_route(&sent[0]), "/applications/99/proxy-tickets");
    assert_eq!(sent[0].body.as_ref().unwrap(), &json!({}));

    deliver(
        &mut plugin,
        sent.into_iter().next().unwrap(),
        200,
        json!({ "ticket": "tick+et/=" }),
    );

    let sent = fetches(&mut plugin);

    assert_eq!(sent.len(), 1);
    assert_eq!(
        web_url(&sent[0]),
        "https://99.discordsays.com/.proxy/acf/authorize"
    );
    assert_eq!(sent[0].body.as_ref().unwrap()["code"], json!("abc123"));
    assert!(!sent[0].follow_redirects);
    assert!(
        sent[0]
            .headers
            .contains(&("X-Auth-Token".into(), "".into()))
    );
    assert!(
        sent[0]
            .headers
            .iter()
            .any(|(name, value)| name == "Referer"
                && value == "https://99.discordsays.com/?instance_id=example-cl-instance&platform=desktop&discord_proxy_ticket=tick%2Bet%2F%3D")
    );

    deliver(
        &mut plugin,
        sent.into_iter().next().unwrap(),
        200,
        json!({ "token": "jwt" }),
    );

    let sent = fetches(&mut plugin);

    assert_eq!(sent.len(), 1);
    assert_eq!(
        web_url(&sent[0]),
        "https://99.discordsays.com/.proxy/acf/quest/progress"
    );
    assert_eq!(
        sent[0].body.as_ref().unwrap(),
        &json!({ "progress": 300, "quest_id": "1" })
    );
    assert!(
        sent[0]
            .headers
            .contains(&("X-Auth-Token".into(), "jwt".into()))
    );

    deliver(
        &mut plugin,
        sent.into_iter().next().unwrap(),
        200,
        json!({ "status": "ok" }),
    );

    let sent = fetches(&mut plugin);

    assert_eq!(sent.len(), 1);
    assert_eq!(discord_route(&sent[0]), "/oauth2/tokens");

    deliver(
        &mut plugin,
        sent.into_iter().next().unwrap(),
        200,
        json!([{ "id": "55", "application": { "id": "99" } }]),
    );

    let sent = fetches(&mut plugin);

    assert_eq!(sent.len(), 1);
    assert_eq!(discord_route(&sent[0]), "/oauth2/tokens/55");
    assert_eq!(sent[0].method, Method::DELETE);

    deliver(
        &mut plugin,
        sent.into_iter().next().unwrap(),
        204,
        Value::Null,
    );

    assert!(fetches(&mut plugin).is_empty());
}

#[test]
fn stopping_an_achievement_quest_still_removes_the_grant_it_made() {
    let session = session();
    let mut value = enrolled(configured_quest(1, ORBS, "ACHIEVEMENT_IN_ACTIVITY", 300));

    value["config"]["task_config_v2"]["tasks"]["ACHIEVEMENT_IN_ACTIVITY"]["applications"] =
        json!([{ "id": "99" }]);

    let mut plugin = configured(
        Questify::default(),
        json!({
            "auto_complete_quests": true,
            "stagger_sequential_auto_completes": false,
        }),
    );

    respond(&mut plugin, listing(vec![value]));

    let check = fetches(&mut plugin).remove(0);

    deliver(&mut plugin, check, 200, json!([]));

    let authorize = fetches(&mut plugin).remove(0);

    deliver(
        &mut plugin,
        authorize,
        200,
        json!({ "location": "https://discord.com/oauth2/authorized?code=abc123&state=" }),
    );

    let ticket = fetches(&mut plugin).remove(0);

    reconfigure(&mut plugin, json!({}));
    deliver(&mut plugin, ticket, 200, json!({ "ticket": "t" }));

    let lookup = fetches(&mut plugin);

    assert_eq!(routes(&lookup), ["/oauth2/tokens"]);

    deliver(
        &mut plugin,
        lookup.into_iter().next().unwrap(),
        200,
        json!([{ "id": "55", "application": { "id": "99" } }]),
    );

    let delete = fetches(&mut plugin);

    assert_eq!(routes(&delete), ["/oauth2/tokens/55"]);
    assert_eq!(delete[0].method, Method::DELETE);

    deliver(
        &mut plugin,
        delete.into_iter().next().unwrap(),
        204,
        Value::Null,
    );
    plugin.on_timer(context_at(&session, 60_000));

    assert!(fetches(&mut plugin).is_empty());
}

#[test]
fn an_existing_oauth_grant_is_kept_after_an_achievement_quest() {
    let mut value = configured_quest(1, ORBS, "ACHIEVEMENT_IN_ACTIVITY", 300);

    value["config"]["task_config_v2"]["tasks"]["ACHIEVEMENT_IN_ACTIVITY"]["applications"] =
        json!([{ "id": "99" }]);
    value["user_status"] = json!({ "enrolled_at": "2025-12-10T20:53:20Z" });

    let mut plugin = configured(
        Questify::default(),
        json!({
            "auto_complete_quests": true,
            "auto_complete_rewards": ["orbs"],
            "auto_complete_tasks": ["achievement-in-activity"],
            "stagger_sequential_auto_completes": false,
        }),
    );

    respond(&mut plugin, listing(vec![value]));

    let sent = fetches(&mut plugin);

    deliver(
        &mut plugin,
        sent.into_iter().next().unwrap(),
        200,
        json!([{ "id": "55", "application": { "id": "99" } }]),
    );

    let sent = fetches(&mut plugin);

    deliver(
        &mut plugin,
        sent.into_iter().next().unwrap(),
        200,
        json!({ "location": "https://discord.com/oauth2/authorized?code=abc123" }),
    );

    let sent = fetches(&mut plugin);

    deliver(
        &mut plugin,
        sent.into_iter().next().unwrap(),
        200,
        json!({ "ticket": "ticket" }),
    );

    let sent = fetches(&mut plugin);

    deliver(
        &mut plugin,
        sent.into_iter().next().unwrap(),
        200,
        json!({ "token": "jwt" }),
    );

    let sent = fetches(&mut plugin);

    deliver(
        &mut plugin,
        sent.into_iter().next().unwrap(),
        200,
        json!({ "status": "ok" }),
    );

    assert!(fetches(&mut plugin).is_empty());
}

#[test]
fn a_mobile_video_quest_is_offered_a_desktop_task_when_enabled() {
    let mut value = configured_quest(1, ORBS, "WATCH_VIDEO_ON_MOBILE", 30);

    value["user_status"] = json!({ "enrolled_at": "2025-12-10T20:53:20Z" });

    let mut plugin = configured(
        Questify::default(),
        json!({
            "auto_complete_quests": false,
            "make_mobile_video_quests_desktop_compatible": true,
        }),
    );

    let body = respond(&mut plugin, listing(vec![value]));
    let tasks = &body["quests"][0]["config"]["task_config_v2"]["tasks"];

    assert_eq!(tasks["WATCH_VIDEO"]["type"], json!("WATCH_VIDEO"));
    assert_eq!(tasks["WATCH_VIDEO"]["target"], json!(30));
    assert_eq!(
        tasks["WATCH_VIDEO_ON_MOBILE"]["type"],
        json!("WATCH_VIDEO_ON_MOBILE")
    );
}

#[test]
fn non_auto_completable_quests_are_hidden_when_asked() {
    let mut plugin = configured(
        Questify::default(),
        json!({
            "auto_complete_quests": true,
            "auto_complete_rewards": ["orbs"],
            "auto_complete_tasks": ["watch-video"],
            "hide_non_auto_completable_quests": true,
        }),
    );

    let body = respond(
        &mut plugin,
        listing(vec![
            configured_quest(1, ORBS, "WATCH_VIDEO", 30),
            configured_quest(2, ORBS, "PLAY_ON_DESKTOP", 30),
            {
                let mut started = configured_quest(3, ORBS, "PLAY_ON_DESKTOP", 30);

                started["user_status"] = json!({
                    "progress": { "PLAY_ON_DESKTOP": { "value": 1 } },
                });

                started
            },
        ]),
    );

    assert_eq!(names(&body), vec!["Test Quest", "Test Quest"]);
}

#[test]
fn a_completed_quest_event_notifies_once() {
    let session = session();
    let mut plugin = configured(
        Questify::default(),
        json!({ "notify_quest_complete": true }),
    );

    respond(
        &mut plugin,
        listing(vec![configured_quest(1, ORBS, "WATCH_VIDEO", 30)]),
    );
    plugin.take_effects();

    let mut event = Dispatch::new(
        "QUESTS_USER_STATUS_UPDATE",
        Some(1),
        json!({
            "quest_id": "1",
            "user_status": {
                "quest_id": "1",
                "completed_at": "2025-12-10T20:53:20Z",
                "claimed_at": null,
            },
        }),
    );

    plugin.on_dispatch(context(&session), &mut event);

    assert_eq!(
        notices(&mut plugin),
        vec![Notice::new(
            "Quest Completed!",
            "The TEST Quest has completed."
        )]
    );

    let mut duplicate = event.clone();

    plugin.on_dispatch(context(&session), &mut duplicate);

    assert!(notices(&mut plugin).is_empty());
}

#[test]
fn an_interrupted_video_completion_resumes_from_saved_state() {
    let mut value = configured_quest(1, ORBS, "WATCH_VIDEO", 30);

    value["user_status"] = json!({ "enrolled_at": "2025-12-10T20:43:20Z" });

    let settings = json!({
        "auto_complete_quests": true,
        "auto_complete_rewards": ["orbs"],
        "auto_complete_tasks": ["watch-video"],
        "complete_video_quests_quicker": true,
        "resume_interrupted_quests": true,
        "stagger_sequential_auto_completes": false,
    });
    let mut plugin = configured(Questify::default(), settings.clone());

    respond(&mut plugin, listing(vec![value.clone()]));

    let saved = queued(&mut plugin)
        .saves
        .into_iter()
        .next()
        .expect("the active completion is saved");

    assert_eq!(saved["version"], json!(2));
    assert!(
        saved["resume"][ACCOUNT.to_string()]["quest_ids"]
            .as_array()
            .unwrap()
            .contains(&json!("1"))
    );

    let mut relaunched = configured(Questify::default(), settings);

    relaunched.restore(&saved);
    respond(&mut relaunched, listing(vec![value]));

    let sent = fetches(&mut relaunched);

    assert_eq!(sent.len(), 1);
    assert_eq!(discord_route(&sent[0]), "/quests/1/video-progress");
}

#[test]
fn a_quick_video_completion_walks_progress_to_the_target() {
    let session = session();
    let mut value = configured_quest(1, ORBS, "WATCH_VIDEO", 30);

    value["user_status"] = json!({ "enrolled_at": "2025-12-10T20:53:16Z" });

    let mut plugin = configured(
        Questify::default(),
        json!({
            "auto_complete_quests": true,
            "auto_complete_rewards": ["orbs"],
            "auto_complete_tasks": ["watch-video"],
            "complete_video_quests_quicker": true,
            "stagger_sequential_auto_completes": false,
        }),
    );

    plugin.take_effects();

    respond(&mut plugin, listing(vec![value]));

    let mut now = NOW;
    let mut completed = false;

    for _ in 0..200 {
        let Queued {
            fetches: sent,
            timers,
            ..
        } = queued(&mut plugin);

        for fetch in sent {
            assert_eq!(discord_route(&fetch), "/quests/1/video-progress");

            let timestamp = fetch.body.as_ref().unwrap()["timestamp"].as_f64().unwrap();

            assert!(timestamp <= 30.0);

            let done = timestamp >= 30.0;

            deliver_at(
                &mut plugin,
                fetch,
                200,
                if done {
                    json!({ "completed_at": "2025-12-10T20:53:20Z", "claimed_at": null })
                } else {
                    json!({})
                },
                now,
            );
            completed = done;
        }

        if completed {
            break;
        }

        let Some(after_millis) = timers.into_iter().min() else {
            continue;
        };

        now = Timestamp::from_unix_millis(now.unix_millis + after_millis as i64);
        plugin.on_timer(HookContext {
            session: &session,
            now,
        });
    }

    assert!(completed);
    assert_eq!(
        notices(&mut plugin),
        vec![Notice::new(
            "Quest Completed!",
            "The TEST Quest has completed."
        )]
    );
}

#[test]
fn a_rate_limited_enrollment_waits_out_retry_after() {
    let session = session();
    let mut plugin = configured(
        Questify::default(),
        json!({
            "auto_enroll_quests": true,
            "auto_complete_rewards": [],
            "auto_complete_tasks": [],
            "stagger_sequential_auto_completes": false,
        }),
    );

    plugin.take_effects();

    respond(
        &mut plugin,
        listing(vec![configured_quest(1, ORBS, "WATCH_VIDEO", 30)]),
    );

    let sent = fetches(&mut plugin);

    assert_eq!(sent.len(), 1);
    assert_eq!(discord_route(&sent[0]), "/quests/1/enroll");

    deliver(
        &mut plugin,
        sent.into_iter().next().unwrap(),
        429,
        json!({ "retry_after": 5.0, "global": false }),
    );

    assert_eq!(effect_after(&mut plugin), Some(5_000));

    plugin.on_timer(context_at(&session, 5_000));

    let sent = fetches(&mut plugin);

    assert_eq!(sent.len(), 1);
    assert_eq!(discord_route(&sent[0]), "/quests/1/enroll");
}

#[test]
fn three_enrollment_failures_stop_the_batch() {
    let session = session();
    let mut plugin = configured(
        Questify::default(),
        json!({
            "auto_enroll_quests": true,
            "stagger_sequential_auto_completes": false,
        }),
    );

    plugin.take_effects();

    let quests = (1..=4)
        .map(|id| configured_quest(id, ORBS, "WATCH_VIDEO", 30))
        .collect();

    respond(&mut plugin, listing(quests));

    let mut now = NOW;

    for attempt in 0..3 {
        let sent = fetches(&mut plugin);

        assert_eq!(sent.len(), 1, "attempt {attempt}");
        assert_eq!(
            discord_route(&sent[0]),
            format!("/quests/{}/enroll", attempt + 1)
        );

        deliver_at(
            &mut plugin,
            sent.into_iter().next().unwrap(),
            404,
            json!({ "message": "not found" }),
            now,
        );

        if attempt < 2 {
            assert_eq!(effect_after(&mut plugin), Some(1_000));

            now = Timestamp::from_unix_millis(now.unix_millis + 1_000);
            plugin.on_timer(HookContext {
                session: &session,
                now,
            });
        }
    }

    assert!(fetches(&mut plugin).is_empty());
    assert!(effect_after(&mut plugin).is_none());
}

#[test]
fn an_expired_resume_state_is_dropped() {
    let mut value = configured_quest(1, ORBS, "WATCH_VIDEO", 30);

    value["user_status"] = json!({ "enrolled_at": "2025-12-10T20:43:20Z" });

    let settings = json!({
        "auto_complete_quests": true,
        "auto_complete_rewards": ["orbs"],
        "auto_complete_tasks": ["watch-video"],
        "complete_video_quests_quicker": true,
        "resume_interrupted_quests": true,
        "stagger_sequential_auto_completes": false,
    });
    let mut plugin = configured(Questify::default(), settings.clone());

    respond(&mut plugin, listing(vec![value.clone()]));

    let saved = saved(&mut plugin).unwrap();
    let mut expired = saved.clone();

    expired["resume"][ACCOUNT.to_string()]["timestamp"] =
        json!(NOW.unix_millis - 60 * 60 * 1000 - 1);

    let mut relaunched = configured(
        Questify::default(),
        json!({
            "auto_complete_quests": false,
            "resume_interrupted_quests": true,
            "stagger_sequential_auto_completes": false,
        }),
    );

    relaunched.restore(&expired);
    respond(&mut relaunched, listing(vec![value]));

    assert!(fetches(&mut relaunched).is_empty());
}
#[test]
fn a_version_one_saved_state_still_remembers_seen_quests() {
    let mut plugin = Questify::default();

    let mut saved = json!({ "version": 1, "accounts": {} });

    saved["accounts"][ACCOUNT.to_string()] = json!(["1"]);
    plugin.restore(&saved);

    respond(
        &mut plugin,
        listing(vec![
            configured_quest(1, ORBS, "WATCH_VIDEO", 30),
            configured_quest(2, ORBS, "WATCH_VIDEO", 30),
        ]),
    );

    assert_eq!(
        notices(&mut plugin),
        vec![Notice::new("New quest", "Test Quest: 700 Orbs")]
    );
}

#[test]
fn a_mobile_video_pair_injects_the_desktop_task_and_completes_on_desktop() {
    let mut plugin = configured(
        Questify::default(),
        json!({
            "auto_enroll_quests": true,
            "auto_complete_quests": true,
            "auto_complete_rewards": ["orbs"],
            "auto_complete_tasks": ["watch-video-on-mobile"],
            "complete_video_quests_quicker": true,
            "stagger_sequential_auto_completes": false,
        }),
    );

    plugin.take_effects();

    let body = respond(
        &mut plugin,
        listing(vec![configured_quest(1, ORBS, "WATCH_VIDEO_ON_MOBILE", 30)]),
    );
    let tasks = &body["quests"][0]["config"]["task_config_v2"]["tasks"];

    assert_eq!(tasks["WATCH_VIDEO"]["type"], json!("WATCH_VIDEO"));
    assert_eq!(
        tasks["WATCH_VIDEO_ON_MOBILE"]["type"],
        json!("WATCH_VIDEO_ON_MOBILE")
    );

    let sent = fetches(&mut plugin);

    assert_eq!(sent.len(), 1);
    assert_eq!(discord_route(&sent[0]), "/quests/1/enroll");
}
#[test]
fn auto_complete_defaults_to_every_supported_pair() {
    let mut plugin = configured(
        Questify::default(),
        json!({
            "auto_enroll_quests": true,
            "auto_complete_quests": true,
            "stagger_sequential_auto_completes": false,
        }),
    );

    plugin.take_effects();

    respond(
        &mut plugin,
        listing(vec![configured_quest(1, ORBS, "PLAY_ON_DESKTOP", 30)]),
    );

    let sent = fetches(&mut plugin);

    assert_eq!(sent.len(), 1);
    assert_eq!(discord_route(&sent[0]), "/quests/1/enroll");
}

#[test]
fn auto_enrolment_takes_only_what_auto_completion_would_complete() {
    let collectible = configured_quest(1, COLLECTIBLE, "WATCH_VIDEO", 30);
    let orbs = configured_quest(2, ORBS, "WATCH_VIDEO", 30);
    let mut picky = configured(
        Questify::default(),
        json!({
            "auto_enroll_quests": true,
            "auto_complete_quests": true,
            "auto_complete_rewards": ["orbs"],
        }),
    );
    let mut every = configured(Questify::default(), json!({ "auto_enroll_quests": true }));

    respond(&mut picky, listing(vec![collectible.clone(), orbs.clone()]));
    respond(&mut every, listing(vec![collectible, orbs]));

    assert_eq!(routes(&fetches(&mut picky)), ["/quests/2/enroll"]);
    assert_eq!(routes(&fetches(&mut every)), ["/quests/1/enroll"]);
}

fn status_command(plugin: &mut Questify) -> String {
    let session = session();
    let invocation = ChatInvocation {
        command: STATUS_COMMAND,
        channel_id: Snowflake(5),
        guild_id: None,
        options: &[],
    };

    plugin
        .on_chat_command(context(&session), &invocation)
        .content
}

#[test]
fn a_started_completion_is_told_shown_on_the_quests_page_and_listed() {
    let session = session();
    let mut plugin = configured(
        Questify::default(),
        json!({
            "auto_enroll_quests": true,
            "auto_complete_quests": true,
            "auto_complete_tasks": ["watch-video"],
            "stagger_sequential_auto_completes": false,
        }),
    );

    plugin.take_effects();

    assert!(status_command(&mut plugin).contains("has not seen your quests"));

    let mut quest = configured_quest(1, ORBS, "WATCH_VIDEO", 900);

    quest["config"]["messages"]["quest_name"] = json!("Marvel Rivals Quest");

    respond(&mut plugin, listing(vec![quest]));

    let enroll = fetches(&mut plugin).remove(0);

    assert_eq!(
        status_command(&mut plugin),
        "**About to accept**\n- Marvel Rivals Quest"
    );

    let pushed = plugin.on_background_fetched(
        context(&session),
        &[fetched(
            enroll,
            200,
            json!({ "enrolled_at": "2025-12-10T20:43:20Z" }),
        )],
    );

    assert_eq!(pushed.len(), 1);
    assert_eq!(pushed[0].name, "QUESTS_USER_STATUS_UPDATE");
    assert_eq!(
        pushed[0].data["user_status"],
        json!({ "enrolled_at": "2025-12-10T20:43:20Z", "quest_id": "1", "user_id": "42" })
    );
    assert_eq!(
        notices(&mut plugin),
        vec![Notice::new(
            "Quest started",
            "Questify is watching the video of Marvel Rivals Quest, 15 min left."
        )]
    );
    assert_eq!(
        status_command(&mut plugin),
        "**Auto-completing now**\n- Marvel Rivals Quest: watching the video, 0 s of 15 min (0%)"
    );
}

#[test]
fn an_accepted_quest_left_for_the_user_is_told_unless_asked_not_to() {
    for (notify, expected) in [
        (
            true,
            vec![Notice::new(
                "Quest accepted",
                "Questify accepted Test Quest.",
            )],
        ),
        (false, Vec::new()),
    ] {
        let mut plugin = configured(
            Questify::default(),
            json!({ "auto_enroll_quests": true, "notify_quest_progress": notify }),
        );

        respond(
            &mut plugin,
            listing(vec![configured_quest(1, ORBS, "WATCH_VIDEO", 30)]),
        );

        let enroll = fetches(&mut plugin).remove(0);

        deliver(
            &mut plugin,
            enroll,
            200,
            json!({ "enrolled_at": "2025-12-10T20:43:20Z" }),
        );

        assert_eq!(notices(&mut plugin), expected);
    }
}

#[test]
fn the_status_command_says_when_automation_is_off() {
    assert!(
        status_command(&mut Questify::default())
            .starts_with("Auto-enrol and auto-complete are both off")
    );
}

const CONNECTIONS: &str = "/users/@me/connections";

fn automatic() -> Questify {
    configured(
        Questify::default(),
        json!({
            "auto_enroll_quests": true,
            "auto_complete_quests": true,
            "auto_complete_quests_simultaneously": true,
        }),
    )
}

fn ready(plugin: &mut Questify, accounts: Value) {
    dispatch(plugin, "READY", json!({ "connected_accounts": accounts }));
}

fn dispatch(plugin: &mut Questify, name: &str, data: Value) {
    let session = session();
    let mut event = Dispatch::new(name, None, data);

    assert!(plugin.wants_dispatch(name));

    plugin.on_dispatch(context(&session), &mut event);
}

fn console_quest(id: u64, task: &str) -> Value {
    configured_quest(id, ORBS, task, 900)
}

#[test]
fn console_quests_start_only_with_that_console_linked() {
    let playstation = console_quest(1, "PLAY_ON_PLAYSTATION");
    let xbox = enrolled(console_quest(2, "PLAY_ON_XBOX"));

    let both = listing(vec![playstation, xbox]);

    for (accounts, started) in [
        (json!([]), vec![]),
        (json!([{ "type": "steam" }]), vec![]),
        (json!([{ "type": "playstation" }]), vec!["/quests/1/enroll"]),
        (json!([{ "type": "xbox" }]), vec!["/quests/2/heartbeat"]),
    ] {
        let mut plugin = automatic();

        ready(&mut plugin, accounts.clone());
        fetches(&mut plugin);
        respond(&mut plugin, both.clone());

        assert_eq!(routes(&fetches(&mut plugin)), started, "{accounts}");
    }
}

#[test]
fn enrolling_alone_leaves_console_quests_without_an_account() {
    let mut plugin = configured(Questify::default(), json!({ "auto_enroll_quests": true }));

    ready(&mut plugin, json!([]));
    fetches(&mut plugin);
    respond(
        &mut plugin,
        listing(vec![
            console_quest(1, "PLAY_ON_XBOX"),
            console_quest(2, "PLAY_ON_DESKTOP"),
        ]),
    );

    assert_eq!(routes(&fetches(&mut plugin)), ["/quests/2/enroll"]);
    assert!(status_command(&mut plugin).contains("no account linked for that console"));
}

#[test]
fn a_console_quest_that_can_be_played_on_desktop_is_played_there() {
    let mut either = enrolled_play_quest(1, ORBS);
    let mut plugin = automatic();

    either["config"]["task_config_v2"]["tasks"]["PLAY_ON_XBOX"] =
        json!({ "type": "PLAY_ON_XBOX", "target": 120 });

    ready(&mut plugin, json!([]));
    fetches(&mut plugin);
    respond(&mut plugin, listing(vec![either]));

    assert_eq!(routes(&fetches(&mut plugin)), ["/quests/1/heartbeat"]);
}

#[test]
fn unknown_accounts_are_asked_for_before_a_console_quest_starts() {
    let quests = listing(vec![enrolled(console_quest(1, "PLAY_ON_XBOX"))]);
    let mut plugin = automatic();

    respond(&mut plugin, quests.clone());

    let asked = fetches(&mut plugin);

    assert_eq!(routes(&asked), [CONNECTIONS]);

    deliver(&mut plugin, asked[0].clone(), 500, Value::Null);

    assert!(fetches(&mut plugin).is_empty());

    respond(&mut plugin, quests);

    let asked = fetches(&mut plugin);

    assert_eq!(routes(&asked), [CONNECTIONS]);

    deliver(
        &mut plugin,
        asked[0].clone(),
        200,
        json!([{ "type": "xbox" }]),
    );

    assert_eq!(routes(&fetches(&mut plugin)), ["/quests/1/heartbeat"]);
}

#[test]
fn unlinking_a_console_stops_its_quest() {
    let mut plugin = automatic();

    ready(&mut plugin, json!([{ "type": "xbox" }]));
    fetches(&mut plugin);
    respond(
        &mut plugin,
        listing(vec![enrolled(console_quest(1, "PLAY_ON_XBOX"))]),
    );

    assert_eq!(routes(&fetches(&mut plugin)), ["/quests/1/heartbeat"]);

    dispatch(&mut plugin, "USER_CONNECTIONS_UPDATE", json!({}));

    let asked = fetches(&mut plugin);

    assert_eq!(routes(&asked), [CONNECTIONS]);
    assert!(status_command(&mut plugin).contains("Auto-completing now"));

    deliver(&mut plugin, asked[0].clone(), 200, json!([]));

    assert!(!status_command(&mut plugin).contains("Auto-completing now"));
}

#[test]
fn the_clients_own_connections_answer_is_read() {
    let session = session();
    let connections = head(Method::GET, "/api/v9/users/@me/connections");
    let mut answer = RestResponse {
        status: 200,
        body: Some(json!([{ "type": "xbox" }])),
    };
    let mut plugin = automatic();

    respond(
        &mut plugin,
        listing(vec![enrolled(console_quest(1, "PLAY_ON_XBOX"))]),
    );
    fetches(&mut plugin);

    assert!(plugin.wants_response(&connections));

    plugin.on_response(context(&session), &connections, &mut answer);

    assert_eq!(routes(&fetches(&mut plugin)), ["/quests/1/heartbeat"]);
    assert_eq!(answer.body, Some(json!([{ "type": "xbox" }])));
}

fn seen_then(plugin: &mut Questify, quests: Vec<Value>) -> Vec<String> {
    respond(plugin, listing(Vec::new()));
    queued(plugin);
    respond(plugin, listing(quests));

    notices(plugin)
        .into_iter()
        .map(|notice| notice.body)
        .collect()
}

#[test]
fn notice_filters_are_apart_from_the_listing_filters() {
    let quests = || {
        vec![
            quest(1, "Orbs", ORBS, WATCH_VIDEO),
            quest(2, "Code", REWARD_CODE, WATCH_VIDEO),
        ]
    };
    let mut plain = Questify::default();
    let mut rewards = configured(Questify::default(), json!({ "notice_rewards": ["orbs"] }));
    let mut tasks = configured(Questify::default(), json!({ "notice_tasks": ["play"] }));

    assert_eq!(seen_then(&mut plain, quests()).len(), 2);
    assert_eq!(seen_then(&mut rewards, quests()).len(), 1);
    assert!(seen_then(&mut tasks, quests()).is_empty());
    assert_eq!(
        names(&respond(&mut tasks, listing(quests()))),
        ["Orbs", "Code"]
    );
}

#[test]
fn ignored_quests_are_neither_listed_nor_told_about() {
    let quests = || {
        vec![
            quest(1, "Kept", ORBS, WATCH_VIDEO),
            quest(2, "Ignored", ORBS, WATCH_VIDEO),
        ]
    };
    let mut plain = Questify::default();
    let mut ignoring = configured(
        Questify::default(),
        json!({ "ignored_quests": "2", "notify_hidden": true }),
    );

    assert_eq!(
        names(&respond(&mut plain, listing(quests()))),
        ["Kept", "Ignored"]
    );
    assert_eq!(names(&respond(&mut ignoring, listing(quests()))), ["Kept"]);

    let mut fresh = configured(
        Questify::default(),
        json!({ "ignored_quests": "2", "notify_hidden": true }),
    );

    assert_eq!(seen_then(&mut fresh, quests()).len(), 1);
}

#[test]
fn the_quest_badge_leaves_profiles_only_when_asked() {
    let session = session();
    let profile = head(Method::GET, "/api/v9/users/7/profile");
    let body = json!({ "badges": [{ "id": "quest_completed" }, { "id": "other" }] });
    let mut plugin = configured(Questify::default(), json!({ "hide_profile_badge": true }));
    let mut response = RestResponse {
        status: 200,
        body: Some(body),
    };

    assert!(!Questify::default().wants_response(&profile));
    assert!(plugin.wants_response(&profile));

    plugin.on_response(context(&session), &profile, &mut response);

    assert_eq!(response.body.unwrap()["badges"], json!([{ "id": "other" }]));
}

#[test]
fn a_timer_replaces_the_message_driven_fetch() {
    let session = session();
    let at = |seconds: i64| HookContext {
        session: &session,
        now: Timestamp::from_unix_millis(NOW.unix_millis + seconds * 1000),
    };
    let mut plugin = configured(Questify::default(), json!({ "timer_minutes": 2 }));
    let mut ready = Dispatch::new("READY", None, json!({}));
    let mut message = Dispatch::new("MESSAGE_CREATE", None, json!({}));

    plugin.on_dispatch(at(0), &mut ready);

    assert_eq!(timers(&mut plugin), [60_000]);

    plugin.on_dispatch(at(1), &mut message);

    assert!(queued(&mut plugin).is_empty());

    plugin.on_timer(at(60));

    let first = queued(&mut plugin);

    assert_eq!((first.fetches.len(), first.timers.len()), (1, 1));

    reconfigure(&mut plugin, json!({ "timer_minutes": 3 }));

    assert!(timers(&mut plugin).is_empty());

    plugin.on_timer(at(121));

    let second = queued(&mut plugin);

    assert_eq!((second.fetches.len(), second.timers.len()), (0, 1));
}
