use http::Method;
use serde_json::json;
use vibecord_plugin_api::{FetchResponse, Session};

use super::{dispatch::PageWindow, *};
use crate::{
    local_hide,
    testing::{NOW, configured, context, fetches, head, saved},
};

const STAMP: &str = "<t:1765400000:R>";

fn created(id: &str, author: &str, content: &str) -> Dispatch {
    Dispatch::new(
        "MESSAGE_CREATE",
        Some(1),
        json!({ "id": id, "channel_id": "50", "author": { "id": author }, "content": content }),
    )
}

fn edit(id: &str, content: &str) -> Dispatch {
    Dispatch::new(
        "MESSAGE_UPDATE",
        Some(2),
        json!({ "id": id, "channel_id": "50", "content": content }),
    )
}

fn delete(id: &str) -> Dispatch {
    Dispatch::new(
        "MESSAGE_DELETE",
        Some(3),
        json!({ "id": id, "channel_id": "50" }),
    )
}

fn logger() -> MessageLogger {
    configured(MessageLogger::default(), json!({}))
}

#[test]
fn a_local_hide_is_not_taken_for_a_deletion() {
    let session = Session::default();
    let mut plugin = logger();
    let mut hidden = local_hide::deletion(&MessageInvocation {
        command: "Hide Message",
        message_id: Snowflake(1),
        channel_id: Snowflake(50),
        guild_id: None,
        message: None,
    });

    plugin.on_dispatch(context(&session), &mut created("1", "7", "hello"));

    assert_eq!(
        plugin.on_dispatch(context(&session), &mut hidden),
        DispatchFlow::Forward
    );
    assert_eq!(saved(&mut plugin), None);
}

fn red_logger() -> MessageLogger {
    configured(MessageLogger::default(), json!({ "deleted_style": "red" }))
}

fn replaced(flow: DispatchFlow) -> Vec<Dispatch> {
    match flow {
        DispatchFlow::Replace(events) => events,
        other => panic!("expected a replacement, got {other:?}"),
    }
}

fn invoke(plugin: &mut MessageLogger, command: &str, id: u64) -> CommandReply {
    let session = Session::default();

    plugin.on_message_command(
        context(&session),
        &MessageInvocation {
            command,
            message_id: Snowflake(id),
            channel_id: Snowflake(50),
            guild_id: Some(Snowflake(60)),
            message: None,
        },
    )
}

#[test]
fn deleted_message_turns_fully_red() {
    let session = Session::default();
    let mut plugin = red_logger();

    plugin.on_dispatch(context(&session), &mut created("1", "9", "hello\nworld"));

    let events = replaced(plugin.on_dispatch(context(&session), &mut delete("1")));

    assert_eq!(events.len(), 1);
    assert_eq!(events[0].name, "MESSAGE_UPDATE");
    assert_eq!(events[0].seq, Some(3));
    assert_eq!(
        events[0].data["content"],
        json!("```ansi\n\u{1b}[31mhello\u{1b}[0m\n\u{1b}[31mworld\u{1b}[0m\n```")
    );
    assert_eq!(events[0].data["channel_id"], json!("50"));
}

#[test]
fn a_deleted_message_is_drawn_faint_like_an_earlier_version() {
    let session = Session::default();
    let mut plugin = logger();
    let mut marked = configured(
        MessageLogger::default(),
        json!({ "deleted_marker": "gone" }),
    );

    plugin.on_dispatch(context(&session), &mut created("1", "9", "**hey**"));
    marked.on_dispatch(context(&session), &mut created("1", "9", "**hey**"));

    let events = replaced(plugin.on_dispatch(context(&session), &mut delete("1")));
    let marked_events = replaced(marked.on_dispatch(context(&session), &mut delete("1")));

    assert_eq!(events[0].data["content"], json!("-# **hey** (deleted)"));
    assert_eq!(
        marked_events[0].data["content"],
        json!(format!("-# **hey**\n-# gone · {STAMP}"))
    );
}

#[test]
fn subtext_style_keeps_the_original_markdown() {
    let session = Session::default();
    let mut plugin = configured(
        MessageLogger::default(),
        json!({ "deleted_style": "subtext", "deleted_marker": "-# [deleted]" }),
    );

    plugin.on_dispatch(context(&session), &mut created("1", "9", "**hey**"));

    let events = replaced(plugin.on_dispatch(context(&session), &mut delete("1")));

    assert_eq!(
        events[0].data["content"],
        json!(format!("**hey**\n-# [deleted] · {STAMP}"))
    );
}

#[test]
fn red_text_shows_names_instead_of_raw_mentions() {
    let session = Session::default();
    let mut plugin = red_logger();
    let mut message = created("1", "9", "hi <@5> ```x``` <:wave:7>");

    message.data["mentions"] = json!([{ "id": "5", "username": "kim" }]);
    plugin.on_dispatch(context(&session), &mut message);

    let events = replaced(plugin.on_dispatch(context(&session), &mut delete("1")));

    assert!(
        events[0].data["content"]
            .as_str()
            .unwrap()
            .starts_with("```ansi\n\u{1b}[31mhi @kim `\u{200b}``x`\u{200b}`` :wave:\u{1b}[0m\n```")
    );
}

#[test]
fn unknown_deletions_pass_through() {
    let session = Session::default();
    let mut plugin = logger();

    assert_eq!(
        plugin.on_dispatch(context(&session), &mut delete("1")),
        DispatchFlow::Forward
    );
}

#[test]
fn edits_show_history_and_survive_deletion() {
    let session = Session::default();
    let mut plugin = logger();

    plugin.on_dispatch(context(&session), &mut created("1", "9", "first"));

    let mut second = edit("1", "second");

    plugin.on_dispatch(context(&session), &mut second);

    assert_eq!(second.data["content"], json!("-# first (edited)\nsecond"));

    let mut third = edit("1", "third\nline");

    plugin.on_dispatch(context(&session), &mut third);

    assert_eq!(
        third.data["content"],
        json!("-# first (edited)\n-# second (edited)\nthird\nline")
    );

    let events = replaced(plugin.on_dispatch(context(&session), &mut delete("1")));

    assert_eq!(
        events[0].data["content"],
        json!("-# first (edited)\n-# second (edited)\n-# third\n-# line (deleted)")
    );
}

#[test]
fn multi_line_earlier_versions_stay_subtext() {
    let session = Session::default();
    let mut plugin = logger();

    plugin.on_dispatch(context(&session), &mut created("1", "9", "a\nb"));

    let mut update = edit("1", "c");

    plugin.on_dispatch(context(&session), &mut update);

    assert_eq!(update.data["content"], json!("-# a\n-# b (edited)\nc"));
}

#[test]
fn unchanged_updates_keep_the_history_visible() {
    let session = Session::default();
    let mut plugin = logger();

    plugin.on_dispatch(context(&session), &mut created("1", "9", "first"));
    plugin.on_dispatch(context(&session), &mut edit("1", "second"));

    let mut unfurl = edit("1", "second");

    plugin.on_dispatch(context(&session), &mut unfurl);

    assert_eq!(unfurl.data["content"], json!("-# first (edited)\nsecond"));
}

#[test]
fn bulk_delete_splits_known_and_unknown_ids() {
    let session = Session::default();
    let mut plugin = logger();

    plugin.on_dispatch(context(&session), &mut created("1", "9", "kept"));

    let mut bulk = Dispatch::new(
        "MESSAGE_DELETE_BULK",
        Some(4),
        json!({ "ids": ["1", "2"], "channel_id": "50" }),
    );

    let events = replaced(plugin.on_dispatch(context(&session), &mut bulk));

    assert_eq!(events.len(), 2);
    assert_eq!(events[0].name, "MESSAGE_UPDATE");
    assert_eq!(events[1].name, "MESSAGE_DELETE_BULK");
    assert_eq!(events[1].data["ids"], json!(["2"]));
}

#[test]
fn own_messages_are_ignored_by_default() {
    let session = Session {
        user_id: Some(Snowflake(9)),
        ..Session::default()
    };
    let mut plugin = logger();

    plugin.on_dispatch(context(&session), &mut created("1", "9", "mine"));

    assert_eq!(
        plugin.on_dispatch(context(&session), &mut delete("1")),
        DispatchFlow::Forward
    );
}

#[test]
fn own_edits_can_be_logged_while_own_deletions_go() {
    let session = Session {
        user_id: Some(Snowflake(9)),
        ..Session::default()
    };
    let mut plugin = configured(
        MessageLogger::default(),
        json!({ "ignore_own_edits": false }),
    );

    plugin.on_dispatch(context(&session), &mut created("1", "9", "first"));
    plugin.on_dispatch(context(&session), &mut edit("1", "second"));

    assert_eq!(saved(&mut plugin).unwrap()["log"][0]["id"], json!("1"));
    assert_eq!(
        plugin.on_dispatch(context(&session), &mut delete("1")),
        DispatchFlow::Forward
    );
    assert!(!plugin.messages.contains_key(&Snowflake(1)));
    assert_eq!(saved(&mut plugin).unwrap()["log"], json!([]));
}

#[test]
fn own_deletions_can_be_kept_while_own_edits_go_unlogged() {
    let session = Session {
        user_id: Some(Snowflake(9)),
        ..Session::default()
    };
    let mut plugin = configured(
        MessageLogger::default(),
        json!({ "ignore_own_deletes": false }),
    );

    plugin.on_dispatch(context(&session), &mut created("1", "9", "first"));
    plugin.on_dispatch(context(&session), &mut edit("1", "second"));

    assert!(plugin.messages[&Snowflake(1)].history.is_empty());

    let events = replaced(plugin.on_dispatch(context(&session), &mut delete("1")));

    assert_eq!(events[0].data["content"], json!("-# second (deleted)"));
}

#[test]
fn a_message_the_client_deleted_itself_comes_back_as_a_new_one() {
    let session = Session {
        user_id: Some(Snowflake(9)),
        ..Session::default()
    };
    let mut plugin = configured(
        MessageLogger::default(),
        json!({ "ignore_own_deletes": false }),
    );
    let mut own_delete = head(Method::DELETE, "/api/v9/channels/5/messages/1");

    plugin.on_dispatch(context(&session), &mut created("1", "9", "first"));
    plugin.on_dispatch(context(&session), &mut created("2", "7", "second"));

    assert!(plugin.wants_request_target(&own_delete));
    assert!(!plugin.wants_request_target(&head(Method::GET, "/api/v9/channels/5/messages/1")));

    plugin.on_request_target(context(&session), &mut own_delete);

    let own = replaced(plugin.on_dispatch(context(&session), &mut delete("1")));
    let other = replaced(plugin.on_dispatch(context(&session), &mut delete("2")));

    assert_eq!(own[0].name, "MESSAGE_CREATE");
    assert_eq!(own[0].data["content"], json!("-# first (deleted)"));
    assert_eq!(other[0].name, "MESSAGE_UPDATE");
}

#[test]
fn own_edits_never_reach_the_text_the_edit_box_starts_from() {
    let session = Session {
        user_id: Some(Snowflake(9)),
        ..Session::default()
    };
    let mut plugin = configured(
        MessageLogger::default(),
        json!({ "ignore_own_edits": false, "ignore_own_deletes": false }),
    );

    plugin.on_dispatch(context(&session), &mut created("1", "9", "first"));

    let mut update = edit("1", "second");

    plugin.on_dispatch(context(&session), &mut update);

    assert_eq!(update.data["content"], json!("second"));
    assert_eq!(plugin.messages[&Snowflake(1)].history.len(), 1);
}

#[test]
fn a_deleted_message_without_text_still_shows_it_was_deleted() {
    let session = Session::default();
    let mut red = red_logger();
    let mut subtext = configured(
        MessageLogger::default(),
        json!({ "deleted_style": "subtext" }),
    );

    red.on_dispatch(context(&session), &mut created("1", "9", ""));
    subtext.on_dispatch(context(&session), &mut created("1", "9", "kept"));

    let red_events = replaced(red.on_dispatch(context(&session), &mut delete("1")));
    let subtext_events = replaced(subtext.on_dispatch(context(&session), &mut delete("1")));

    assert_eq!(
        red_events[0].data["content"],
        json!("```ansi\n\u{1b}[31m(deleted)\u{1b}[0m\n```")
    );
    assert_eq!(
        subtext_events[0].data["content"],
        json!("kept\n-# (deleted)")
    );
}

#[test]
fn edit_marks_can_be_changed() {
    let session = Session::default();
    let mut plugin = configured(
        MessageLogger::default(),
        json!({ "edited_prefix": "was:", "edited_suffix": "" }),
    );

    plugin.on_dispatch(context(&session), &mut created("1", "9", "first"));

    let mut update = edit("1", "second");

    plugin.on_dispatch(context(&session), &mut update);

    assert_eq!(update.data["content"], json!("-# was: first\nsecond"));
}

#[test]
fn cache_evicts_oldest_messages() {
    let session = Session::default();
    let mut plugin = configured(MessageLogger::default(), json!({ "cache_size": 100 }));

    for id in 1..=101 {
        plugin.on_dispatch(context(&session), &mut created(&id.to_string(), "9", "x"));
    }

    assert!(!plugin.messages.contains_key(&Snowflake(1)));
    assert!(plugin.messages.contains_key(&Snowflake(101)));
    assert_eq!(plugin.arrival.len(), 100);
}

#[test]
fn edit_history_command_lists_every_version() {
    let session = Session::default();
    let mut plugin = logger();
    let id = Snowflake::minted(NOW, 0);

    plugin.on_dispatch(
        context(&session),
        &mut created(&id.to_string(), "9", "first"),
    );
    plugin.on_dispatch(context(&session), &mut edit(&id.to_string(), "second"));

    assert_eq!(
        invoke(&mut plugin, EDIT_HISTORY, id.0).content,
        "**Edit history**\n<t:1765400000:f>\n> first\n<t:1765400000:f>\n> second"
    );
    assert!(
        invoke(&mut plugin, EDIT_HISTORY, 404)
            .content
            .starts_with("Message Logger has not seen")
    );
}

#[test]
fn the_menu_offers_its_entries_only_for_logged_messages() {
    let session = Session::default();
    let mut plugin = logger();

    plugin.on_dispatch(context(&session), &mut created("1", "9", "first"));
    plugin.on_dispatch(context(&session), &mut created("2", "9", "untouched"));
    plugin.on_dispatch(context(&session), &mut edit("1", "second"));
    plugin.on_dispatch(context(&session), &mut created("3", "9", "gone"));
    plugin.on_dispatch(context(&session), &mut delete("3"));

    assert_eq!(
        plugin.menu_commands(Snowflake(1)),
        [EDIT_HISTORY, REMOVE_FROM_LOG]
    );
    assert_eq!(
        plugin.menu_commands(Snowflake(3)),
        [EDIT_HISTORY, REMOVE_FROM_LOG]
    );
    assert!(plugin.menu_commands(Snowflake(2)).is_empty());
    assert!(plugin.menu_commands(Snowflake(404)).is_empty());
}

#[test]
fn remove_from_log_takes_the_tombstone_away() {
    let session = Session::default();
    let mut plugin = logger();

    plugin.on_dispatch(context(&session), &mut created("1", "9", "gone"));

    assert!(
        invoke(&mut plugin, REMOVE_FROM_LOG, 1)
            .dispatches
            .is_empty()
    );

    plugin.on_dispatch(context(&session), &mut delete("1"));

    let reply = invoke(&mut plugin, REMOVE_FROM_LOG, 1);

    assert_eq!(reply.dispatches.len(), 1);
    assert_eq!(reply.dispatches[0].name, "MESSAGE_DELETE");
    assert_eq!(
        reply.dispatches[0].data,
        json!({ "id": "1", "channel_id": "50", "guild_id": "60" })
    );
    assert!(!plugin.messages.contains_key(&Snowflake(1)));
}

#[test]
fn updates_to_a_kept_deletion_are_dropped() {
    let session = Session::default();
    let mut plugin = logger();

    plugin.on_dispatch(context(&session), &mut created("1", "9", "x"));
    plugin.on_dispatch(context(&session), &mut delete("1"));

    assert_eq!(
        plugin.on_dispatch(context(&session), &mut edit("1", "y")),
        DispatchFlow::Drop
    );
}

fn message_log(plugin: &mut MessageLogger, channel: u64) -> String {
    let session = Session::default();

    plugin
        .on_chat_command(
            context(&session),
            &ChatInvocation {
                command: MESSAGE_LOG,
                channel_id: Snowflake(channel),
                guild_id: None,
                options: &[],
            },
        )
        .content
}

#[test]
fn deletions_and_edits_are_saved_and_listed_after_a_relaunch() {
    let session = Session::default();
    let mut plugin = logger();
    let mut first = created("1", "7", "hello");
    let mut second = created("2", "7", "draft");

    first.data["author"]["username"] = json!("alice");
    second.data["attachments"] = json!([{ "filename": "cat.png" }]);

    plugin.on_dispatch(context(&session), &mut first);
    plugin.on_dispatch(context(&session), &mut second);
    plugin.on_dispatch(context(&session), &mut edit("2", "final"));
    plugin.on_dispatch(context(&session), &mut delete("1"));

    let document = saved(&mut plugin).unwrap();

    assert_eq!(document["version"], json!(3));
    assert_eq!(document["log"].as_array().unwrap().len(), 2);
    assert_eq!(document["log"][1]["deleted_at"], json!(NOW.unix_millis));

    let mut relaunched = logger();

    relaunched.restore(&document);

    assert_eq!(
        message_log(&mut relaunched, 50),
        format!(
            "**someone** · edited, sent <t:1420070400:R>\n> draft\n-# replaced {STAMP}\n> final\n-# Attachments: cat.png\n\n**alice** · deleted {STAMP}\n> hello"
        )
    );
    assert_eq!(
        message_log(&mut relaunched, 51),
        "Message Logger has saved no deleted or edited messages for this channel."
    );
}

#[test]
fn the_log_is_capped_and_can_be_turned_off() {
    let session = Session::default();
    let mut plugin = configured(MessageLogger::default(), json!({ "log_size": 1 }));

    for id in ["1", "2"] {
        plugin.on_dispatch(context(&session), &mut created(id, "7", "text"));
        plugin.on_dispatch(context(&session), &mut delete(id));
    }

    let document = saved(&mut plugin).unwrap();

    assert_eq!(document["log"].as_array().unwrap().len(), 1);
    assert_eq!(document["log"][0]["id"], json!("2"));

    let mut silent = configured(MessageLogger::default(), json!({ "log_size": 0 }));

    silent.on_dispatch(context(&session), &mut created("3", "7", "text"));
    silent.on_dispatch(context(&session), &mut delete("3"));

    assert_eq!(saved(&mut silent), None);

    silent.restore(&json!({ "version": 99, "log": [{ "id": "1", "channel_id": "50" }] }));

    assert!(silent.log.is_empty());
}

fn message(id: &str, author: &str, content: &str) -> Value {
    json!({ "id": id, "channel_id": "50", "author": { "id": author }, "content": content })
}

fn page(plugin: &mut MessageLogger, query: Option<&str>, messages: Vec<Value>) -> Vec<Value> {
    let session = Session::default();
    let mut listing = head(Method::GET, "/api/v9/channels/50/messages");
    let mut response = RestResponse {
        status: 200,
        body: Some(Value::Array(messages)),
    };

    listing.query = query.map(str::to_owned);

    assert!(plugin.wants_response(&listing));

    plugin.on_response(context(&session), &listing, &mut response);

    match response.body {
        Some(Value::Array(messages)) => messages,
        other => panic!("expected a page, got {other:?}"),
    }
}

fn ids(messages: &[Value]) -> Vec<&str> {
    messages
        .iter()
        .map(|message| message["id"].as_str().unwrap())
        .collect()
}

fn relaunched_with(build: impl FnOnce(&mut MessageLogger)) -> MessageLogger {
    let mut plugin = logger();

    build(&mut plugin);

    let document = saved(&mut plugin).unwrap();
    let mut relaunched = logger();

    relaunched.restore(&document);
    relaunched
}

#[test]
fn a_deletion_comes_back_in_its_place_after_a_relaunch() {
    let session = Session::default();
    let mut relaunched = relaunched_with(|plugin| {
        plugin.on_dispatch(context(&session), &mut created("20", "9", "gone"));
        plugin.on_dispatch(context(&session), &mut delete("20"));
    });

    let latest = page(
        &mut relaunched,
        Some("limit=50"),
        vec![message("30", "9", "after"), message("10", "9", "before")],
    );

    assert_eq!(ids(&latest), ["30", "20", "10"]);
    assert_eq!(latest[1]["content"], json!("-# gone (deleted)"));
    assert_eq!(latest[1]["author"]["id"], json!("9"));
    assert_eq!(
        relaunched.on_dispatch(context(&session), &mut edit("20", "back")),
        DispatchFlow::Drop
    );
}

#[test]
fn a_deletion_shows_only_on_the_page_that_covers_it() {
    let session = Session::default();
    let mut relaunched = relaunched_with(|plugin| {
        plugin.on_dispatch(context(&session), &mut created("5", "9", "old"));
        plugin.on_dispatch(context(&session), &mut delete("5"));
    });

    let full = page(
        &mut relaunched,
        Some("limit=2"),
        vec![message("30", "9", "a"), message("10", "9", "b")],
    );
    let older = page(
        &mut relaunched,
        Some("before=10&limit=2"),
        vec![message("3", "9", "c")],
    );
    let elsewhere = page(
        &mut relaunched,
        Some("after=30&limit=2"),
        vec![message("31", "9", "d")],
    );

    assert_eq!(ids(&full), ["30", "10"]);
    assert_eq!(ids(&older), ["5", "3"]);
    assert_eq!(ids(&elsewhere), ["31"]);
}

#[test]
fn an_edit_keeps_its_earlier_versions_after_a_relaunch() {
    let session = Session::default();
    let mut relaunched = relaunched_with(|plugin| {
        plugin.on_dispatch(context(&session), &mut created("1", "9", "first"));
        plugin.on_dispatch(context(&session), &mut edit("1", "second"));
    });

    let latest = page(&mut relaunched, None, vec![message("1", "9", "third")]);

    assert_eq!(
        latest[0]["content"],
        json!("-# first (edited)\n-# second (edited)\nthird")
    );

    let mut update = edit("1", "fourth");

    relaunched.on_dispatch(context(&session), &mut update);

    assert_eq!(
        update.data["content"],
        json!("-# first (edited)\n-# second (edited)\n-# third (edited)\nfourth")
    );
}

#[test]
fn messages_loaded_from_history_are_kept_when_deleted() {
    let session = Session::default();
    let mut plugin = logger();

    page(&mut plugin, None, vec![message("1", "9", "older")]);

    let events = replaced(plugin.on_dispatch(context(&session), &mut delete("1")));

    assert_eq!(events[0].data["content"], json!("-# older (deleted)"));
}

#[test]
fn remove_from_log_forgets_a_recalled_deletion() {
    let session = Session::default();
    let mut relaunched = relaunched_with(|plugin| {
        plugin.on_dispatch(context(&session), &mut created("20", "9", "gone"));
        plugin.on_dispatch(context(&session), &mut delete("20"));
    });

    let reply = invoke(&mut relaunched, REMOVE_FROM_LOG, 20);

    assert_eq!(reply.dispatches[0].name, "MESSAGE_DELETE");
    assert_eq!(saved(&mut relaunched).unwrap()["log"], json!([]));
    assert_eq!(
        ids(&page(&mut relaunched, None, vec![message("30", "9", "x")])),
        ["30"]
    );
}

#[test]
fn remove_from_log_restores_an_edited_message_as_it_is_now() {
    let session = Session::default();
    let mut plugin = logger();

    plugin.on_dispatch(context(&session), &mut created("1", "9", "first"));
    plugin.on_dispatch(context(&session), &mut edit("1", "second"));

    let reply = invoke(&mut plugin, REMOVE_FROM_LOG, 1);

    assert_eq!(reply.dispatches[0].name, "MESSAGE_UPDATE");
    assert_eq!(reply.dispatches[0].data["content"], json!("second"));
    assert_eq!(reply.dispatches[0].data["guild_id"], json!("60"));
    assert_eq!(saved(&mut plugin).unwrap()["log"], json!([]));
    assert_eq!(
        page(&mut plugin, None, vec![message("1", "9", "second")])[0]["content"],
        json!("second")
    );

    let mut update = edit("1", "third");

    plugin.on_dispatch(context(&session), &mut update);

    assert_eq!(update.data["content"], json!("-# second (edited)\nthird"));
}

#[test]
fn remove_from_log_asks_discord_only_for_an_edit_it_does_not_remember() {
    let session = Session::default();
    let mut plugin = logger();

    plugin.on_dispatch(context(&session), &mut created("1", "9", "gone"));
    plugin.on_dispatch(context(&session), &mut delete("1"));
    plugin.on_dispatch(context(&session), &mut created("2", "9", "first"));
    plugin.on_dispatch(context(&session), &mut edit("2", "second"));

    let relaunched = relaunched_with(|plugin| {
        plugin.on_dispatch(context(&session), &mut created("2", "9", "first"));
        plugin.on_dispatch(context(&session), &mut edit("2", "second"));
    });

    assert!(!plugin.wants_command_target(REMOVE_FROM_LOG, Snowflake(1)));
    assert!(!plugin.wants_command_target(REMOVE_FROM_LOG, Snowflake(2)));
    assert!(!relaunched.wants_command_target(EDIT_HISTORY, Snowflake(2)));
    assert!(relaunched.wants_command_target(REMOVE_FROM_LOG, Snowflake(2)));
}

#[test]
fn a_removed_edit_shows_at_once_and_then_as_discord_has_it() {
    let session = Session::default();
    let mut plugin = logger();
    let mut loaded = message("1", "9", "first");

    loaded["reactions"] = json!([{ "count": 1 }]);
    page(&mut plugin, None, vec![loaded]);
    plugin.on_dispatch(context(&session), &mut edit("1", "second"));

    let reply = invoke(&mut plugin, REMOVE_FROM_LOG, 1);
    let invocation = Invocation::Message(MessageInvocation {
        command: REMOVE_FROM_LOG,
        message_id: Snowflake(1),
        channel_id: Snowflake(50),
        guild_id: None,
        message: None,
    });
    let current = [Fetched {
        fetch: reply.fetches[0].clone(),
        result: Ok(FetchResponse {
            status: 200,
            content_type: Some("application/json".to_owned()),
            body: json!([message("1", "9", "third")]).to_string().into(),
        }),
    }];

    let corrected = plugin.on_fetched(context(&session), invocation, &current);

    assert!(reply.quiet && reply.is_deferred());
    assert_eq!(reply.dispatches[0].data["content"], json!("second"));
    assert_eq!(reply.dispatches[0].data.get("reactions"), None);
    assert!(corrected.quiet && !corrected.is_deferred());
    assert_eq!(corrected.dispatches[0].data["content"], json!("third"));

    plugin.on_dispatch(context(&session), &mut edit("1", "fourth"));

    let late = plugin.on_fetched(context(&session), invocation, &current);

    assert!(late.quiet && late.dispatches.is_empty());
}

#[test]
fn a_first_version_log_is_kept_without_bringing_deletions_back() {
    let mut plugin = logger();

    plugin.restore(&json!({
        "version": 1,
        "log": [{
            "id": "20",
            "channel_id": "50",
            "author": "alice",
            "content": "gone",
            "attachments": [],
            "versions": [],
            "deleted_at": NOW.unix_millis,
        }],
    }));

    assert_eq!(plugin.log.len(), 1);
    assert_eq!(
        ids(&page(&mut plugin, None, vec![message("30", "9", "x")])),
        ["30"]
    );
    assert!(message_log(&mut plugin, 50).contains("> gone"));
}

#[test]
fn page_windows_follow_the_query() {
    let page_of = |ids: &[u64]| ids.iter().copied().map(Snowflake).collect::<Vec<_>>();

    assert_eq!(
        PageWindow::of(None, &page_of(&[30, 10])),
        Some(PageWindow {
            lowest: 0,
            above: None
        })
    );
    assert_eq!(
        PageWindow::of(Some("limit=2"), &page_of(&[30, 10])),
        Some(PageWindow {
            lowest: 10,
            above: None
        })
    );
    assert_eq!(
        PageWindow::of(Some("before=10&limit=2"), &page_of(&[9, 8])),
        Some(PageWindow {
            lowest: 8,
            above: Some(10)
        })
    );
    assert_eq!(
        PageWindow::of(Some("after=30&limit=2"), &page_of(&[32, 31])),
        Some(PageWindow {
            lowest: 31,
            above: Some(33)
        })
    );
    assert_eq!(
        PageWindow::of(Some("around=20&limit=3"), &page_of(&[21, 20, 19])),
        Some(PageWindow {
            lowest: 19,
            above: Some(22)
        })
    );
    assert_eq!(PageWindow::of(Some("around=20"), &[]), None);
}

#[test]
fn saved_images_keep_showing_for_deleted_messages_after_a_relaunch() {
    let session = Session::default();
    let mut plugin = configured(
        MessageLogger::default(),
        json!({ "save_images": true, "image_storage_mb": 16 }),
    );
    let mut photo = created("1", "9", "look");

    photo.data["attachments"] = json!([{
        "id": "77",
        "filename": "cat.png",
        "size": 1000,
        "content_type": "image/png",
        "url": "https://cdn.discordapp.com/attachments/50/77/cat.png?ex=1",
    }]);

    plugin.on_dispatch(context(&session), &mut photo);

    let downloads = fetches(&mut plugin);

    assert_eq!(plugin.intercept_hosts().len(), 2);
    assert_eq!(downloads[0].store.as_deref(), Some("77"));

    plugin.on_background_fetched(
        context(&session),
        &[Fetched {
            fetch: downloads[0].clone(),
            result: Ok(vibecord_plugin_api::FetchResponse {
                status: 200,
                content_type: Some("image/png".into()),
                body: Vec::new(),
            }),
        }],
    );

    let image = RequestHead {
        method: Method::GET,
        host: "media.discordapp.net".into(),
        path: "/attachments/50/77/cat.png".into(),
        query: Some("format=webp".into()),
    };

    assert!(!plugin.wants_request(&image));

    plugin.on_dispatch(context(&session), &mut delete("1"));

    assert!(plugin.wants_request(&image));

    let document = saved(&mut plugin).unwrap();
    let mut relaunched = configured(MessageLogger::default(), json!({ "save_images": true }));

    relaunched.restore(&document);

    assert!(relaunched.wants_request(&image));
    assert!(matches!(
        relaunched.on_request(
            context(&session),
            &mut RestRequest {
                head: image.clone(),
                body: None,
            },
        ),
        RequestFlow::Fetch(_)
    ));

    invoke(&mut relaunched, REMOVE_FROM_LOG, 1);

    let removals = fetches(&mut relaunched);

    assert_eq!(
        removals,
        vec![vibecord_plugin_api::Fetch::stored(Method::DELETE, "77")]
    );
    assert!(!relaunched.wants_request(&image));
}
