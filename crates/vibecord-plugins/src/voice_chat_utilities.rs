use std::collections::HashMap;

use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, ChatOption, ChatOptionKind, CommandReply, Dispatch, DispatchFlow,
    Fetch, Fetched, HookContext, Invocation, MAX_FETCHES_PER_ROUND, Plugin, PluginMeta, Snowflake,
};

use crate::{
    bounded::Bounded,
    guild_state::{Guilds, roles_of},
    permissions::{Member, channel_permissions, server_permissions},
    target,
    voice_rooms::{self, VoiceRooms},
};

const MOVE: &str = "voice-move";
const MUTE: &str = "voice-mute";
const UNMUTE: &str = "voice-unmute";
const DISCONNECT: &str = "voice-disconnect";
const CHANNEL: &str = "channel";
const GUILD_TAG: &str = "guild";
const PROFILE_TAG: &str = "profile";
const SOURCE_TAG: &str = "source";
const TARGET_TAG: &str = "target";
const RUN_PREFIX: &str = "run";
const MUTE_MEMBERS: (u64, &str) = (1 << 22, "Mute Members");
const MOVE_MEMBERS: (u64, &str) = (1 << 24, "Move Members");
const CONNECT: (u64, &str) = (1 << 20, "Connect");
const ROUNDS: usize = 4;
const WITH_KNOWN_PERMISSIONS: usize = ROUNDS * MAX_FETCHES_PER_ROUND;
const ASKING_PERMISSIONS: usize = (ROUNDS - 1) * MAX_FETCHES_PER_ROUND;
const MAX_RUNS: usize = 16;
const EXTRA_DISPATCHES: &[&str] = &[
    "GUILD_UPDATE",
    "GUILD_ROLE_CREATE",
    "GUILD_ROLE_UPDATE",
    "GUILD_ROLE_DELETE",
    "GUILD_MEMBER_UPDATE",
    "CHANNEL_CREATE",
    "CHANNEL_UPDATE",
    "CHANNEL_DELETE",
];

static META: PluginMeta = PluginMeta {
    id: "voice-chat-utilities",
    name: "Voice Chat Utilities",
    description: "Adds /voice-move, /voice-mute, /voice-unmute and /voice-disconnect, which act on \
                  everyone else in your voice channel, if your permissions allow it.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[
        ChatCommand {
            name: MOVE,
            description: "Move everyone else in your voice channel to another one",
            options: &[ChatOption {
                name: CHANNEL,
                description: "The voice channel's id",
                kind: ChatOptionKind::Text,
                required: true,
            }],
        },
        ChatCommand {
            name: MUTE,
            description: "Server mute everyone else in your voice channel",
            options: &[],
        },
        ChatCommand {
            name: UNMUTE,
            description: "Lift the server mute of everyone else in your voice channel",
            options: &[],
        },
        ChatCommand {
            name: DISCONNECT,
            description: "Disconnect everyone else from your voice channel",
            options: &[],
        },
    ],
    settings: &[],
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Move(Snowflake),
    Mute(bool),
    Disconnect,
}

impl Action {
    fn body(self) -> Value {
        match self {
            Self::Move(channel) => json!({ "channel_id": channel.json() }),
            Self::Mute(mute) => json!({ "mute": mute }),
            Self::Disconnect => json!({ "channel_id": null }),
        }
    }

    fn needed_here(self) -> (u64, &'static str) {
        match self {
            Self::Mute(_) => MUTE_MEMBERS,
            Self::Move(_) | Self::Disconnect => MOVE_MEMBERS,
        }
    }

    fn done(self) -> &'static str {
        match self {
            Self::Move(_) => "Moved",
            Self::Mute(true) => "Muted",
            Self::Mute(false) => "Unmuted",
            Self::Disconnect => "Disconnected",
        }
    }
}

struct Run {
    action: Action,
    guild: Snowflake,
    source: Snowflake,
    queue: Vec<Snowflake>,
    succeeded: usize,
    refused: usize,
    rate_limited: usize,
}

struct Channel {
    guild: Snowflake,
    overwrites: Value,
}

pub struct VoiceChatUtilities {
    rooms: VoiceRooms,
    guilds: Guilds,
    channels: HashMap<Snowflake, Channel>,
    runs: Bounded<u64, Run>,
    serial: u64,
}

impl Default for VoiceChatUtilities {
    fn default() -> Self {
        Self {
            rooms: VoiceRooms::default(),
            guilds: Guilds::default(),
            channels: HashMap::new(),
            runs: Bounded::new(MAX_RUNS),
            serial: 0,
        }
    }
}

fn items<'a>(object: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    object
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

fn missing(permissions: u64, needed: (u64, &'static str)) -> Option<&'static str> {
    (permissions & needed.0 == 0).then_some(needed.1)
}

fn refusal(action: Action, here: u64, there: Option<u64>) -> Option<String> {
    let lacking = missing(here, action.needed_here())
        .map(|name| (name, "your voice channel"))
        .or_else(|| {
            there
                .and_then(|there| missing(there, CONNECT))
                .map(|name| (name, "the channel to move to"))
        });

    lacking.map(|(name, place)| format!("You lack the {name} permission in {place}."))
}

fn member_route(guild: Snowflake, member: Snowflake) -> String {
    format!("/guilds/{guild}/members/{member}")
}

impl VoiceChatUtilities {
    fn learn_channel(&mut self, channel: &Value, guild: Option<Snowflake>) {
        if let Some(id) = Snowflake::field(channel, "id")
            && let Some(guild) = Snowflake::field(channel, "guild_id").or(guild)
            && let Some(overwrites) = channel.get("permission_overwrites")
        {
            self.channels.insert(
                id,
                Channel {
                    guild,
                    overwrites: json!({ "permission_overwrites": overwrites }),
                },
            );
        }
    }

    fn learn_guild(&mut self, own: Option<Snowflake>, guild: &Value, merged: Option<&Value>) {
        self.guilds.learn(own, guild, merged);

        let id = Snowflake::field(guild, "id");
        let updates = guild
            .get("partial_updates")
            .map(|updates| items(updates, "channels").collect::<Vec<_>>())
            .unwrap_or_default();

        for channel in items(guild, "channels").chain(updates) {
            self.learn_channel(channel, id);
        }
    }

    fn observe_guilds(&mut self, own: Option<Snowflake>, event: &Dispatch) {
        let data = &event.data;

        match event.name.as_str() {
            "READY" => {
                self.guilds.clear();
                self.channels.clear();

                for (index, guild) in items(data, "guilds").enumerate() {
                    let merged = data
                        .get("merged_members")
                        .and_then(|members| members.get(index));

                    self.learn_guild(own, guild, merged);
                }
            }

            "GUILD_CREATE" | "GUILD_UPDATE" => self.learn_guild(own, data, None),
            "GUILD_ROLE_CREATE" | "GUILD_ROLE_UPDATE" => self.guilds.change_role(data, false),
            "GUILD_ROLE_DELETE" => self.guilds.change_role(data, true),
            "CHANNEL_CREATE" | "CHANNEL_UPDATE" => self.learn_channel(data, None),

            "CHANNEL_DELETE" => {
                if let Some(id) = Snowflake::field(data, "id") {
                    self.channels.remove(&id);
                }
            }

            "GUILD_MEMBER_UPDATE" => {
                if let Some(own) = own {
                    self.guilds.update_member(own, data);
                }
            }

            _ => {}
        }
    }

    fn known_permissions(
        &self,
        own: Snowflake,
        guild: Snowflake,
        channel: Snowflake,
    ) -> Option<u64> {
        let (base, member) = self.guilds.server_permissions(own, guild)?;
        let channel = self
            .channels
            .get(&channel)
            .filter(|channel| channel.guild == guild)?;

        Some(channel_permissions(
            base,
            &channel.overwrites,
            guild,
            &member,
        ))
    }

    fn action(invocation: &ChatInvocation<'_>) -> Result<Action, &'static str> {
        match invocation.command {
            MUTE => Ok(Action::Mute(true)),
            UNMUTE => Ok(Action::Mute(false)),
            DISCONNECT => Ok(Action::Disconnect),
            _ => invocation
                .text(CHANNEL)
                .and_then(target::channel_id)
                .map(Action::Move)
                .ok_or("Give the voice channel's id, such as 123456789."),
        }
    }

    fn next_round(&mut self, serial: u64) -> CommandReply {
        let Some(run) = self.runs.get_mut(&serial) else {
            return CommandReply::text("vibecord lost track of this command.");
        };

        if run.queue.is_empty() {
            let report = report(run);

            self.runs.remove(&serial);

            return CommandReply::text(report);
        }

        let fetches = run
            .queue
            .drain(..run.queue.len().min(MAX_FETCHES_PER_ROUND))
            .map(|member| {
                Fetch::discord(Method::PATCH, member_route(run.guild, member))
                    .json(run.action.body())
                    .tagged(format!("{RUN_PREFIX}:{serial}"))
            })
            .collect();

        CommandReply::fetching(fetches)
    }

    fn checked(&mut self, own: Snowflake, serial: u64, fetched: &[Fetched]) -> CommandReply {
        let answer = |tag: &str| {
            Fetched::tagged(fetched, &format!("{tag}:{serial}")).and_then(Fetched::success_json)
        };
        let Some(run) = self.runs.get(&serial) else {
            return CommandReply::text("vibecord lost track of this command.");
        };
        let (action, guild_id) = (run.action, run.guild);

        let (Some(guild), Some(profile), Some(source)) =
            (answer(GUILD_TAG), answer(PROFILE_TAG), answer(SOURCE_TAG))
        else {
            self.runs.remove(&serial);

            return CommandReply::text(
                "Discord did not send your permissions here, so nothing was changed.",
            );
        };
        let member = Member {
            id: own,
            roles: profile
                .get("guild_member")
                .map(roles_of)
                .unwrap_or_default(),
        };

        let base = server_permissions(&guild, guild_id, &member);
        let here = channel_permissions(base, &source, guild_id, &member);

        let there = match action {
            Action::Move(_) => {
                let Some(channel) = answer(TARGET_TAG)
                    .filter(|channel| Snowflake::field(channel, "guild_id") == Some(guild_id))
                else {
                    self.runs.remove(&serial);

                    return CommandReply::text("There is no channel with that id in this server.");
                };

                Some(channel_permissions(base, &channel, guild_id, &member))
            }

            Action::Mute(_) | Action::Disconnect => None,
        };

        if let Some(refusal) = refusal(action, here, there) {
            self.runs.remove(&serial);

            return CommandReply::text(refusal);
        }

        self.next_round(serial)
    }
}

fn report(run: &Run) -> String {
    let mut report = format!(
        "{} {} of {} in <#{}>.",
        run.action.done(),
        run.succeeded,
        run.succeeded + run.refused,
        run.source
    );

    if run.refused > 0 {
        report.push_str(&format!(" Discord refused {}", run.refused));

        if run.rate_limited > 0 {
            report.push_str(&format!(
                ", {} of them for going too fast",
                run.rate_limited
            ));
        }

        report.push('.');
    }

    report
}

impl Plugin for VoiceChatUtilities {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        voice_rooms::WATCHED.contains(&name) || EXTRA_DISPATCHES.contains(&name)
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        self.rooms.observe(event);
        self.observe_guilds(context.session.user_id, event);

        DispatchFlow::Forward
    }

    fn on_chat_command(
        &mut self,
        context: HookContext<'_>,
        invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        let action = match Self::action(invocation) {
            Ok(action) => action,
            Err(reason) => return CommandReply::text(reason),
        };
        let Some((own, state)) = context
            .session
            .user_id
            .and_then(|own| Some((own, self.rooms.state_of(own)?)))
        else {
            return CommandReply::text("Join a voice channel first.");
        };
        let source = state.channel;
        let Some(guild) = state.guild else {
            return CommandReply::text("This only works in a server's voice channel.");
        };

        if action == Action::Move(source) {
            return CommandReply::text("Everyone is in that channel already.");
        }

        let queue: Vec<Snowflake> = self
            .rooms
            .members(source)
            .into_iter()
            .filter(|member| *member != own)
            .collect();

        if queue.is_empty() {
            return CommandReply::text("Nobody else is in your voice channel.");
        }

        let target = match action {
            Action::Move(target) => Some(target),
            Action::Mute(_) | Action::Disconnect => None,
        };
        let here = self.known_permissions(own, guild, source);
        let there = target.map(|target| self.known_permissions(own, guild, target));

        let known = here.is_some() && there != Some(None);
        let (capacity, why) = if known {
            (WITH_KNOWN_PERMISSIONS, "")
        } else {
            (
                ASKING_PERMISSIONS,
                " (one round goes to asking Discord for your permissions)",
            )
        };

        if queue.len() > capacity {
            return CommandReply::text(format!(
                "There are {} other people here, and one command reaches {capacity}{why}.",
                queue.len()
            ));
        }

        if known
            && let Some(here) = here
            && let Some(refusal) = refusal(action, here, there.flatten())
        {
            return CommandReply::text(refusal);
        }

        self.serial += 1;

        let serial = self.serial;

        self.runs.insert(
            serial,
            Run {
                action,
                guild,
                source,
                queue,
                succeeded: 0,
                refused: 0,
                rate_limited: 0,
            },
        );

        if known {
            return self.next_round(serial);
        }

        let mut checks = vec![
            Fetch::discord(Method::GET, format!("/guilds/{guild}"))
                .tagged(format!("{GUILD_TAG}:{serial}")),
            Fetch::discord(
                Method::GET,
                format!("/users/{own}/profile?guild_id={guild}"),
            )
            .tagged(format!("{PROFILE_TAG}:{serial}")),
            Fetch::discord(Method::GET, format!("/channels/{source}"))
                .tagged(format!("{SOURCE_TAG}:{serial}")),
        ];

        if let Some(target) = target {
            checks.push(
                Fetch::discord(Method::GET, format!("/channels/{target}"))
                    .tagged(format!("{TARGET_TAG}:{serial}")),
            );
        }

        CommandReply::fetching(checks)
    }

    fn on_fetched(
        &mut self,
        context: HookContext<'_>,
        _invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let Some((kind, serial)) = fetched
            .first()
            .and_then(|first| first.fetch.tag.split_once(':'))
            .and_then(|(kind, serial)| Some((kind, serial.parse::<u64>().ok()?)))
        else {
            return CommandReply::text("vibecord lost track of this command.");
        };

        if kind != RUN_PREFIX {
            let Some(own) = context.session.user_id else {
                return CommandReply::text("vibecord does not know your account yet.");
            };

            return self.checked(own, serial, fetched);
        }

        if let Some(run) = self.runs.get_mut(&serial) {
            for outcome in fetched {
                if outcome.success().is_some() {
                    run.succeeded += 1;
                } else {
                    run.refused += 1;

                    if outcome
                        .response()
                        .is_some_and(|response| response.status == 429)
                    {
                        run.rate_limited += 1;
                    }
                }
            }
        }

        self.next_round(serial)
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{FetchResponse, FetchTarget, Session};

    use super::*;
    use crate::testing::{context, fetched};

    const GUILD: u64 = 7;
    const SOURCE: &str = "200";
    const TARGET: &str = "300";

    fn session() -> Session {
        Session {
            user_id: Some(Snowflake(1)),
            ..Session::default()
        }
    }

    fn event(plugin: &mut VoiceChatUtilities, name: &str, data: Value) {
        assert!(plugin.wants_dispatch(name));

        plugin.on_dispatch(context(&session()), &mut Dispatch::new(name, None, data));
    }

    fn guild(permissions: u64) -> Value {
        json!({
            "id": "7",
            "owner_id": "99",
            "roles": [{ "id": "7", "permissions": permissions.to_string() }],
            "members": [{ "user_id": "1", "roles": [] }],
            "channels": [
                { "id": SOURCE, "permission_overwrites": [] },
                { "id": TARGET, "permission_overwrites": [] },
            ],
        })
    }

    fn joined(plugin: &mut VoiceChatUtilities, others: u64) {
        for user in 1..=others + 1 {
            event(
                plugin,
                "VOICE_STATE_UPDATE",
                json!({ "user_id": user.to_string(), "guild_id": "7", "channel_id": SOURCE }),
            );
        }
    }

    fn plugin(permissions: u64, others: u64) -> VoiceChatUtilities {
        let mut plugin = VoiceChatUtilities::default();

        event(&mut plugin, "GUILD_CREATE", guild(permissions));
        joined(&mut plugin, others);

        plugin
    }

    fn chat<'a>(command: &'a str, options: &'a [(String, Value)]) -> ChatInvocation<'a> {
        ChatInvocation {
            command,
            channel_id: Snowflake(5),
            guild_id: Some(Snowflake(GUILD)),
            options,
        }
    }

    fn run(plugin: &mut VoiceChatUtilities, command: &str, target: Option<&str>) -> CommandReply {
        let options: Vec<(String, Value)> = target
            .map(|target| (CHANNEL.to_owned(), json!(target)))
            .into_iter()
            .collect();

        plugin.on_chat_command(context(&session()), &chat(command, &options))
    }

    fn answer(
        plugin: &mut VoiceChatUtilities,
        fetches: Vec<Fetch>,
        status: impl Fn(usize) -> u16,
    ) -> CommandReply {
        let answered: Vec<Fetched> = fetches
            .into_iter()
            .enumerate()
            .map(|(index, fetch)| fetched(fetch, status(index)))
            .collect();

        plugin.on_fetched(
            context(&session()),
            Invocation::Chat(chat(MOVE, &[])),
            &answered,
        )
    }

    #[test]
    fn everyone_else_is_moved_in_rounds_of_eight_and_counted() {
        let mut plugin = plugin(MOVE_MEMBERS.0 | CONNECT.0, 10);

        let first = run(&mut plugin, MOVE, Some("<#300>")).fetches;

        assert_eq!(first.len(), MAX_FETCHES_PER_ROUND);
        assert_eq!(
            first[0].target,
            FetchTarget::Discord {
                route: "/guilds/7/members/2".into()
            }
        );
        assert_eq!(first[0].method, Method::PATCH);
        assert_eq!(first[0].body, Some(json!({ "channel_id": "300" })));

        let second = answer(
            &mut plugin,
            first,
            |index| if index == 0 { 429 } else { 204 },
        );

        assert_eq!(second.fetches.len(), 2);

        let done = answer(&mut plugin, second.fetches, |_| 403);

        assert_eq!(
            done.content,
            "Moved 7 of 10 in <#200>. Discord refused 3, 1 of them for going too fast."
        );
    }

    #[test]
    fn mutes_and_disconnects_send_their_own_bodies() {
        let mut plugin = plugin(MUTE_MEMBERS.0 | MOVE_MEMBERS.0, 1);

        for (command, body) in [
            (MUTE, json!({ "mute": true })),
            (UNMUTE, json!({ "mute": false })),
            (DISCONNECT, json!({ "channel_id": null })),
        ] {
            assert_eq!(run(&mut plugin, command, None).fetches[0].body, Some(body));
        }
    }

    #[test]
    fn the_missing_permission_is_named_and_nothing_is_sent() {
        let mut nothing = plugin(0, 2);
        let mut mover = plugin(MOVE_MEMBERS.0, 2);

        let muted = run(&mut nothing, MUTE, None);
        let moved = run(&mut mover, MOVE, Some(TARGET));

        assert!(muted.fetches.is_empty() && moved.fetches.is_empty());
        assert!(muted.content.contains("Mute Members"));
        assert!(
            moved
                .content
                .contains("Connect permission in the channel to move to")
        );
    }

    #[test]
    fn thirty_two_people_are_the_most() {
        let mut full = plugin(MOVE_MEMBERS.0, 32);
        let mut crowded = plugin(MOVE_MEMBERS.0, 33);

        assert_eq!(run(&mut full, DISCONNECT, None).fetches.len(), 8);
        assert!(
            run(&mut crowded, DISCONNECT, None)
                .content
                .contains("reaches 32")
        );
    }

    #[test]
    fn unknown_permissions_are_asked_of_discord_first() {
        let mut plugin = VoiceChatUtilities::default();

        joined(&mut plugin, 2);

        let checks = run(&mut plugin, MOVE, Some(TARGET)).fetches;

        assert_eq!(checks.len(), 4);

        let bodies = [
            guild(MOVE_MEMBERS.0 | CONNECT.0),
            json!({ "guild_member": { "roles": [] } }),
            json!({ "id": SOURCE, "guild_id": "7" }),
            json!({ "id": TARGET, "guild_id": "7" }),
        ];
        let answered: Vec<Fetched> = checks
            .into_iter()
            .zip(bodies)
            .map(|(fetch, body)| Fetched {
                fetch,
                result: Ok(FetchResponse {
                    status: 200,
                    content_type: None,
                    body: body.to_string().into_bytes(),
                }),
            })
            .collect();

        let next = plugin.on_fetched(
            context(&session()),
            Invocation::Chat(chat(MOVE, &[])),
            &answered,
        );

        assert_eq!(next.fetches.len(), 2);

        let mut many = VoiceChatUtilities::default();

        joined(&mut many, 25);

        assert!(
            run(&mut many, DISCONNECT, None)
                .content
                .contains("reaches 24")
        );
    }

    #[test]
    fn outside_a_call_or_alone_nothing_happens() {
        let mut outside = VoiceChatUtilities::default();
        let mut alone = plugin(MOVE_MEMBERS.0, 0);

        assert!(run(&mut outside, MUTE, None).content.contains("Join"));
        assert!(run(&mut alone, MUTE, None).content.contains("Nobody else"));
        assert!(
            run(&mut alone, MOVE, Some("x"))
                .content
                .contains("channel's id")
        );
    }
}
