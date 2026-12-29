use std::{
    cmp::Reverse,
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, ChatOption, ChatOptionKind, CommandReply, Dispatch, Effect, Fetch,
    Fetched, HookContext, Invocation, MAX_FETCHES_PER_ROUND, Notice, Plugin, PluginMeta, Timestamp,
};

use crate::{background, exported_file, refusal};

const PLUGIN_ID: &str = "save-favorite-gifs";
const COMMAND: &str = "favorite-gifs";
const CHECK_OPTION: &str = "check";
const EXPORT_OPTION: &str = "export";
const SETTINGS_TAG: &str = "settings";
const CHECK_TAG: &str = "check:";
const EXPORT_TAG_PREFIX: &str = "export:";
const EXPORT_AFTER_CHECK_TAG_PREFIX: &str = "export-checked:";
const SETTINGS_ROUTE: &str = "/users/@me/settings-proto/2";
const FAVORITES_FIELD: u64 = 2;
const GIF_ENTRY_FIELD: u64 = 1;
const KEY_FIELD: u64 = 1;
const VALUE_FIELD: u64 = 2;
const SOURCE_FIELD: u64 = 2;
const ORDER_FIELD: u64 = 5;
const MAX_ENCODED_BYTES: usize = 4 * 1024 * 1024;
const MAX_FAVORITES: usize = 10_000;
const MAX_CHECKED: usize = 100;
const INLINE_ROUNDS: usize = 3;
const INLINE_ROUNDS_WITH_EXPORT: usize = 2;
const EXPORT_VERSION: u64 = 1;
const UNCHECKED_STATUS: &str = "unchecked";
const MAX_REPLY_CHARS: usize = 3800;
const MAX_LINK_CHARS: usize = 300;
const NOT_FOUND: u16 = 404;
const GONE: u16 = 410;
const HTTPS: &str = "https://";
const TITLE: &str = "Favourite GIFs";
const UNREADABLE: &str = "Your favourite GIFs could not be read from Discord's settings.";
const BUSY: &str = "The links are still being checked; a notification says when it is done.";
const EXPORT_NOTE: &str = "-# This file is not encrypted and stays until you delete it.";

static META: PluginMeta = PluginMeta {
    id: PLUGIN_ID,
    name: "Save Favorite GIFs",
    description: "Adds /favorite-gifs: count your favourite GIFs, find dead links when asked with check (by asking each link's host), and export the list to vibecord's data folder.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[ChatCommand {
        name: COMMAND,
        description: "Count, check or export your favourite GIFs",
        options: &[
            ChatOption {
                name: CHECK_OPTION,
                description: "Also check links still load: one request to its host for each, up to 100",
                kind: ChatOptionKind::Bool,
                required: false,
            },
            ChatOption {
                name: EXPORT_OPTION,
                description: "Save the list to a JSON file in vibecord's data folder",
                kind: ChatOptionKind::Bool,
                required: false,
            },
        ],
    }],
    settings: &[],
};

#[derive(Clone, Debug, PartialEq)]
struct Favorite {
    link: String,
    source: String,
    order: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Verdict {
    Loads,
    Dead,
    Unknown,
}

impl Verdict {
    const fn status(self) -> &'static str {
        match self {
            Self::Loads => "loads",
            Self::Dead => "dead",
            Self::Unknown => "unknown",
        }
    }
}

struct Report {
    total: usize,
    checked: usize,
    dead: Vec<String>,
    unknown: usize,
    verdicts: HashMap<String, Verdict>,
}

struct Job {
    number: u64,
    total: usize,
    links: Vec<String>,
    waiting: VecDeque<(usize, Option<String>)>,
    verdicts: Vec<Verdict>,
    export_favorites: Option<Vec<Favorite>>,
    active: Timestamp,
}

#[derive(Default)]
pub struct SaveFavoriteGifs {
    job: Option<Job>,
    jobs: u64,
    report: Option<Report>,
    effects: Vec<Effect>,
}

enum Field<'a> {
    Number(u64),
    Bytes(&'a [u8]),
    Fixed,
}

fn varint(bytes: &mut &[u8]) -> Option<u64> {
    let mut value = 0;

    for shift in (0..u64::BITS).step_by(7) {
        let (&byte, rest) = bytes.split_first()?;

        *bytes = rest;
        value |= u64::from(byte & 0x7f) << shift;

        if byte < 0x80 {
            return Some(value);
        }
    }

    None
}

fn take<'a>(bytes: &mut &'a [u8], length: usize) -> Option<&'a [u8]> {
    let (taken, rest) = bytes.split_at_checked(length)?;

    *bytes = rest;

    Some(taken)
}

fn field<'a>(bytes: &mut &'a [u8]) -> Option<(u64, Field<'a>)> {
    let key = varint(bytes)?;

    let value = match key & 7 {
        0 => Field::Number(varint(bytes)?),
        1 => take(bytes, 8).map(|_| Field::Fixed)?,

        2 => {
            let length = usize::try_from(varint(bytes)?).ok()?;

            Field::Bytes(take(bytes, length)?)
        }

        5 => take(bytes, 4).map(|_| Field::Fixed)?,
        _ => return None,
    };

    Some((key >> 3, value))
}

fn fields(mut bytes: &[u8]) -> Option<Vec<(u64, Field<'_>)>> {
    let mut found = Vec::new();

    while !bytes.is_empty() {
        found.push(field(&mut bytes)?);
    }

    Some(found)
}

fn favorite(entry: &[u8]) -> Option<Favorite> {
    let mut favorite = Favorite {
        link: String::new(),
        source: String::new(),
        order: 0,
    };

    for (number, value) in fields(entry)? {
        match (number, value) {
            (KEY_FIELD, Field::Bytes(key)) => {
                favorite.link = String::from_utf8_lossy(key).into_owned();
            }

            (VALUE_FIELD, Field::Bytes(gif)) => {
                for (number, value) in fields(gif)? {
                    match (number, value) {
                        (SOURCE_FIELD, Field::Bytes(source)) => {
                            favorite.source = String::from_utf8_lossy(source).into_owned();
                        }

                        (ORDER_FIELD, Field::Number(order)) => favorite.order = order,
                        _ => {}
                    }
                }
            }

            _ => {}
        }
    }

    Some(favorite)
}

fn favorites(settings: &[u8]) -> Option<Vec<Favorite>> {
    let mut found = BTreeMap::new();

    for (number, value) in fields(settings)? {
        let (FAVORITES_FIELD, Field::Bytes(section)) = (number, value) else {
            continue;
        };

        for (number, value) in fields(section)? {
            let (GIF_ENTRY_FIELD, Field::Bytes(entry)) = (number, value) else {
                continue;
            };
            let favorite = favorite(entry)?;

            found.insert(favorite.link.clone(), favorite);

            if found.len() > MAX_FAVORITES {
                return None;
            }
        }
    }

    let mut newest_first: Vec<Favorite> = found.into_values().collect();

    newest_first.sort_by_key(|gif| Reverse(gif.order));

    Some(newest_first)
}

fn favorites_in(response: &Value) -> Option<Vec<Favorite>> {
    let encoded = response
        .get("settings")?
        .as_str()
        .filter(|encoded| encoded.len() <= MAX_ENCODED_BYTES)?;

    favorites(&STANDARD.decode(encoded).ok()?)
}

fn https_url(text: &str) -> Option<String> {
    if let Some(rest) = text.strip_prefix("//") {
        return Some(format!("{HTTPS}{rest}"));
    }

    text.starts_with(HTTPS).then(|| text.to_owned())
}

fn check_url(favorite: &Favorite) -> Option<String> {
    https_url(&favorite.source).or_else(|| https_url(&favorite.link))
}

fn verdict(fetched: &Fetched) -> Verdict {
    match fetched.response() {
        Some(response) if response.is_success() => Verdict::Loads,
        Some(response) if matches!(response.status, NOT_FOUND | GONE) => Verdict::Dead,
        _ => Verdict::Unknown,
    }
}

fn shown_link(link: &str) -> String {
    link.chars()
        .filter(|&character| {
            !character.is_control()
                && !character.is_whitespace()
                && !matches!(character, '<' | '>' | '`')
        })
        .take(MAX_LINK_CHARS)
        .collect()
}

fn counted(total: usize) -> String {
    match total {
        1 => "You have 1 favourite GIF.".to_owned(),
        total => format!("You have {total} favourite GIFs."),
    }
}

fn listing(total: usize, report: &Report, dead: &[&String]) -> String {
    let mut answer = format!(
        "{}\nChecked {} links, newest first: {} no longer load, {} could not be told.",
        counted(total),
        report.checked,
        dead.len(),
        report.unknown
    );
    let mut shown = 0;

    for link in dead {
        let line = format!("\n- <{}>", shown_link(link));

        if answer.len() + line.len() > MAX_REPLY_CHARS {
            break;
        }

        answer.push_str(&line);
        shown += 1;
    }

    if shown < dead.len() {
        answer.push_str(&format!("\n-# {} more", dead.len() - shown));
    }

    answer
}

impl Job {
    fn new(number: u64, favorites: &[Favorite], export_inline: bool, now: Timestamp) -> Self {
        let checked = &favorites[..favorites.len().min(MAX_CHECKED)];

        Self {
            number,
            total: favorites.len(),
            links: checked.iter().map(|gif| gif.link.clone()).collect(),
            waiting: checked.iter().map(check_url).enumerate().collect(),
            verdicts: vec![Verdict::Unknown; checked.len()],
            export_favorites: export_inline.then(|| favorites.to_vec()),
            active: now,
        }
    }

    fn next_batch(&mut self) -> Vec<Fetch> {
        let mut batch = Vec::new();

        while batch.len() < MAX_FETCHES_PER_ROUND {
            let Some((index, url)) = self.waiting.pop_front() else {
                break;
            };

            if let Some(url) = url {
                batch.push(
                    Fetch::web(Method::HEAD, url)
                        .tagged(format!("{CHECK_TAG}{}:{index}", self.number)),
                );
            }
        }

        batch
    }

    fn record(&mut self, fetched: &[Fetched], now: Timestamp) -> bool {
        let prefix = format!("{CHECK_TAG}{}:", self.number);
        let mut recorded = false;

        for item in fetched {
            let slot = item
                .fetch
                .tag
                .strip_prefix(&prefix)
                .and_then(|index| index.parse::<usize>().ok())
                .and_then(|index| self.verdicts.get_mut(index));

            if let Some(slot) = slot {
                *slot = verdict(item);
                self.active = now;
                recorded = true;
            }
        }

        recorded
    }

    fn report(self) -> Report {
        let unknown = self
            .verdicts
            .iter()
            .filter(|&&verdict| verdict == Verdict::Unknown)
            .count();

        let mut dead = Vec::new();
        let mut verdicts = HashMap::with_capacity(self.links.len());

        for (link, verdict) in self.links.into_iter().zip(self.verdicts) {
            if verdict == Verdict::Dead {
                dead.push(link.clone());
            }

            verdicts.insert(link, verdict);
        }

        Report {
            total: self.total,
            checked: verdicts.len(),
            dead,
            unknown,
            verdicts,
        }
    }
}

fn plural<'a>(count: usize, singular: &'a str, plural: &'a str) -> &'a str {
    if count == 1 { singular } else { plural }
}

impl SaveFavoriteGifs {
    fn busy(&self, now: Timestamp) -> bool {
        self.job
            .as_ref()
            .is_some_and(|job| background::in_flight(job.active, now))
    }

    fn count(&self, favorites: &[Favorite]) -> CommandReply {
        let total = favorites.len();

        let Some(report) = &self.report else {
            return CommandReply::text(format!(
                "{} Run `/{COMMAND}` with `check` to find the dead links.",
                counted(total)
            ));
        };

        let current: HashSet<&str> = favorites.iter().map(|gif| gif.link.as_str()).collect();
        let dead: Vec<&String> = report
            .dead
            .iter()
            .filter(|link| current.contains(link.as_str()))
            .collect();

        CommandReply::text(listing(total, report, &dead))
    }

    fn export_fetch(&self, favorites: &[Favorite], now: Timestamp, tag_prefix: &str) -> Fetch {
        let gifs: Vec<Value> = favorites
            .iter()
            .map(|gif| {
                let status = self
                    .report
                    .as_ref()
                    .and_then(|report| report.verdicts.get(&gif.link))
                    .map_or(UNCHECKED_STATUS, |verdict| verdict.status());

                json!({
                    "link": gif.link,
                    "source": gif.source,
                    "status": status,
                })
            })
            .collect();
        let document = json!({
            "version": EXPORT_VERSION,
            "gifs": gifs,
        });
        let file = exported_file::file_name("favorite-gifs", now, "json");
        let data = serde_json::to_vec_pretty(&document).unwrap_or_default();
        let tag = format!("{tag_prefix}{}", favorites.len());

        exported_file::write_json(file, data, tag)
    }

    fn finish_export(
        &self,
        item: &Fetched,
        tag_prefix: &str,
        include_summary: bool,
    ) -> CommandReply {
        let count = item
            .fetch
            .tag
            .strip_prefix(tag_prefix)
            .and_then(|value| value.parse().ok())
            .unwrap_or(0);
        let export_answer =
            exported_file::outcome(item).answer(PLUGIN_ID, "your favourite GIFs", |path| {
                format!(
                    "Exported {count} favourite {} to `{path}` in vibecord's data folder.\n{EXPORT_NOTE}",
                    plural(count, "GIF", "GIFs")
                )
            });

        if include_summary && let Some(report) = &self.report {
            let dead: Vec<&String> = report.dead.iter().collect();
            let summary = listing(report.total, report, &dead);

            return CommandReply::text(format!("{summary}\n{export_answer}"));
        }

        CommandReply::text(export_answer)
    }

    fn finished(&mut self) -> Option<String> {
        let report = self.job.take()?.report();
        let dead: Vec<&String> = report.dead.iter().collect();

        let answer = listing(report.total, &report, &dead);

        self.report = Some(report);

        Some(answer)
    }

    fn check(
        &mut self,
        favorites: &[Favorite],
        wants_export: bool,
        now: Timestamp,
    ) -> CommandReply {
        self.jobs += 1;

        let inline_rounds = if wants_export {
            INLINE_ROUNDS_WITH_EXPORT
        } else {
            INLINE_ROUNDS
        };
        let checked = favorites.len().min(MAX_CHECKED);

        let inline = checked <= inline_rounds * MAX_FETCHES_PER_ROUND;
        let mut job = Job::new(self.jobs, favorites, wants_export && inline, now);

        let batch = job.next_batch();

        self.job = Some(job);

        if batch.is_empty() {
            let summary = self.finished().unwrap_or_default();

            if wants_export {
                return CommandReply::fetching(vec![self.export_fetch(
                    favorites,
                    now,
                    EXPORT_AFTER_CHECK_TAG_PREFIX,
                )]);
            }

            return CommandReply::text(summary);
        }

        if inline {
            return CommandReply::fetching(batch);
        }

        self.effects.push(Effect::Fetch(batch));

        if wants_export {
            return CommandReply::text(format!(
                "{} Checking {checked} of them, newest first. A notification says when it is done; run `/{COMMAND}` with `export` then to save the list.",
                counted(favorites.len())
            ));
        }

        CommandReply::text(format!(
            "{} Checking {checked} of them, newest first. A notification says when it is done; `/{COMMAND}` then lists the dead ones.",
            counted(favorites.len())
        ))
    }

    fn settings_answered(
        &mut self,
        context: HookContext<'_>,
        wants_check: bool,
        wants_export: bool,
        settings: &Fetched,
    ) -> CommandReply {
        if let Some(problem) = refusal::of(settings) {
            return CommandReply::text(format!(
                "Discord did not send your favourite GIFs: {problem}"
            ));
        }

        let Some(favorites) = settings.success_json().and_then(|body| favorites_in(&body)) else {
            return CommandReply::text(UNREADABLE);
        };

        if favorites.is_empty() {
            return CommandReply::text("You have no favourite GIFs.");
        }

        if !wants_check && !wants_export {
            return self.count(&favorites);
        }

        if self.busy(context.now) {
            return CommandReply::text(BUSY);
        }

        if !wants_check {
            return CommandReply::fetching(vec![self.export_fetch(
                &favorites,
                context.now,
                EXPORT_TAG_PREFIX,
            )]);
        }

        self.check(&favorites, wants_export, context.now)
    }
}

impl Plugin for SaveFavoriteGifs {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    fn on_chat_command(
        &mut self,
        context: HookContext<'_>,
        invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        let wants_check = invocation.bool(CHECK_OPTION) == Some(true);
        let wants_export = invocation.bool(EXPORT_OPTION) == Some(true);

        if (wants_check || wants_export) && self.busy(context.now) {
            return CommandReply::text(BUSY);
        }

        CommandReply::fetching(vec![
            Fetch::discord(Method::GET, SETTINGS_ROUTE).tagged(SETTINGS_TAG),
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

        if let Some(settings) = Fetched::tagged(fetched, SETTINGS_TAG) {
            let wants_check = invocation.bool(CHECK_OPTION) == Some(true);
            let wants_export = invocation.bool(EXPORT_OPTION) == Some(true);

            return self.settings_answered(context, wants_check, wants_export, settings);
        }

        if let Some(item) = fetched
            .iter()
            .find(|item| item.fetch.tag.starts_with(EXPORT_TAG_PREFIX))
        {
            return self.finish_export(item, EXPORT_TAG_PREFIX, false);
        }

        if let Some(item) = fetched
            .iter()
            .find(|item| item.fetch.tag.starts_with(EXPORT_AFTER_CHECK_TAG_PREFIX))
        {
            return self.finish_export(item, EXPORT_AFTER_CHECK_TAG_PREFIX, true);
        }

        let Some(job) = self.job.as_mut() else {
            return CommandReply::text("The check was interrupted.");
        };

        if !job.record(fetched, context.now) {
            return CommandReply::text(BUSY);
        }

        let batch = job.next_batch();

        if batch.is_empty() {
            let export_favorites = job.export_favorites.take();
            let summary = self.finished().unwrap_or_default();

            if let Some(favorites) = export_favorites {
                return CommandReply::fetching(vec![self.export_fetch(
                    &favorites,
                    context.now,
                    EXPORT_AFTER_CHECK_TAG_PREFIX,
                )]);
            }

            return CommandReply::text(summary);
        }

        CommandReply::fetching(batch)
    }

    fn on_background_fetched(
        &mut self,
        context: HookContext<'_>,
        fetched: &[Fetched],
    ) -> Vec<Dispatch> {
        let Some(job) = self.job.as_mut() else {
            return Vec::new();
        };

        if !job.record(fetched, context.now) {
            return Vec::new();
        }

        let batch = job.next_batch();

        if !batch.is_empty() {
            self.effects.push(Effect::Fetch(batch));
        } else if self.finished().is_some()
            && let Some(report) = &self.report
        {
            self.effects.push(Effect::Notify(Notice::new(
                TITLE,
                format!(
                    "{} of {} links no longer load, {} could not be told. Run /{COMMAND} to see them.",
                    report.dead.len(),
                    report.checked,
                    report.unknown
                ),
            )));
        }

        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::{FetchError, FetchResponse, FetchTarget, Session, Snowflake};

    use super::*;
    use crate::testing::{context, fetched, queued};

    fn write_varint(out: &mut Vec<u8>, mut value: u64) {
        while value >= 0x80 {
            out.push((value & 0x7f) as u8 | 0x80);
            value >>= 7;
        }

        out.push(value as u8);
    }

    fn write_bytes(out: &mut Vec<u8>, number: u64, bytes: &[u8]) {
        write_varint(out, number << 3 | 2);
        write_varint(out, bytes.len() as u64);
        out.extend_from_slice(bytes);
    }

    fn write_number(out: &mut Vec<u8>, number: u64, value: u64) {
        write_varint(out, number << 3);
        write_varint(out, value);
    }

    fn settings(gifs: &[(&str, &str, u64)]) -> Vec<u8> {
        let mut section = Vec::new();

        for (link, source, order) in gifs {
            let mut gif = Vec::new();
            let mut entry = Vec::new();

            write_number(&mut gif, 1, 2);
            write_bytes(&mut gif, 2, source.as_bytes());
            write_number(&mut gif, 3, 498);
            write_number(&mut gif, 5, *order);
            write_bytes(&mut gif, 6, b"category");
            write_bytes(&mut entry, 1, link.as_bytes());
            write_bytes(&mut entry, 2, &gif);
            write_bytes(&mut section, 1, &entry);
        }

        write_number(&mut section, 2, 1);

        let mut versions = Vec::new();
        let mut settings = Vec::new();

        write_number(&mut versions, 1, 30);
        write_bytes(&mut settings, 1, &versions);
        write_bytes(&mut settings, 2, &section);
        write_bytes(&mut settings, 3, &[9, 0, 0, 0, 0, 0, 0, 0, 0]);
        settings
    }

    fn many(count: u64) -> Vec<u8> {
        let links: Vec<String> = (0..count)
            .map(|index| format!("https://tenor.com/view/{index}"))
            .collect();
        let gifs: Vec<(&str, &str, u64)> = links
            .iter()
            .enumerate()
            .map(|(order, link)| (link.as_str(), link.as_str(), order as u64))
            .collect();

        settings(&gifs)
    }

    fn answered(fetch: Fetch, status: u16, body: Value) -> Fetched {
        Fetched {
            fetch,
            result: Ok(FetchResponse {
                status,
                content_type: None,
                body: body.to_string().into_bytes(),
            }),
        }
    }

    fn options(check: bool) -> Vec<(String, Value)> {
        vec![(CHECK_OPTION.to_owned(), json!(check))]
    }

    fn invocation(options: &[(String, Value)]) -> ChatInvocation<'_> {
        ChatInvocation {
            command: COMMAND,
            channel_id: Snowflake(1),
            guild_id: None,
            options,
        }
    }

    fn resumed(plugin: &mut SaveFavoriteGifs, check: bool, results: &[Fetched]) -> CommandReply {
        let session = Session::default();
        let options = options(check);

        plugin.on_fetched(
            context(&session),
            Invocation::Chat(invocation(&options)),
            results,
        )
    }

    fn run(plugin: &mut SaveFavoriteGifs, check: bool, settings: &[u8]) -> CommandReply {
        let session = Session::default();
        let options = options(check);

        let mut first = plugin.on_chat_command(context(&session), &invocation(&options));

        let request = first.fetches.remove(0);

        assert_eq!(
            request.target,
            FetchTarget::Discord {
                route: SETTINGS_ROUTE.to_owned()
            }
        );

        let body = json!({ "settings": STANDARD.encode(settings) });

        resumed(plugin, check, &[answered(request, 200, body)])
    }

    fn statuses(fetches: &[Fetch], status: impl Fn(&str) -> u16) -> Vec<Fetched> {
        fetches
            .iter()
            .map(|fetch| {
                let FetchTarget::Web { url } = &fetch.target else {
                    panic!("{fetch:?} is not a web fetch");
                };

                fetched(fetch.clone(), status(url))
            })
            .collect()
    }

    #[test]
    fn a_recorded_shape_blob_is_counted_without_asking_any_host() {
        let mut plugin = SaveFavoriteGifs::default();
        let blob = settings(&[
            (
                "https://tenor.com/view/a",
                "https://media.tenor.com/a.mp4",
                1,
            ),
            ("https://tenor.com/view/b", "//media.tenor.com/b.mp4", 300),
        ]);

        let read = favorites(&blob).unwrap();
        let reply = run(&mut plugin, false, &blob);

        assert_eq!(read[0].order, 300);
        assert_eq!(read[1].source, "https://media.tenor.com/a.mp4");
        assert!(reply.content.starts_with("You have 2 favourite GIFs."));
        assert!(reply.fetches.is_empty());
        assert!(queued(&mut plugin).is_empty());
    }

    #[test]
    fn checking_marks_only_missing_links_dead() {
        let mut plugin = SaveFavoriteGifs::default();
        let blob = settings(&[
            ("https://h.example/ok", "https://h.example/ok.gif", 5),
            ("https://h.example/gone", "https://h.example/gone.gif", 4),
            ("https://h.example/410", "//h.example/410.gif", 3),
            ("https://h.example/no", "https://h.example/403.gif", 2),
            ("http://plain.example/x", "http://plain.example/x.gif", 1),
        ]);

        let checks = run(&mut plugin, true, &blob).fetches;

        assert_eq!(checks.len(), 4);
        assert!(checks.iter().all(|fetch| fetch.method == Method::HEAD));

        let results = statuses(&checks, |url| match url {
            "https://h.example/ok.gif" => 200,
            "https://h.example/gone.gif" => 404,
            "https://h.example/410.gif" => 410,
            _ => 403,
        });
        let reply = resumed(&mut plugin, true, &results);

        assert_eq!(
            reply.content,
            "You have 5 favourite GIFs.\nChecked 5 links, newest first: 2 no longer load, 2 could not be told.\n- <https://h.example/gone>\n- <https://h.example/410>"
        );

        let listed = run(&mut plugin, false, &blob);
        let after_removal = run(
            &mut plugin,
            false,
            &settings(&[("https://h.example/410", "//h.example/410.gif", 3)]),
        );

        assert_eq!(listed.content, reply.content);
        assert!(after_removal.content.contains("1 no longer load"));
        assert!(!after_removal.content.contains("gone"));
    }

    #[test]
    fn many_links_are_checked_in_the_background_and_noticed() {
        let mut plugin = SaveFavoriteGifs::default();
        let session = Session::default();
        let blob = many(130);

        let reply = run(&mut plugin, true, &blob);
        let busy = plugin.on_chat_command(context(&session), &invocation(&options(true)));

        assert!(reply.fetches.is_empty());
        assert!(reply.content.contains("Checking 100 of them"));
        assert_eq!(busy.content, BUSY);

        let mut asked = 0;

        let notices = loop {
            let effects = queued(&mut plugin);

            if effects.fetches.is_empty() {
                break effects.notices;
            }

            asked += effects.fetches.len();

            let mut results = statuses(&effects.fetches, |url| {
                if url.ends_with("/129") { 404 } else { 200 }
            });

            results[0].result = Err(FetchError::TimedOut {
                host: "tenor.com".to_owned(),
            });
            plugin.on_background_fetched(context(&session), &results);
        };

        assert_eq!(asked, 100);
        assert_eq!(
            notices[0].body,
            "0 of 100 links no longer load, 13 could not be told. Run /favorite-gifs to see them."
        );
        assert!(
            run(&mut plugin, false, &blob)
                .content
                .contains("Checked 100")
        );
    }

    #[test]
    fn malformed_settings_get_a_clear_answer() {
        let mut plugin = SaveFavoriteGifs::default();
        let truncated = &many(3)[..20];

        assert_eq!(run(&mut plugin, true, truncated).content, UNREADABLE);
        assert_eq!(run(&mut plugin, true, &[0x0b]).content, UNREADABLE);
        assert_eq!(
            run(&mut plugin, true, &[0x12, 0xff, 0xff, 0xff, 0xff, 0x0f]).content,
            UNREADABLE
        );
        assert_eq!(
            run(&mut plugin, true, &[]).content,
            "You have no favourite GIFs."
        );
        assert_eq!(favorites_in(&json!({ "settings": "%%" })), None);
        assert_eq!(favorites_in(&json!({})), None);
        assert_eq!(varint(&mut &[0xff; 11][..]), None);
    }

    #[test]
    fn a_refused_settings_request_is_said() {
        let mut plugin = SaveFavoriteGifs::default();
        let request = Fetch::discord(Method::GET, SETTINGS_ROUTE).tagged(SETTINGS_TAG);

        let reply = resumed(
            &mut plugin,
            false,
            &[answered(
                request,
                403,
                json!({ "message": "Missing Access" }),
            )],
        );

        assert_eq!(
            reply.content,
            "Discord did not send your favourite GIFs: Missing Access"
        );
    }

    fn run_with(
        plugin: &mut SaveFavoriteGifs,
        check: bool,
        export: bool,
        blob: &[u8],
    ) -> CommandReply {
        let session = Session::default();
        let opts = vec![
            (CHECK_OPTION.to_owned(), json!(check)),
            (EXPORT_OPTION.to_owned(), json!(export)),
        ];

        let mut first = plugin.on_chat_command(context(&session), &invocation(&opts));

        let request = first.fetches.remove(0);
        let body = json!({ "settings": STANDARD.encode(blob) });

        plugin.on_fetched(
            context(&session),
            Invocation::Chat(invocation(&opts)),
            &[answered(request, 200, body)],
        )
    }

    #[test]
    fn exports_gifs_with_loads_dead_unknown_and_unchecked_marks() {
        let mut plugin = SaveFavoriteGifs::default();
        let session = Session::default();
        let checked_blob = settings(&[
            ("https://h.example/ok", "https://h.example/ok.gif", 4),
            ("https://h.example/gone", "https://h.example/gone.gif", 3),
            ("https://h.example/no", "https://h.example/403.gif", 2),
            ("http://plain.example/x", "http://plain.example/x.gif", 1),
        ]);

        let checks = run(&mut plugin, true, &checked_blob).fetches;
        let results = statuses(&checks, |url| match url {
            "https://h.example/ok.gif" => 200,
            "https://h.example/gone.gif" => 404,
            _ => 403,
        });

        resumed(&mut plugin, true, &results);

        let with_new = settings(&[
            ("https://h.example/new", "https://h.example/new.gif", 5),
            ("https://h.example/ok", "https://h.example/ok.gif", 4),
            ("https://h.example/gone", "https://h.example/gone.gif", 3),
            ("https://h.example/no", "https://h.example/403.gif", 2),
            ("http://plain.example/x", "http://plain.example/x.gif", 1),
        ]);
        let opts = vec![(EXPORT_OPTION.to_owned(), json!(true))];
        let write_fetch = run_with(&mut plugin, false, true, &with_new)
            .fetches
            .remove(0);
        let expected_name = format!("favorite-gifs-{}.json", crate::testing::NOW.unix_millis);

        assert_eq!(write_fetch.method, Method::PUT);
        assert_eq!(
            write_fetch.target,
            FetchTarget::Stored {
                key: expected_name.clone()
            }
        );

        let written: Value =
            serde_json::from_slice(&write_fetch.raw.as_ref().unwrap().data).unwrap();

        assert_eq!(
            written,
            json!({
                "version": 1,
                "gifs": [
                    { "link": "https://h.example/new", "source": "https://h.example/new.gif", "status": "unchecked" },
                    { "link": "https://h.example/ok", "source": "https://h.example/ok.gif", "status": "loads" },
                    { "link": "https://h.example/gone", "source": "https://h.example/gone.gif", "status": "dead" },
                    { "link": "https://h.example/no", "source": "https://h.example/403.gif", "status": "unknown" },
                    { "link": "http://plain.example/x", "source": "http://plain.example/x.gif", "status": "unknown" },
                ]
            })
        );

        let done = plugin.on_fetched(
            context(&session),
            Invocation::Chat(invocation(&opts)),
            &[fetched(write_fetch, 204)],
        );

        assert!(done.content.contains("Exported 5 favourite GIFs"));
        assert!(
            done.content
                .contains(&format!("plugins/save-favorite-gifs/{expected_name}"))
        );
    }

    #[test]
    fn combined_check_and_export_fits_within_four_rounds() {
        let mut plugin = SaveFavoriteGifs::default();
        let session = Session::default();
        let blob = many(16);
        let opts = vec![
            (CHECK_OPTION.to_owned(), json!(true)),
            (EXPORT_OPTION.to_owned(), json!(true)),
        ];

        let mut reply = plugin.on_chat_command(context(&session), &invocation(&opts));
        let mut rounds = 0;
        let mut exported_body = None;

        while reply.is_deferred() {
            rounds += 1;

            let results: Vec<Fetched> = reply
                .fetches
                .into_iter()
                .map(|fetch| match &fetch.target {
                    FetchTarget::Discord { .. } => {
                        answered(fetch, 200, json!({ "settings": STANDARD.encode(&blob) }))
                    }

                    FetchTarget::Web { url } => {
                        let status = if url.ends_with("/15") { 404 } else { 200 };

                        fetched(fetch, status)
                    }

                    FetchTarget::Stored { .. } => {
                        exported_body = fetch.raw.as_ref().map(|body| body.data.clone());
                        fetched(fetch, 204)
                    }

                    other => panic!("unexpected target {other:?}"),
                })
                .collect();

            reply = plugin.on_fetched(
                context(&session),
                Invocation::Chat(invocation(&opts)),
                &results,
            );
        }

        assert_eq!(rounds, 4);
        assert!(reply.content.contains("1 no longer load"));
        assert!(reply.content.contains("Exported 16 favourite GIFs"));

        let parsed: Value = serde_json::from_slice(&exported_body.unwrap()).unwrap();

        assert_eq!(parsed["gifs"][0]["status"], "dead");
        assert_eq!(parsed["gifs"][1]["status"], "loads");
    }

    #[test]
    fn combined_check_and_export_over_inline_limit_runs_in_background() {
        let mut plugin = SaveFavoriteGifs::default();
        let session = Session::default();
        let blob = many(17);

        let reply = run_with(&mut plugin, true, true, &blob);
        let busy_export = plugin.on_chat_command(
            context(&session),
            &invocation(&[(EXPORT_OPTION.to_owned(), json!(true))]),
        );

        assert!(reply.fetches.is_empty());
        assert!(reply.content.contains("Checking 17 of them"));
        assert!(reply.content.contains("with `export` then"));
        assert!(!queued(&mut plugin).fetches.is_empty());
        assert_eq!(busy_export.content, BUSY);
    }

    #[test]
    fn export_reports_no_file_store_and_failed_write() {
        let mut plugin = SaveFavoriteGifs::default();
        let session = Session::default();
        let blob = many(1);
        let opts = vec![(EXPORT_OPTION.to_owned(), json!(true))];

        let write_fetch = run_with(&mut plugin, false, true, &blob).fetches.remove(0);

        let no_store = plugin.on_fetched(
            context(&session),
            Invocation::Chat(invocation(&opts)),
            &[Fetched {
                fetch: write_fetch.clone(),
                result: Err(FetchError::NoFileStore),
            }],
        );
        let failed = plugin.on_fetched(
            context(&session),
            Invocation::Chat(invocation(&opts)),
            &[fetched(write_fetch, 500)],
        );

        assert_eq!(
            no_store.content,
            "Could not export your favourite GIFs: no directory for plugins' files is configured."
        );
        assert!(
            failed
                .content
                .contains("Could not write `plugins/save-favorite-gifs/")
        );
    }
}
