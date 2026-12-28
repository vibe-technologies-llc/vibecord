use std::collections::VecDeque;

use http::Method;
use serde_json::{Map, Value, json};
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, ChatOption, ChatOptionKind, CommandReply, Dispatch, Effect, Fetch,
    Fetched, HookContext, Invocation, Notice, Plugin, PluginMeta, Snowflake, Timestamp,
};

use crate::{
    background,
    permissions::{MANAGE_CHANNELS, Member, roles_of, server_permissions},
    refusal, target,
};

const COMMAND: &str = "duplicate-category";
const CATEGORY_OPTION: &str = "category";
const CHANNELS_TAG: &str = "channels";
const GUILD_TAG: &str = "guild";
const MEMBER_TAG: &str = "member";
const CREATE_TAG: &str = "create:";
const CATEGORY_KIND: u64 = 4;
const MAX_CHILDREN: usize = 24;
const PACE_MILLIS: u64 = 1_000;
const MAX_RETRIES: u32 = 5;
const STALE_MILLIS: i64 = 120_000;
const TOO_MANY_REQUESTS: u16 = 429;
const TITLE: &str = "Duplicate Category";
const BUSY: &str = "A category is still being copied; wait for it to finish.";
const COPIED_KEYS: &[&str] = &[
    "name",
    "type",
    "position",
    "topic",
    "nsfw",
    "rate_limit_per_user",
    "bitrate",
    "user_limit",
    "default_auto_archive_duration",
];

static META: PluginMeta = PluginMeta {
    id: "duplicate-category",
    name: "Duplicate Category",
    description: "Adds /duplicate-category, which copies a category, its channels and their permissions. Needs Manage Channels.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[ChatCommand {
        name: COMMAND,
        description: "Copy a category with its channels",
        options: &[ChatOption {
            name: CATEGORY_OPTION,
            description: "The category's name or id",
            kind: ChatOptionKind::Text,
            required: true,
        }],
    }],
    settings: &[],
};

struct Job {
    number: u64,
    guild: Snowflake,
    name: String,
    category: Value,
    parent: Option<Snowflake>,
    children: VecDeque<Value>,
    total: usize,
    made: usize,
    retries: u32,
    resting: bool,
    active: Timestamp,
}

impl Job {
    fn send(&mut self) -> Effect {
        let body = match self.parent {
            None => self.category.clone(),

            Some(parent) => {
                let mut body = self.children.front().cloned().unwrap_or_default();

                body["parent_id"] = parent.json();
                body
            }
        };

        self.resting = false;

        Effect::Fetch(vec![
            Fetch::discord(Method::POST, format!("/guilds/{}/channels", self.guild))
                .json(body)
                .tagged(format!("{CREATE_TAG}{}", self.number)),
        ])
    }

    fn summary(&self, problem: Option<&str>) -> String {
        match problem {
            None => format!(
                "Copied {} with {} of {} channels.",
                self.name, self.made, self.total
            ),

            Some(problem) if self.parent.is_none() => {
                format!("Nothing was copied from {}: {problem}", self.name)
            }

            Some(problem) => format!(
                "Stopped after the category and {} of {} channels of {}: {problem} Nothing was deleted.",
                self.made, self.total, self.name
            ),
        }
    }
}

#[derive(Default)]
pub struct DuplicateCategory {
    job: Option<Job>,
    jobs: u64,
    effects: Vec<Effect>,
}

fn copy_of(channel: &Value) -> Value {
    let mut body: Map<String, Value> = COPIED_KEYS
        .iter()
        .filter_map(|key| {
            let value = channel.get(*key).filter(|value| !value.is_null())?;

            Some(((*key).to_owned(), value.clone()))
        })
        .collect();

    let overwrites: Vec<Value> = channel
        .get("permission_overwrites")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|overwrite| {
            json!({
                "id": overwrite.get("id"),
                "type": overwrite.get("type"),
                "allow": overwrite.get("allow"),
                "deny": overwrite.get("deny"),
            })
        })
        .collect();

    body.insert("permission_overwrites".to_owned(), Value::Array(overwrites));

    Value::Object(body)
}

fn name_of(channel: &Value) -> &str {
    channel
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn is_category(channel: &Value) -> bool {
    channel.get("type").and_then(Value::as_u64) == Some(CATEGORY_KIND)
}

fn find<'a>(channels: &'a [Value], wanted: &str) -> Result<&'a Value, String> {
    let categories = channels.iter().filter(|channel| is_category(channel));

    if let Some(id) = target::channel_id(wanted) {
        let by_id = categories
            .clone()
            .find(|channel| Snowflake::field(channel, "id") == Some(id));

        if let Some(category) = by_id {
            return Ok(category);
        }
    }

    let wanted = wanted.trim().to_lowercase();
    let named: Vec<&Value> = categories
        .filter(|channel| name_of(channel).to_lowercase() == wanted)
        .collect();

    match named.as_slice() {
        [category] => Ok(category),
        [] => Err("This server has no category by that name or id.".to_owned()),

        several => Err(format!(
            "Several categories have that name; give an id: {}.",
            several
                .iter()
                .filter_map(|channel| Snowflake::field(channel, "id"))
                .map(|id| format!("`{id}`"))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

fn may_manage(guild: &Value, profile: &Value, guild_id: Snowflake, own: Snowflake) -> Option<bool> {
    guild.get("roles")?.as_array()?;

    let member = Member {
        id: own,
        roles: roles_of(profile.get("guild_member")?),
    };

    Some(server_permissions(guild, guild_id, &member) & MANAGE_CHANNELS != 0)
}

impl DuplicateCategory {
    fn busy(&self, now: Timestamp) -> bool {
        self.job
            .as_ref()
            .is_some_and(|job| now.unix_millis - job.active.unix_millis < STALE_MILLIS)
    }

    fn start(
        &mut self,
        context: HookContext<'_>,
        guild: Snowflake,
        wanted: &str,
        fetched: &[Fetched],
    ) -> Result<String, String> {
        if self.busy(context.now) {
            return Err(BUSY.to_owned());
        }

        let body = |tag: &str| Fetched::tagged(fetched, tag).and_then(Fetched::success_json);

        let (Some(own), Some(channels), Some(server), Some(profile)) = (
            context.session.user_id,
            body(CHANNELS_TAG),
            body(GUILD_TAG),
            body(MEMBER_TAG),
        ) else {
            return Err("Discord did not send this server's channels and roles.".to_owned());
        };

        match may_manage(&server, &profile, guild, own) {
            Some(true) => {}
            Some(false) => return Err("You need Manage Channels in this server.".to_owned()),
            None => return Err("Your permissions here could not be worked out.".to_owned()),
        }

        let channels = channels.as_array().map_or(&[][..], Vec::as_slice);
        let category = find(channels, wanted)?;
        let id = Snowflake::field(category, "id");

        let mut children: Vec<&Value> = channels
            .iter()
            .filter(|channel| !is_category(channel) && Snowflake::field(channel, "parent_id") == id)
            .collect();

        if children.len() > MAX_CHILDREN {
            return Err(format!(
                "That category has {} channels; at most {MAX_CHILDREN} are copied.",
                children.len()
            ));
        }

        children.sort_by_key(|channel| {
            (
                channel.get("position").and_then(Value::as_i64),
                Snowflake::field(channel, "id"),
            )
        });

        self.jobs += 1;

        let mut job = Job {
            number: self.jobs,
            guild,
            name: name_of(category).to_owned(),
            category: copy_of(category),
            parent: None,
            total: children.len(),
            children: children.into_iter().map(copy_of).collect(),
            made: 0,
            retries: 0,
            resting: false,
            active: context.now,
        };

        let answer = format!(
            "Copying the category and its {} channels, one a second. A notification says when it is done.",
            job.total
        );

        self.effects.push(job.send());
        self.job = Some(job);

        Ok(answer)
    }

    fn finish(&mut self, problem: Option<&str>) {
        if let Some(job) = self.job.take() {
            self.effects
                .push(Effect::Notify(Notice::new(TITLE, job.summary(problem))));
        }
    }

    fn answered(&mut self, fetched: &Fetched, now: Timestamp) {
        let Some(job) = self.job.as_mut().filter(|job| {
            fetched.fetch.tag.strip_prefix(CREATE_TAG) == Some(&job.number.to_string())
        }) else {
            return;
        };

        job.active = now;

        let status = fetched.response().map(|response| response.status);

        if status == Some(TOO_MANY_REQUESTS) && job.retries < MAX_RETRIES {
            job.retries += 1;
            job.resting = true;
            self.effects.push(Effect::Timer {
                after_millis: background::retry_delay(fetched).unsigned_abs(),
            });

            return;
        }

        let created = fetched
            .success_json()
            .and_then(|channel| Snowflake::field(&channel, "id"));

        let Some(created) = created else {
            let problem = refusal::of(fetched)
                .unwrap_or_else(|| "Discord sent an unexpected answer".to_owned());

            self.finish(Some(&format!("{problem}.")));
            return;
        };

        job.retries = 0;

        if job.parent.is_none() {
            job.parent = Some(created);
        } else {
            job.children.pop_front();
            job.made += 1;
        }

        if job.children.is_empty() {
            self.finish(None);
        } else {
            job.resting = true;
            self.effects.push(Effect::Timer {
                after_millis: PACE_MILLIS,
            });
        }
    }
}

impl Plugin for DuplicateCategory {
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
        let (Some(guild), Some(own)) = (invocation.guild_id, context.session.user_id) else {
            return CommandReply::text("Run /duplicate-category in a server's channel.");
        };

        if self.busy(context.now) {
            return CommandReply::text(BUSY);
        }

        CommandReply::fetching(vec![
            Fetch::discord(Method::GET, format!("/guilds/{guild}/channels")).tagged(CHANNELS_TAG),
            Fetch::discord(Method::GET, format!("/guilds/{guild}")).tagged(GUILD_TAG),
            Fetch::discord(
                Method::GET,
                format!("/users/{own}/profile?guild_id={guild}&with_mutual_guilds=false"),
            )
            .tagged(MEMBER_TAG),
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
        let Some(guild) = invocation.guild_id else {
            return CommandReply::default();
        };
        let wanted = invocation.text(CATEGORY_OPTION).unwrap_or_default();

        CommandReply::text(
            self.start(context, guild, wanted, fetched)
                .unwrap_or_else(|problem| problem),
        )
    }

    fn on_background_fetched(
        &mut self,
        context: HookContext<'_>,
        fetched: &[Fetched],
    ) -> Vec<Dispatch> {
        for item in fetched {
            self.answered(item, context.now);
        }

        Vec::new()
    }

    fn on_timer(&mut self, _context: HookContext<'_>) {
        if let Some(job) = self.job.as_mut().filter(|job| job.resting) {
            self.effects.push(job.send());
        }
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{FetchResponse, Session};

    use super::*;
    use crate::testing::{Queued, context, queued};

    fn answer(fetch: Fetch, status: u16, body: Value) -> Fetched {
        Fetched {
            fetch,
            result: Ok(FetchResponse {
                status,
                content_type: None,
                body: body.to_string().into_bytes(),
            }),
        }
    }

    fn session() -> Session {
        Session {
            user_id: Some(Snowflake(1)),
            ..Session::default()
        }
    }

    fn channels() -> Value {
        json!([
            { "id": "100", "type": 4, "name": "Games", "position": 3, "permission_overwrites": [
                { "id": "5", "type": 0, "allow": "1024", "deny": "0" },
            ] },
            { "id": "102", "type": 2, "name": "voice", "position": 2, "parent_id": "100", "bitrate": 64000 },
            { "id": "101", "type": 0, "name": "text", "position": 1, "parent_id": "100", "topic": null },
            { "id": "103", "type": 0, "name": "elsewhere", "position": 0 },
        ])
    }

    fn run(
        plugin: &mut DuplicateCategory,
        permissions: &str,
        channels: Value,
        wanted: &str,
    ) -> String {
        let session = session();
        let options = [(CATEGORY_OPTION.to_owned(), json!(wanted))];
        let invocation = ChatInvocation {
            command: COMMAND,
            channel_id: Snowflake(2),
            guild_id: Some(Snowflake(60)),
            options: &options,
        };

        let asked = plugin.on_chat_command(context(&session), &invocation);
        let bodies = [
            channels,
            json!({ "owner_id": "9", "roles": [{ "id": "60", "permissions": permissions }] }),
            json!({ "guild_member": { "roles": [] } }),
        ];

        let fetched: Vec<Fetched> = asked
            .fetches
            .into_iter()
            .zip(bodies)
            .map(|(fetch, body)| answer(fetch, 200, body))
            .collect();

        plugin
            .on_fetched(context(&session), Invocation::Chat(invocation), &fetched)
            .content
    }

    fn step(plugin: &mut DuplicateCategory, fetch: Fetch, status: u16, body: Value) -> Queued {
        let session = session();

        plugin.on_background_fetched(context(&session), &[answer(fetch, status, body)]);

        queued(plugin)
    }

    fn tick(plugin: &mut DuplicateCategory) -> Fetch {
        let session = session();

        plugin.on_timer(context(&session));

        queued(plugin).fetches.remove(0)
    }

    #[test]
    fn the_category_and_its_channels_are_made_one_at_a_time_in_order() {
        let mut plugin = DuplicateCategory::default();

        run(&mut plugin, "16", channels(), "games");

        let category = queued(&mut plugin).fetches.remove(0);

        assert_eq!(
            category.body,
            Some(
                json!({ "name": "Games", "type": 4, "position": 3, "permission_overwrites": [
                { "id": "5", "type": 0, "allow": "1024", "deny": "0" },
            ] })
            )
        );
        assert_eq!(
            step(&mut plugin, category, 201, json!({ "id": "200" })).timers,
            vec![PACE_MILLIS]
        );

        let first = tick(&mut plugin);

        assert_eq!(first.body.as_ref().unwrap()["name"], json!("text"));
        assert_eq!(first.body.as_ref().unwrap()["parent_id"], json!("200"));
        assert!(first.body.as_ref().unwrap().get("topic").is_none());

        let limited = step(&mut plugin, first, 429, json!({ "retry_after": 2.0 }));

        assert_eq!(limited.timers, vec![2_000]);

        let again = tick(&mut plugin);

        step(&mut plugin, again, 201, json!({ "id": "201" }));

        let second = tick(&mut plugin);
        let done = step(
            &mut plugin,
            second,
            403,
            json!({ "message": "Missing Permissions" }),
        );

        assert_eq!(
            done.notice_bodies(),
            vec![
                "Stopped after the category and 1 of 2 channels of Games: Missing Permissions. Nothing was deleted."
            ]
        );
    }

    #[test]
    fn a_missing_permission_or_category_copies_nothing() {
        let mut plugin = DuplicateCategory::default();

        assert!(run(&mut plugin, "0", channels(), "100").contains("Manage Channels"));
        assert!(run(&mut plugin, "16", channels(), "103").contains("no category"));
        assert!(queued(&mut plugin).is_empty());
    }

    #[test]
    fn one_copy_runs_at_a_time() {
        let mut plugin = DuplicateCategory::default();
        let session = session();

        run(&mut plugin, "16", channels(), "games");

        let again = plugin.on_chat_command(
            context(&session),
            &ChatInvocation {
                command: COMMAND,
                channel_id: Snowflake(2),
                guild_id: Some(Snowflake(60)),
                options: &[],
            },
        );

        assert_eq!(again.content, BUSY);
    }

    #[test]
    fn too_many_channels_are_refused() {
        let mut plugin = DuplicateCategory::default();
        let mut many = vec![json!({ "id": "100", "type": 4, "name": "big" })];

        many.extend((0..=MAX_CHILDREN).map(
            |index| json!({ "id": (200 + index).to_string(), "type": 0, "parent_id": "100" }),
        ));

        assert!(run(&mut plugin, "16", Value::Array(many), "big").contains("at most 24"));
        assert!(queued(&mut plugin).is_empty());
    }
}
