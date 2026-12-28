use std::{cmp::Reverse, collections::HashMap, mem};

use serde_json::{Map, Value, json};
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, CommandReply, Dispatch, DispatchFlow, Effect, HookContext,
    MessageCommand, MessageInvocation, Plugin, PluginMeta, Snowflake, Timestamp,
};

use crate::{
    target,
    voice_rooms::{self, VoiceRooms},
};

const COMMAND: &str = "voice-stats";
const MENU: &str = "Voice Time";
const SAVED_VERSION: u64 = 1;
const MAX_USERS: usize = 2000;
const LISTED: usize = 20;
const SAVE_EVERY_MILLIS: i64 = 60_000;
const TICK_MILLIS: u64 = 60_000;
const LONGEST_STEP_MILLIS: i64 = 150_000;

static META: PluginMeta = PluginMeta {
    id: "voice-stats",
    name: "Voice Stats",
    description: "Counts the time you share a voice channel with each person, on this machine \
                  only: /voice-stats lists the top 20 and Voice Time under Apps shows one person.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[MessageCommand {
        name: MENU,
        description: "How long you have shared voice with the author.",
        icon: None,
    }],
    chat_commands: &[ChatCommand {
        name: COMMAND,
        description: "List who you have spent the most time in voice with",
        options: &[],
    }],
    settings: &[],
};

#[derive(Default)]
pub struct VoiceStats {
    rooms: VoiceRooms,
    millis: HashMap<Snowflake, u64>,
    together: Vec<Snowflake>,
    counted_to: Timestamp,
    saved_at: Option<Timestamp>,
    tick_due: Option<Timestamp>,
    dirty: bool,
    effects: Vec<Effect>,
}

fn duration(millis: u64) -> String {
    let seconds = millis / 1000;
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);

    if hours > 0 {
        format!("{hours} h {minutes:02} min")
    } else if minutes > 0 {
        format!("{minutes} min {seconds:02} s")
    } else {
        format!("{seconds} s")
    }
}

impl VoiceStats {
    fn count(&mut self, now: Timestamp) {
        let step = (now.unix_millis - self.counted_to.unix_millis).clamp(0, LONGEST_STEP_MILLIS);

        self.counted_to = now;

        let Ok(step) = u64::try_from(step) else {
            return;
        };

        if step == 0 || self.together.is_empty() {
            return;
        }

        for user in &self.together {
            *self.millis.entry(*user).or_default() += step;
        }

        self.dirty = true;
        self.prune();
    }

    fn prune(&mut self) {
        while self.millis.len() > MAX_USERS {
            let least = self
                .millis
                .iter()
                .filter(|(user, _)| !self.together.contains(user))
                .min_by_key(|(user, millis)| (**millis, **user))
                .map(|(user, _)| *user);

            let Some(least) = least else {
                break;
            };

            self.millis.remove(&least);
        }
    }

    fn save(&mut self, now: Timestamp) {
        let users: Map<String, Value> = self
            .millis
            .iter()
            .map(|(user, millis)| (user.to_string(), json!(millis / 1000)))
            .collect();

        self.effects.push(Effect::Save(
            json!({ "version": SAVED_VERSION, "users": users }),
        ));
        self.saved_at = Some(now);
        self.dirty = false;
    }

    fn save_if_due(&mut self, now: Timestamp) {
        let due = self
            .saved_at
            .is_none_or(|at| now.unix_millis - at.unix_millis >= SAVE_EVERY_MILLIS);

        if self.dirty && due {
            self.save(now);
        }
    }

    fn tick(&mut self, now: Timestamp) {
        let lost = self
            .tick_due
            .is_none_or(|due| now.unix_millis - due.unix_millis > SAVE_EVERY_MILLIS);

        if !self.together.is_empty() && lost {
            self.tick_due = Some(Timestamp::from_unix_millis(
                now.unix_millis + SAVE_EVERY_MILLIS,
            ));
            self.effects.push(Effect::Timer {
                after_millis: TICK_MILLIS,
            });
        }
    }

    fn follow(&mut self, own: Option<Snowflake>, now: Timestamp) {
        let sharing: Vec<Snowflake> = own
            .and_then(|own| {
                let channel = self.rooms.channel_of(own)?;

                Some(
                    self.rooms
                        .members(channel)
                        .into_iter()
                        .filter(|member| *member != own)
                        .collect(),
                )
            })
            .unwrap_or_default();
        let before = mem::replace(&mut self.together, sharing);

        let everyone_left = !before.is_empty() && self.together.is_empty();

        if everyone_left && self.dirty {
            self.save(now);
        } else {
            self.save_if_due(now);
        }

        self.tick(now);
    }

    fn top(&self) -> String {
        let mut ranked: Vec<(&Snowflake, &u64)> = self.millis.iter().collect();

        ranked.sort_unstable_by_key(|(user, millis)| (Reverse(**millis), **user));

        if ranked.is_empty() {
            return "No time in voice has been counted yet.".to_owned();
        }

        let lines: Vec<String> = ranked
            .iter()
            .take(LISTED)
            .enumerate()
            .map(|(place, (user, millis))| {
                format!("{}. <@{user}> {}", place + 1, duration(**millis))
            })
            .collect();

        format!("**Time shared in voice**\n{}", lines.join("\n"))
    }
}

impl Plugin for VoiceStats {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn restore(&mut self, saved: &Value) {
        if saved.get("version").and_then(Value::as_u64) != Some(SAVED_VERSION) {
            return;
        }

        self.millis = saved
            .get("users")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter_map(|(user, seconds)| {
                Some((user.parse().ok()?, seconds.as_u64()?.saturating_mul(1000)))
            })
            .collect();
        self.prune();
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        mem::take(&mut self.effects)
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        voice_rooms::WATCHED.contains(&name)
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        self.count(context.now);
        self.rooms.observe(event);
        self.follow(context.session.user_id, context.now);

        DispatchFlow::Forward
    }

    fn on_timer(&mut self, context: HookContext<'_>) {
        self.tick_due = None;
        self.count(context.now);
        self.save_if_due(context.now);
        self.tick(context.now);
    }

    fn on_message_command(
        &mut self,
        context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        let Some(author) = target::author_of(invocation) else {
            return CommandReply::text(target::UNAVAILABLE);
        };

        self.count(context.now);

        if context.session.is_self(author) {
            return CommandReply::text("That is you.");
        }

        match self.millis.get(&author) {
            Some(millis) => CommandReply::text(format!(
                "You have shared voice with <@{author}> for {}.",
                duration(*millis)
            )),
            None => CommandReply::text(format!(
                "No time in voice with <@{author}> has been counted yet."
            )),
        }
    }

    fn on_chat_command(
        &mut self,
        context: HookContext<'_>,
        _invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        self.count(context.now);

        CommandReply::text(self.top())
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{NOW, queued, saved};

    fn session() -> Session {
        Session {
            user_id: Some(Snowflake(1)),
            ..Session::default()
        }
    }

    fn at(session: &Session, seconds: i64) -> HookContext<'_> {
        HookContext {
            session,
            now: Timestamp::from_unix_millis(NOW.unix_millis + seconds * 1000),
        }
    }

    fn voice(plugin: &mut VoiceStats, seconds: i64, user: &str, channel: Value) {
        let session = session();
        let mut event = Dispatch::new(
            "VOICE_STATE_UPDATE",
            None,
            json!({ "user_id": user, "guild_id": "7", "channel_id": channel }),
        );

        plugin.on_dispatch(at(&session, seconds), &mut event);
    }

    fn top(plugin: &mut VoiceStats, seconds: i64) -> String {
        let session = session();
        let invocation = ChatInvocation {
            command: COMMAND,
            channel_id: Snowflake(5),
            guild_id: None,
            options: &[],
        };

        plugin
            .on_chat_command(at(&session, seconds), &invocation)
            .content
    }

    #[test]
    fn only_time_in_the_same_channel_counts() {
        let mut plugin = VoiceStats::default();

        voice(&mut plugin, 0, "2", json!("200"));
        voice(&mut plugin, 0, "3", json!("300"));
        voice(&mut plugin, 10, "1", json!("200"));
        voice(&mut plugin, 100, "2", json!(null));
        voice(&mut plugin, 120, "3", json!("200"));
        voice(&mut plugin, 180, "1", json!(null));

        assert_eq!(
            top(&mut plugin, 500),
            "**Time shared in voice**\n1. <@2> 1 min 30 s\n2. <@3> 1 min 00 s"
        );
    }

    #[test]
    fn it_is_saved_at_most_once_a_minute_and_on_leaving() {
        let session = session();
        let mut plugin = VoiceStats::default();

        voice(&mut plugin, 0, "1", json!("200"));
        voice(&mut plugin, 0, "2", json!("200"));

        assert_eq!(queued(&mut plugin).timers, vec![TICK_MILLIS]);

        voice(&mut plugin, 30, "3", json!("200"));

        assert_eq!(saved(&mut plugin).unwrap()["users"]["2"], json!(30));

        voice(&mut plugin, 40, "4", json!("200"));

        assert!(queued(&mut plugin).saves.is_empty());

        plugin.on_timer(at(&session, 90));

        let effects = queued(&mut plugin);

        assert_eq!(effects.saves.len(), 1);
        assert_eq!(effects.timers, vec![TICK_MILLIS]);

        voice(&mut plugin, 95, "1", json!(null));

        assert_eq!(saved(&mut plugin).unwrap()["users"]["2"], json!(95));
    }

    #[test]
    fn a_long_silence_counts_as_one_step() {
        let mut plugin = VoiceStats::default();

        voice(&mut plugin, 0, "1", json!("200"));
        voice(&mut plugin, 0, "2", json!("200"));

        assert!(top(&mut plugin, 36_000).ends_with("<@2> 2 min 30 s"));
    }

    #[test]
    fn saved_time_comes_back_and_the_menu_reads_it() {
        let session = session();
        let mut plugin = VoiceStats::default();
        let mut stranger = VoiceStats::default();
        let message = json!({ "author": { "id": "2" } });
        let invocation = MessageInvocation {
            command: MENU,
            message_id: Snowflake(9),
            channel_id: Snowflake(5),
            guild_id: None,
            message: Some(&message),
        };

        plugin.restore(&json!({ "version": 1, "users": { "2": 3720, "x": 1, "3": "no" } }));
        stranger.restore(&json!({ "version": 2, "users": { "2": 5 } }));

        assert_eq!(
            plugin
                .on_message_command(at(&session, 0), &invocation)
                .content,
            "You have shared voice with <@2> for 1 h 02 min."
        );
        assert!(
            stranger
                .on_message_command(at(&session, 0), &invocation)
                .content
                .starts_with("No time")
        );
    }

    #[test]
    fn at_most_two_thousand_people_are_kept() {
        let mut plugin = VoiceStats::default();
        let users: Map<String, Value> = (0..2005_u64)
            .map(|user| (user.to_string(), json!(user + 1)))
            .collect();

        plugin.restore(&json!({ "version": 1, "users": users }));

        assert_eq!(plugin.millis.len(), MAX_USERS);
        assert!(!plugin.millis.contains_key(&Snowflake(4)));
        assert!(plugin.millis.contains_key(&Snowflake(5)));
    }
}
