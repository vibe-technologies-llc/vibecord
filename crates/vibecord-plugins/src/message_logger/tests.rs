use http::Method;
use serde_json::json;
use vibecord_control::known::message_logger;
use vibecord_plugin_api::{FetchError, FetchResponse, FetchTarget, Opcode, Session};

use super::{
    dispatch::PageWindow,
    transfer::{FILE_OPTION, MergeCounts, merge_log},
    *,
};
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

fn tinted(plugin: &mut MessageLogger) -> Value {
    let session = Session::default();

    plugin
        .on_control(context(&session), message_logger::DELETED, &Value::Null)
        .unwrap()
}

#[test]
fn only_deleted_messages_are_named_for_the_tint_until_removed_from_the_log() {
    let session = Session::default();
    let mut plugin = logger();

    plugin.on_dispatch(context(&session), &mut created("1", "7", "gone"));
    plugin.on_dispatch(
        context(&session),
        &mut created("2", "7", "-# typed (deleted)"),
    );
    plugin.on_dispatch(context(&session), &mut edit("2", "edited"));

    assert_eq!(tinted(&mut plugin), json!({ "messages": [] }));

    plugin.on_dispatch(context(&session), &mut delete("1"));

    assert_eq!(tinted(&mut plugin), json!({ "messages": [1] }));

    invoke(&mut plugin, REMOVE_FROM_LOG, 1);

    assert_eq!(tinted(&mut plugin), json!({ "messages": [] }));
}

#[test]
fn a_deletion_drawn_in_another_style_is_not_tinted() {
    let session = Session::default();

    for style in ["red", "subtext"] {
        let mut plugin = configured(MessageLogger::default(), json!({ "deleted_style": style }));

        plugin.on_dispatch(context(&session), &mut created("1", "7", "gone"));
        plugin.on_dispatch(context(&session), &mut delete("1"));

        assert_eq!(tinted(&mut plugin), json!({ "messages": [] }), "{style}");
    }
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

fn history(settings: serde_json::Value, versions: &[&str]) -> String {
    let session = Session::default();
    let mut plugin = configured(MessageLogger::default(), settings);
    let id = Snowflake::minted(NOW, 0);
    let (first, later) = versions.split_first().unwrap();

    plugin.on_dispatch(context(&session), &mut created(&id.to_string(), "9", first));

    for version in later {
        plugin.on_dispatch(context(&session), &mut edit(&id.to_string(), version));
    }

    invoke(&mut plugin, EDIT_HISTORY, id.0).content
}

fn last_version(old: &str, new: &str) -> String {
    let report = history(json!({}), &[old, new]);
    let (_, last) = report.rsplit_once("<t:1765400000:f>\n").unwrap();

    last.to_owned()
}

#[test]
fn edit_history_marks_the_words_that_changed() {
    assert_eq!(
        last_version("the cat sat", "the black cat sat"),
        "> the **black** cat sat"
    );
    assert_eq!(
        last_version("the black cat sat", "the cat sat"),
        "> the ~~black~~ cat sat"
    );
    assert_eq!(
        last_version("the cat sat", "the dog sat"),
        "> the ~~cat~~**dog** sat"
    );
    assert_eq!(last_version("one two", "one"), "> one ~~two~~");
    assert_eq!(
        history(json!({}), &["a b", "a b c", "a c", "a c d"]),
        "**Edit history**\n<t:1765400000:f>\n> a b\n<t:1765400000:f>\n> a b **c**\n\
         <t:1765400000:f>\n> a ~~b~~ c\n<t:1765400000:f>\n> a c **d**"
    );
}

#[test]
fn edit_history_marks_close_and_reopen_at_line_breaks() {
    assert_eq!(
        last_version("start end", "start one\ntwo end"),
        "> start **one**\n> **two** end"
    );
    assert_eq!(
        last_version("keep\nold line\nmore", "keep"),
        "> keep\n> ~~old line~~\n> ~~more~~"
    );
}

#[test]
fn whitespace_edits_are_shown_without_marks() {
    assert_eq!(last_version("a b", "a  b"), "> a  b");
    assert_eq!(last_version("a b", "a\nb"), "> a\n> b");
    assert_eq!(last_version("a\nb", "a b"), "> a b");
}

#[test]
fn edit_history_escapes_the_message_in_a_diff() {
    let report = history(
        json!({}),
        &["**hi** @everyone", "**hi** @everyone ~~no~~ <@5>"],
    );

    assert!(report.contains("\n> **hi** @everyone\n"));
    assert!(
        report.ends_with("> \\*\\*hi\\*\\* @\u{200b}everyone **\\~\\~no\\~\\~ \\<@\u{200b}5\\>**")
    );
}

#[test]
fn edit_history_keeps_plain_links_usable_in_a_diff() {
    assert_eq!(
        last_version("see", "see https://a.example/@x/b_c_d"),
        "> see **https://a.example/@x/b_c_d**"
    );
    assert_eq!(
        last_version("see", "see https://a.example/**"),
        "> see **https://a.example/\\*\\***"
    );
}

#[test]
fn edit_history_shows_a_version_in_full_when_a_diff_would_not_help() {
    let long = "a ".repeat(600);
    let longer = format!("{long}**more**");

    assert_eq!(
        last_version("**one** two", "three *four*"),
        "> three *four*"
    );
    assert_eq!(
        last_version("say ```x```", "say **this**"),
        "> say **this**"
    );
    assert_eq!(last_version("say this", "say ```x```"), "> say ```x```");
    assert_eq!(last_version("gone", ""), format!("> *{NO_TEXT}*"));
    assert_eq!(last_version(&long, &longer), format!("> {longer}"));
}

#[test]
fn edit_history_can_still_show_every_version_in_full() {
    assert_eq!(
        history(
            json!({ "edit_history": "versions" }),
            &["the **cat**", "the dog"]
        ),
        "**Edit history**\n<t:1765400000:f>\n> the **cat**\n<t:1765400000:f>\n> the dog"
    );
}

#[test]
fn a_deleted_message_keeps_its_edits_and_deletion_line() {
    let session = Session::default();
    let mut plugin = logger();
    let id = Snowflake::minted(NOW, 0);

    plugin.on_dispatch(context(&session), &mut created(&id.to_string(), "9", "a b"));
    plugin.on_dispatch(context(&session), &mut edit(&id.to_string(), "a c"));
    plugin.on_dispatch(context(&session), &mut delete(&id.to_string()));

    assert_eq!(
        invoke(&mut plugin, EDIT_HISTORY, id.0).content,
        "**Edit history**\n<t:1765400000:f>\n> a b\n<t:1765400000:f>\n> a ~~b~~**c**\n\
         Deleted <t:1765400000:f>"
    );
}

#[test]
fn a_long_diffed_history_drops_the_oldest_versions_after_the_first() {
    let filler = "x".repeat(900);
    let versions: Vec<String> = (0..8).map(|n| format!("{filler} v{n}")).collect();
    let versions: Vec<&str> = versions.iter().map(String::as_str).collect();

    let report = history(json!({}), &versions);
    let full = history(json!({ "edit_history": "versions" }), &versions);

    assert!(report.chars().count() <= 4000);
    assert!(report.contains(&format!(
        "> {filler} v0\n-# 4 versions left out to fit one message.\n"
    )));
    assert!(report.ends_with("~~v6~~**v7**"));
    assert!(!report.contains("**v4**"));
    assert!(report.contains("**v5**"));
    assert!(full.chars().count() > 4000);
    assert!(!full.contains("left out"));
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

fn chat(
    plugin: &mut MessageLogger,
    command: &str,
    channel: u64,
    options: &[(&str, Value)],
) -> CommandReply {
    let session = Session::default();
    let options: Vec<(String, Value)> = options
        .iter()
        .map(|(name, value)| ((*name).to_owned(), value.clone()))
        .collect();

    plugin.on_chat_command(
        context(&session),
        &ChatInvocation {
            command,
            channel_id: Snowflake(channel),
            guild_id: Some(Snowflake(60)),
            options: &options,
        },
    )
}

fn message_log(plugin: &mut MessageLogger, channel: u64) -> String {
    chat(plugin, MESSAGE_LOG, channel, &[]).content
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
            "**alice** · deleted {STAMP}\n> hello\n\n**someone** · edited, sent <t:1420070400:R>\n> draft\n-# replaced {STAMP}\n> final\n-# Attachments: cat.png"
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

fn me() -> Session {
    Session {
        user_id: Some(Snowflake(1)),
        ..Session::default()
    }
}

fn dispatched(plugin: &mut MessageLogger, mut event: Dispatch) -> DispatchFlow {
    let session = me();

    plugin.on_dispatch(context(&session), &mut event)
}

fn posted(plugin: &mut MessageLogger, data: Value) {
    dispatched(plugin, Dispatch::new("MESSAGE_CREATE", Some(1), data));
}

fn kept_deletion(plugin: &mut MessageLogger, id: &str) -> bool {
    matches!(dispatched(plugin, delete(id)), DispatchFlow::Replace(_))
}

fn logged_after_deleting(plugin: &mut MessageLogger, data: Value) -> bool {
    let id = data["id"].as_str().unwrap().to_owned();

    posted(plugin, data);
    kept_deletion(plugin, &id)
}

fn from(id: &str, author: &str, channel: &str, guild: &str) -> Value {
    json!({ "id": id, "channel_id": channel, "guild_id": guild, "author": { "id": author }, "content": "x" })
}

#[test]
fn listed_people_channels_and_servers_are_left_out_or_kept_alone() {
    let mut ignoring = configured(
        MessageLogger::default(),
        json!({ "users": "7", "channels": "50, 400", "servers": "60" }),
    );
    let mut only = configured(
        MessageLogger::default(),
        json!({ "list_mode": "only", "users": "7", "channels": "50" }),
    );
    let tree = json!({ "guilds": [{ "id": "61", "channels": [
        { "id": "400" },
        { "id": "500", "parent_id": "400" },
    ], "threads": [{ "id": "600", "parent_id": "500" }] }] });

    dispatched(&mut ignoring, Dispatch::new("READY", Some(1), tree));

    assert!(!logged_after_deleting(
        &mut ignoring,
        from("1", "7", "51", "61")
    ));
    assert!(!logged_after_deleting(
        &mut ignoring,
        from("2", "8", "50", "61")
    ));
    assert!(!logged_after_deleting(
        &mut ignoring,
        from("3", "8", "51", "60")
    ));
    assert!(!logged_after_deleting(
        &mut ignoring,
        from("4", "8", "600", "61")
    ));
    assert!(logged_after_deleting(
        &mut ignoring,
        from("5", "8", "51", "61")
    ));

    assert!(logged_after_deleting(&mut only, from("1", "7", "51", "61")));
    assert!(logged_after_deleting(&mut only, from("2", "8", "50", "61")));
    assert!(!logged_after_deleting(
        &mut only,
        from("3", "8", "51", "61")
    ));
}

#[test]
fn webhooks_are_left_out_but_not_interaction_replies() {
    let mut plugin = configured(MessageLogger::default(), json!({ "ignore_webhooks": true }));
    let mut hook = from("1", "8", "50", "60");
    let mut reply = from("2", "8", "50", "60");

    hook["webhook_id"] = json!("99");
    reply["webhook_id"] = json!("99");
    reply["interaction_metadata"] = json!({ "id": "3" });

    assert!(!logged_after_deleting(&mut plugin, hook));
    assert!(logged_after_deleting(&mut plugin, reply));
}

#[test]
fn muted_servers_categories_and_channels_are_left_out_until_unmuted() {
    let mut plugin = configured(MessageLogger::default(), json!({ "ignore_muted": true }));
    let ready = json!({
        "guilds": [{ "id": "60", "channels": [
            { "id": "400" },
            { "id": "500", "parent_id": "400" },
            { "id": "501" },
        ] }],
        "user_guild_settings": { "partial": false, "entries": [
            { "guild_id": "60", "muted": false, "channel_overrides": [
                { "channel_id": "400", "muted": true },
                { "channel_id": "501", "muted": true, "mute_config": { "end_time": "2020-01-01T00:00:00+00:00" } },
            ] },
            { "guild_id": "61", "muted": true, "channel_overrides": [] },
            { "guild_id": null, "muted": false, "channel_overrides": [{ "channel_id": "70", "muted": true }] },
        ] },
    });

    dispatched(&mut plugin, Dispatch::new("READY", Some(1), ready));

    assert!(!logged_after_deleting(
        &mut plugin,
        from("1", "8", "500", "60")
    ));
    assert!(logged_after_deleting(
        &mut plugin,
        from("2", "8", "501", "60")
    ));
    assert!(!logged_after_deleting(
        &mut plugin,
        from("3", "8", "90", "61")
    ));
    assert!(!logged_after_deleting(
        &mut plugin,
        json!({ "id": "4", "channel_id": "70", "author": { "id": "8" }, "content": "x" })
    ));

    posted(&mut plugin, from("5", "8", "501", "60"));
    dispatched(
        &mut plugin,
        Dispatch::new(
            "USER_GUILD_SETTINGS_UPDATE",
            Some(2),
            json!({ "guild_id": "60", "muted": true, "channel_overrides": [] }),
        ),
    );

    assert!(!kept_deletion(&mut plugin, "5"));
    assert!(!logged_after_deleting(
        &mut plugin,
        from("6", "8", "501", "60")
    ));

    dispatched(
        &mut plugin,
        Dispatch::new(
            "USER_GUILD_SETTINGS_UPDATE",
            Some(3),
            json!({ "guild_id": "60", "muted": false, "channel_overrides": [] }),
        ),
    );

    assert!(logged_after_deleting(
        &mut plugin,
        from("7", "8", "500", "60")
    ));
}

#[test]
fn ignoring_muted_asks_discord_for_every_guild_setting() {
    let session = Session::default();
    let mut plugin = configured(MessageLogger::default(), json!({ "ignore_muted": true }));
    let mut identify = GatewayCommand {
        op: Opcode::IDENTIFY,
        data: json!({ "client_state": { "user_guild_settings_version": 4, "guild_versions": { "1": "2" } } }),
    };

    plugin.on_command(context(&session), &mut identify);

    assert!(plugin.wants_command(Opcode::IDENTIFY));
    assert!(!logger().wants_command(Opcode::IDENTIFY));
    assert_eq!(
        identify.data["client_state"],
        json!({ "user_guild_settings_version": -1, "guild_versions": {} })
    );
}

fn after(minutes: i64) -> HookContext<'static> {
    static SESSION: std::sync::LazyLock<Session> = std::sync::LazyLock::new(Session::default);

    HookContext {
        session: &SESSION,
        now: Timestamp::from_unix_millis(NOW.unix_millis + minutes * MILLIS_PER_MINUTE),
    }
}

#[test]
fn old_entries_are_forgotten_after_the_kept_minutes() {
    let mut plugin = configured(MessageLogger::default(), json!({ "keep_minutes": 5 }));

    posted(&mut plugin, from("1", "8", "50", "60"));
    posted(&mut plugin, from("2", "8", "50", "60"));
    dispatched(&mut plugin, delete("1"));
    dispatched(&mut plugin, edit("2", "changed"));

    plugin.on_dispatch(after(4), &mut created("3", "8", "x"));

    assert_eq!(plugin.log.len(), 2);

    plugin.on_dispatch(after(6), &mut created("4", "8", "x"));

    assert!(plugin.log.is_empty());
    assert!(!plugin.messages.contains_key(&Snowflake(1)));
    assert!(plugin.messages[&Snowflake(2)].history.is_empty());
    assert_eq!(saved(&mut plugin).unwrap()["log"], json!([]));
}

#[test]
fn forgetting_at_launch_drops_the_log_and_the_saved_files() {
    let mut plugin = configured(
        MessageLogger::default(),
        json!({ "forget_at_launch": true }),
    );

    plugin.restore(&json!({
        "version": 3,
        "log": [{ "id": "1", "channel_id": "50", "content": "x" }],
        "images": [{ "id": "77", "message_id": "1", "size": 5, "content_type": "image/png" }],
    }));

    let queued = crate::testing::Queued::of(plugin.take_effects());

    assert!(plugin.log.is_empty());
    assert_eq!(
        queued.fetches,
        [vibecord_plugin_api::Fetch::stored(Method::DELETE, "77")]
    );
    assert_eq!(queued.saves.last().unwrap()["log"], json!([]));
    assert_eq!(queued.saves.last().unwrap()["images"], json!([]));
}

fn filled(entries: u64, author: &str) -> MessageLogger {
    let mut plugin = logger();

    for id in 1..=entries {
        posted(
            &mut plugin,
            json!({ "id": id.to_string(), "channel_id": "50", "author": { "id": author }, "content": format!("message {id} {}", "w".repeat(150)) }),
        );
        dispatched(&mut plugin, delete(&id.to_string()));
    }

    plugin
}

#[test]
fn the_newest_of_a_hundred_entries_is_on_the_first_page() {
    let mut plugin = filled(100, "8");

    let first = message_log(&mut plugin, 50);
    let last_page = chat(&mut plugin, MESSAGE_LOG, 50, &[("page", json!(100))]).content;

    assert!(first.starts_with("**someone** · deleted"));
    assert!(first.contains("message 100 "));
    assert!(!first.contains("message 1 "));
    assert!(first.chars().count() <= 4000);
    assert!(first.lines().last().unwrap().starts_with("-# Page 1 of "));
    assert!(last_page.starts_with("There are only "));

    let mut page = 1;
    let mut seen = 0;

    loop {
        let answer = chat(&mut plugin, MESSAGE_LOG, 50, &[("page", json!(page))]).content;

        seen += answer.matches("· deleted").count();

        assert!(answer.chars().count() <= 4000);
        assert!(answer.lines().any(|line| line.ends_with(&"w".repeat(150))));

        if answer.ends_with("· 0 older left") {
            break;
        }

        page += 1;
    }

    assert_eq!(seen, 100);
}

#[test]
fn an_entry_longer_than_a_page_is_cut_short() {
    let mut plugin = logger();

    posted(
        &mut plugin,
        json!({ "id": "1", "channel_id": "50", "author": { "id": "8" }, "content": "é".repeat(6000) }),
    );
    dispatched(&mut plugin, delete("1"));

    let answer = message_log(&mut plugin, 50);

    assert!(answer.chars().count() <= 4000);
    assert!(answer.ends_with('…'));
}

#[test]
fn the_log_can_be_narrowed_to_a_person_or_widened_to_everywhere() {
    let mut plugin = logger();

    for (id, author, channel) in [("1", "7", "50"), ("2", "8", "50"), ("3", "7", "51")] {
        posted(&mut plugin, from(id, author, channel, "60"));
        dispatched(&mut plugin, delete(id));
    }

    let here = chat(&mut plugin, MESSAGE_LOG, 50, &[("user", json!("7"))]).content;
    let everywhere = chat(&mut plugin, MESSAGE_LOG, 50, &[("everywhere", json!(true))]).content;

    assert_eq!(here.matches("· deleted").count(), 1);
    assert_eq!(everywhere.matches("· deleted").count(), 3);
    assert!(everywhere.contains("<#51>"));
}

#[test]
fn clearing_a_channel_survives_a_relaunch_and_takes_tombstones_away() {
    let mut plugin = logger();

    for (id, channel) in [("1", "50"), ("2", "51"), ("3", "50")] {
        posted(&mut plugin, from(id, "8", channel, "60"));
    }

    dispatched(&mut plugin, delete("1"));
    dispatched(&mut plugin, delete("2"));
    dispatched(&mut plugin, edit("3", "changed"));

    let reply = chat(
        &mut plugin,
        MESSAGE_LOG_CLEAR,
        50,
        &[("where", json!("channel"))],
    );
    let document = saved(&mut plugin).unwrap();

    assert_eq!(reply.content, "Cleared 2 logged messages for this channel.");
    assert_eq!(reply.dispatches.len(), 1);
    assert_eq!(reply.dispatches[0].name, "MESSAGE_DELETE");
    assert_eq!(reply.dispatches[0].data["id"], json!("1"));

    let mut relaunched = logger();

    relaunched.restore(&document);

    assert!(message_log(&mut relaunched, 50).starts_with("Message Logger has saved no"));
    assert!(message_log(&mut relaunched, 51).contains("· deleted"));

    let reply = chat(
        &mut plugin,
        MESSAGE_LOG_CLEAR,
        50,
        &[("where", json!("everything"))],
    );

    assert_eq!(reply.content, "Cleared 1 logged messages everywhere.");
    assert_eq!(saved(&mut plugin).unwrap()["log"], json!([]));
    assert!(
        chat(&mut plugin, MESSAGE_LOG_CLEAR, 50, &[])
            .content
            .starts_with("Choose")
    );
}

fn hide_from_loggers<'a>(message: &'a Value) -> MessageInvocation<'a> {
    MessageInvocation {
        command: HIDE_FROM_LOGGERS,
        message_id: Snowflake(5),
        channel_id: Snowflake(50),
        guild_id: None,
        message: Some(message),
    }
}

fn answered(fetch: &vibecord_plugin_api::Fetch, status: u16) -> Fetched {
    Fetched {
        fetch: fetch.clone(),
        result: Ok(FetchResponse {
            status,
            content_type: None,
            body: Vec::new(),
        }),
    }
}

#[test]
fn hiding_from_loggers_edits_then_deletes_and_logs_neither_step() {
    let session = me();
    let mut plugin = configured(
        MessageLogger::default(),
        json!({ "ignore_own_edits": false, "ignore_own_deletes": false, "placeholder": "nothing" }),
    );
    let own = from("5", "1", "50", "60");
    let invocation = hide_from_loggers(&own);

    posted(&mut plugin, own.clone());

    let edit_step = plugin.on_message_command(context(&session), &invocation);
    let echo = dispatched(&mut plugin, edit("5", "nothing"));
    let delete_step = plugin.on_fetched(
        context(&session),
        Invocation::Message(invocation),
        &[answered(&edit_step.fetches[0], 200)],
    );

    assert!(plugin.wants_command_target(HIDE_FROM_LOGGERS, Snowflake(5)));
    assert_eq!(edit_step.fetches[0].method, Method::PATCH);
    assert_eq!(
        edit_step.fetches[0].body,
        Some(json!({ "content": "nothing" }))
    );
    assert_eq!(
        edit_step.fetches[0].target,
        FetchTarget::Discord {
            route: "/channels/50/messages/5".into()
        }
    );
    assert_eq!(echo, DispatchFlow::Forward);
    assert_eq!(delete_step.fetches[0].method, Method::DELETE);
    assert_eq!(dispatched(&mut plugin, delete("5")), DispatchFlow::Forward);
    assert!(plugin.log.is_empty());
}

#[test]
fn a_refused_edit_deletes_nothing_and_others_messages_are_refused() {
    let session = me();
    let mut plugin = logger();
    let own = from("5", "1", "50", "60");
    let other = from("5", "8", "50", "60");

    let step = plugin.on_message_command(context(&session), &hide_from_loggers(&own));
    let refused = plugin.on_fetched(
        context(&session),
        Invocation::Message(hide_from_loggers(&own)),
        &[answered(&step.fetches[0], 403)],
    );
    let not_mine = plugin.on_message_command(context(&session), &hide_from_loggers(&other));

    assert!(refused.fetches.is_empty());
    assert!(refused.content.starts_with("Discord refused the edit"));
    assert!(not_mine.fetches.is_empty());
    assert!(not_mine.content.contains("your own"));
}

fn fetched_body(fetch: &vibecord_plugin_api::Fetch, status: u16, body: Vec<u8>) -> Fetched {
    Fetched {
        fetch: fetch.clone(),
        result: Ok(FetchResponse {
            status,
            content_type: None,
            body,
        }),
    }
}

fn fetched_error(fetch: &vibecord_plugin_api::Fetch, error: FetchError) -> Fetched {
    Fetched {
        fetch: fetch.clone(),
        result: Err(error),
    }
}

fn finish_chat_fetch(
    plugin: &mut MessageLogger,
    command: &str,
    options: &[(&str, Value)],
    fetched: &[Fetched],
) -> CommandReply {
    let session = Session::default();
    let owned: Vec<(String, Value)> = options
        .iter()
        .map(|(name, value)| ((*name).to_owned(), value.clone()))
        .collect();

    plugin.on_fetched(
        context(&session),
        Invocation::Chat(ChatInvocation {
            command,
            channel_id: Snowflake(50),
            guild_id: Some(Snowflake(60)),
            options: &owned,
        }),
        fetched,
    )
}

#[test]
fn export_imported_into_fresh_plugin_matches_and_shows_deleted_message_on_page() {
    let session = Session::default();
    let mut source = logger();

    source.on_dispatch(context(&session), &mut created("10", "9", "first"));
    source.on_dispatch(context(&session), &mut edit("10", "second"));
    source.on_dispatch(context(&session), &mut created("20", "9", "gone"));
    source.on_dispatch(context(&session), &mut delete("20"));
    saved(&mut source);

    let export_step = chat(&mut source, MESSAGE_LOG_EXPORT, 50, &[]);

    assert_eq!(export_step.fetches.len(), 1);
    assert_eq!(export_step.fetches[0].method, Method::PUT);
    assert_eq!(
        export_step.fetches[0].target,
        FetchTarget::Stored {
            key: format!("message-log-{}.json", NOW.unix_millis),
        }
    );

    let bytes = export_step.fetches[0]
        .raw
        .as_ref()
        .expect("export writes raw bytes")
        .data
        .clone();
    let exported: Value = serde_json::from_slice(&bytes).unwrap();

    assert_eq!(exported["version"], json!(LOG_VERSION));
    assert!(exported.get("images").is_none());
    assert_eq!(exported["log"].as_array().unwrap().len(), 2);

    let export_reply = finish_chat_fetch(
        &mut source,
        MESSAGE_LOG_EXPORT,
        &[],
        &[answered(&export_step.fetches[0], 204)],
    );

    assert!(export_reply.content.contains("2 messages"));
    assert!(export_reply.content.contains(&format!(
        "plugins/message-logger/message-log-{}.json",
        NOW.unix_millis
    )));
    assert!(export_reply.content.contains("not encrypted"));
    assert!(export_reply.content.contains("other people's messages"));
    assert!(export_reply.content.contains("/message-log-clear"));

    let mut target = logger();
    let options = [(FILE_OPTION, json!("from-other-machine"))];

    let import_step = chat(&mut target, MESSAGE_LOG_IMPORT, 50, &options);

    assert_eq!(import_step.fetches.len(), 1);
    assert_eq!(import_step.fetches[0].method, Method::GET);
    assert_eq!(
        import_step.fetches[0].target,
        FetchTarget::Stored {
            key: "from-other-machine.json".into(),
        }
    );

    let import_reply = finish_chat_fetch(
        &mut target,
        MESSAGE_LOG_IMPORT,
        &options,
        &[fetched_body(&import_step.fetches[0], 200, bytes)],
    );

    assert_eq!(target.log, source.log);
    assert!(import_reply.content.contains("2 added"));
    assert!(import_reply.content.contains("0 merged"));
    assert!(
        import_reply
            .content
            .contains("when their channel is next loaded")
    );
    assert!(saved(&mut target).is_some());

    let mut page = RestResponse {
        status: 200,
        body: Some(json!([
            { "id": "30", "channel_id": "50", "author": { "id": "9" }, "content": "after" },
            { "id": "10", "channel_id": "50", "author": { "id": "9" }, "content": "second" },
        ])),
    };

    target.on_response(
        context(&session),
        &head(Method::GET, "/api/v9/channels/50/messages"),
        &mut page,
    );

    let ids: Vec<&str> = page
        .body
        .as_ref()
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|message| message["id"].as_str())
        .collect();

    assert_eq!(ids, vec!["30", "20", "10"]);
    assert_eq!(
        page.body.as_ref().unwrap()[1]["content"],
        json!("-# gone (deleted)")
    );
}

#[test]
fn merge_log_applies_every_merge_and_sanitisation_rule() {
    let t1 = Timestamp::from_unix_millis(1_000);
    let t2 = Timestamp::from_unix_millis(2_000);
    let t3 = Timestamp::from_unix_millis(3_000);
    let t4 = Timestamp::from_unix_millis(4_000);

    let local_with_message = Logged {
        id: Snowflake(1),
        channel: Snowflake(50),
        author: "local-author".into(),
        content: "local-text".into(),
        attachments: vec!["local.png".into()],
        versions: vec![Version {
            content: "v2".into(),
            replaced_at: t2,
        }],
        deleted_at: Some(t4),
        message: Some(json!({ "id": "1", "channel_id": "50", "content": "local-text" })),
    };
    let local_without_message = Logged {
        id: Snowflake(2),
        channel: Snowflake(50),
        author: "alice".into(),
        content: "kept".into(),
        attachments: Vec::new(),
        versions: Vec::new(),
        deleted_at: None,
        message: None,
    };

    let mut log = VecDeque::from([local_with_message, local_without_message]);
    let incoming = vec![
        json!({
            "id": "1",
            "channel_id": "50",
            "author": "remote-author",
            "content": "remote-text",
            "attachments": ["remote.png"],
            "versions": [
                { "content": "v1", "replaced_at": t1.unix_millis },
                { "content": "v2", "replaced_at": t2.unix_millis },
            ],
            "deleted_at": t3.unix_millis,
            "message": { "id": "1", "channel_id": "50", "content": "remote-text" },
        }),
        json!({
            "id": "2",
            "channel_id": "50",
            "author": "alice",
            "content": "other",
            "attachments": [],
            "versions": [],
            "deleted_at": null,
            "message": { "id": "2", "channel_id": "50", "content": "filled" },
        }),
        json!({
            "id": "3",
            "channel_id": "50",
            "author": "bob",
            "content": "wrong-id",
            "attachments": [],
            "versions": [],
            "deleted_at": t1.unix_millis,
            "message": { "id": "999", "channel_id": "50", "content": "spoof" },
        }),
        json!({
            "id": "4",
            "channel_id": "50",
            "author": "carol",
            "content": "wrong-channel",
            "attachments": [],
            "versions": [],
            "deleted_at": t2.unix_millis,
            "message": { "id": "4", "channel_id": "999", "content": "spoof" },
        }),
        json!({
            "id": "5",
            "channel_id": "50",
            "author": "dave",
            "content": "no-timestamp",
            "attachments": [],
            "versions": [],
            "deleted_at": null,
            "message": null,
        }),
        json!({ "not_a_logged_entry": true }),
    ];

    let counts = merge_log(&mut log, &incoming);

    assert_eq!(
        counts,
        MergeCounts {
            added: 3,
            merged: 2,
            unreadable: 1,
        }
    );

    let ordered_ids: Vec<Snowflake> = log.iter().map(|entry| entry.id).collect();

    assert_eq!(
        ordered_ids,
        vec![
            Snowflake(2),
            Snowflake(5),
            Snowflake(3),
            Snowflake(4),
            Snowflake(1),
        ]
    );

    let merged_one = log.iter().find(|entry| entry.id == Snowflake(1)).unwrap();

    assert_eq!(merged_one.author, "local-author");
    assert_eq!(merged_one.content, "local-text");
    assert_eq!(merged_one.attachments, vec!["local.png".to_owned()]);
    assert_eq!(
        merged_one.message,
        Some(json!({ "id": "1", "channel_id": "50", "content": "local-text" }))
    );
    assert_eq!(merged_one.deleted_at, Some(t3));
    assert_eq!(
        merged_one.versions,
        vec![
            Version {
                content: "v1".into(),
                replaced_at: t1,
            },
            Version {
                content: "v2".into(),
                replaced_at: t2,
            },
        ]
    );

    let merged_two = log.iter().find(|entry| entry.id == Snowflake(2)).unwrap();

    assert_eq!(merged_two.content, "kept");
    assert_eq!(
        merged_two.message,
        Some(json!({ "id": "2", "channel_id": "50", "content": "filled" }))
    );

    let wrong_id = log.iter().find(|entry| entry.id == Snowflake(3)).unwrap();
    let wrong_channel = log.iter().find(|entry| entry.id == Snowflake(4)).unwrap();

    assert_eq!(wrong_id.message, None);
    assert_eq!(wrong_channel.message, None);
}

#[test]
fn importing_the_same_file_twice_changes_nothing_the_second_time() {
    let mut plugin = logger();
    let payload = json!({
        "version": LOG_VERSION,
        "log": [{
            "id": "10",
            "channel_id": "50",
            "author": "alice",
            "content": "hello",
            "attachments": [],
            "versions": [],
            "deleted_at": NOW.unix_millis,
            "message": { "id": "10", "channel_id": "50", "content": "hello" },
        }],
    })
    .to_string()
    .into_bytes();
    let options = [(FILE_OPTION, json!("backup.json"))];

    let first_step = chat(&mut plugin, MESSAGE_LOG_IMPORT, 50, &options);
    let first_reply = finish_chat_fetch(
        &mut plugin,
        MESSAGE_LOG_IMPORT,
        &options,
        &[fetched_body(&first_step.fetches[0], 200, payload.clone())],
    );

    assert!(first_reply.content.contains("1 added"));
    assert!(saved(&mut plugin).is_some());

    let log_after_first = plugin.log.clone();
    let second_step = chat(&mut plugin, MESSAGE_LOG_IMPORT, 50, &options);
    let second_reply = finish_chat_fetch(
        &mut plugin,
        MESSAGE_LOG_IMPORT,
        &options,
        &[fetched_body(&second_step.fetches[0], 200, payload)],
    );

    assert_eq!(plugin.log, log_after_first);
    assert_eq!(saved(&mut plugin), None);
    assert!(second_reply.content.contains("nothing changed"));
    assert!(second_reply.content.contains("0 added"));
    assert!(second_reply.content.contains("1 merged"));
}

#[test]
fn import_trims_to_log_size_keeping_newest_expires_old_and_ignores_filters_and_images() {
    let mut plugin = configured(
        MessageLogger::default(),
        json!({
            "log_size": 2,
            "keep_minutes": 10,
            "list_mode": "only",
            "users": "999",
            "ignore_bots": true,
            "ignore_own_deletes": true,
        }),
    );

    plugin.restore(&json!({
        "version": LOG_VERSION,
        "log": [],
        "images": [{
            "id": "777",
            "message_id": "1",
            "size": 123,
            "content_type": "image/png",
        }],
    }));
    saved(&mut plugin);

    let too_old = NOW.unix_millis - 20 * MILLIS_PER_MINUTE;
    let older = NOW.unix_millis - 2 * MILLIS_PER_MINUTE;
    let newer = NOW.unix_millis - MILLIS_PER_MINUTE;
    let newest = NOW.unix_millis;

    let payload = json!({
        "version": LOG_VERSION,
        "images": [{
            "id": "888",
            "message_id": "2",
            "size": 456,
            "content_type": "image/png",
        }],
        "log": [
            { "id": "1", "channel_id": "50", "author": "a", "content": "expired", "attachments": [], "versions": [], "deleted_at": too_old, "message": null },
            { "id": "2", "channel_id": "50", "author": "b", "content": "trimmed", "attachments": [], "versions": [], "deleted_at": older, "message": null },
            { "id": "3", "channel_id": "50", "author": "c", "content": "kept-1", "attachments": [], "versions": [], "deleted_at": newer, "message": null },
            { "id": "4", "channel_id": "50", "author": "d", "content": "kept-2", "attachments": [], "versions": [], "deleted_at": newest, "message": null },
        ],
    })
    .to_string()
    .into_bytes();
    let options = [(FILE_OPTION, json!("trim.json"))];

    let step = chat(&mut plugin, MESSAGE_LOG_IMPORT, 50, &options);
    let reply = finish_chat_fetch(
        &mut plugin,
        MESSAGE_LOG_IMPORT,
        &options,
        &[fetched_body(&step.fetches[0], 200, payload)],
    );

    let kept_ids: Vec<Snowflake> = plugin.log.iter().map(|entry| entry.id).collect();
    let document = saved(&mut plugin).expect("import saved once");

    assert_eq!(kept_ids, vec![Snowflake(3), Snowflake(4)]);
    assert!(reply.content.contains("4 added"));
    assert!(reply.content.contains("2 not kept"));
    assert_eq!(document["images"].as_array().unwrap().len(), 1);
    assert_eq!(document["images"][0]["id"], json!("777"));
}

#[test]
fn import_accepts_versions_one_and_two_and_refuses_unknown_versions_and_non_json() {
    let mut plugin = logger();
    let options = [(FILE_OPTION, json!("old.json"))];

    let v1 = json!({
        "version": FIRST_LOG_VERSION,
        "log": [{
            "id": "1",
            "channel_id": "50",
            "author": "alice",
            "content": "from-v1",
            "attachments": [],
            "versions": [],
            "deleted_at": NOW.unix_millis,
        }],
    })
    .to_string()
    .into_bytes();
    let v2 = json!({
        "version": SECOND_LOG_VERSION,
        "log": [{
            "id": "2",
            "channel_id": "50",
            "author": "bob",
            "content": "from-v2",
            "attachments": [],
            "versions": [],
            "deleted_at": NOW.unix_millis,
            "message": { "id": "2", "channel_id": "50", "content": "from-v2" },
        }],
    })
    .to_string()
    .into_bytes();

    let step1 = chat(&mut plugin, MESSAGE_LOG_IMPORT, 50, &options);
    let reply1 = finish_chat_fetch(
        &mut plugin,
        MESSAGE_LOG_IMPORT,
        &options,
        &[fetched_body(&step1.fetches[0], 200, v1)],
    );
    let step2 = chat(&mut plugin, MESSAGE_LOG_IMPORT, 50, &options);
    let reply2 = finish_chat_fetch(
        &mut plugin,
        MESSAGE_LOG_IMPORT,
        &options,
        &[fetched_body(&step2.fetches[0], 200, v2)],
    );

    assert!(reply1.content.contains("1 added"));
    assert!(reply2.content.contains("1 added"));
    assert_eq!(plugin.log.len(), 2);

    let unknown_version = json!({ "version": 99, "log": [] }).to_string().into_bytes();
    let step_ver = chat(&mut plugin, MESSAGE_LOG_IMPORT, 50, &options);

    let reply_ver = finish_chat_fetch(
        &mut plugin,
        MESSAGE_LOG_IMPORT,
        &options,
        &[fetched_body(&step_ver.fetches[0], 200, unknown_version)],
    );

    let step_bad = chat(&mut plugin, MESSAGE_LOG_IMPORT, 50, &options);
    let reply_bad = finish_chat_fetch(
        &mut plugin,
        MESSAGE_LOG_IMPORT,
        &options,
        &[fetched_body(
            &step_bad.fetches[0],
            200,
            b"not json".to_vec(),
        )],
    );

    assert!(reply_ver.content.contains("version 99"));
    assert!(reply_bad.content.contains("not valid JSON"));
    assert_ne!(reply_ver.content, reply_bad.content);
}

#[test]
fn export_and_import_refuse_empty_disabled_missing_invalid_and_failed_writes() {
    let mut plugin = logger();

    let empty_export = chat(&mut plugin, MESSAGE_LOG_EXPORT, 50, &[]);

    assert!(empty_export.fetches.is_empty());
    assert!(empty_export.content.contains("no saved messages"));

    let missing_options = [(FILE_OPTION, json!("absent"))];
    let missing_step = chat(&mut plugin, MESSAGE_LOG_IMPORT, 50, &missing_options);

    let missing_reply = finish_chat_fetch(
        &mut plugin,
        MESSAGE_LOG_IMPORT,
        &missing_options,
        &[answered(&missing_step.fetches[0], 404)],
    );

    assert!(
        missing_reply
            .content
            .contains("plugins/message-logger/absent.json")
    );

    let bad_key_options = [(FILE_OPTION, json!("../escape"))];
    let bad_key_step = chat(&mut plugin, MESSAGE_LOG_IMPORT, 50, &bad_key_options);

    let bad_key_reply = finish_chat_fetch(
        &mut plugin,
        MESSAGE_LOG_IMPORT,
        &bad_key_options,
        &[fetched_error(
            &bad_key_step.fetches[0],
            FetchError::InvalidStoreKey {
                key: "../escape.json".into(),
            },
        )],
    );

    assert!(bad_key_reply.content.contains("not a plain file name"));

    let mut disabled = configured(MessageLogger::default(), json!({ "log_size": 0 }));

    let disabled_reply = chat(&mut disabled, MESSAGE_LOG_IMPORT, 50, &missing_options);

    assert!(disabled_reply.fetches.is_empty());
    assert!(disabled_reply.content.contains("log_size"));

    let session = Session::default();

    plugin.on_dispatch(context(&session), &mut created("1", "9", "hi"));
    plugin.on_dispatch(context(&session), &mut delete("1"));

    let failed_step = chat(&mut plugin, MESSAGE_LOG_EXPORT, 50, &[]);
    let failed_reply = finish_chat_fetch(
        &mut plugin,
        MESSAGE_LOG_EXPORT,
        &[],
        &[fetched_error(
            &failed_step.fetches[0],
            FetchError::FileStore {
                key: format!("message-log-{}.json", NOW.unix_millis),
            },
        )],
    );

    assert!(failed_reply.content.contains("Could not write"));
}

fn page_as_me(plugin: &mut MessageLogger, messages: Vec<Value>) -> Vec<Value> {
    let session = me();
    let mut response = RestResponse {
        status: 200,
        body: Some(Value::Array(messages)),
    };

    plugin.on_response(
        context(&session),
        &head(Method::GET, "/api/v9/channels/50/messages"),
        &mut response,
    );

    match response.body {
        Some(Value::Array(page)) => page,
        other => panic!("expected a page, got {other:?}"),
    }
}

#[test]
fn own_deletions_logged_earlier_stay_out_of_view_while_ignored() {
    let own = me().user_id.unwrap().0.to_string();
    let build = |plugin: &mut MessageLogger| {
        let nobody = Session::default();

        for (id, author) in [("20", own.as_str()), ("21", "777")] {
            plugin.on_dispatch(context(&nobody), &mut created(id, author, "gone"));
            plugin.on_dispatch(context(&nobody), &mut delete(id));
        }
    };
    let loaded = || vec![message("30", "777", "x"), message("10", "777", "y")];

    let mut ignoring = relaunched_with(build);
    let mut keeping = configured(
        relaunched_with(build),
        json!({ "ignore_own_deletes": false }),
    );

    assert_eq!(
        ids(&page_as_me(&mut keeping, loaded())),
        ["30", "21", "20", "10"]
    );
    assert_eq!(
        ids(&page_as_me(&mut ignoring, loaded())),
        ["30", "21", "10"]
    );

    let mut turned_on = configured(keeping, json!({ "ignore_own_deletes": true }));

    assert_eq!(
        ids(&page_as_me(&mut turned_on, loaded())),
        ["30", "21", "10"]
    );
}

#[test]
fn own_edits_logged_earlier_are_not_taken_up_again_while_ignored() {
    let own = me().user_id.unwrap().0.to_string();
    let mut plugin = relaunched_with(|plugin| {
        let nobody = Session::default();

        plugin.on_dispatch(context(&nobody), &mut created("1", &own, "first"));
        plugin.on_dispatch(context(&nobody), &mut edit("1", "second"));
    });

    page_as_me(&mut plugin, vec![message("1", &own, "third")]);

    assert!(!plugin.messages.contains_key(&Snowflake(1)));
}
