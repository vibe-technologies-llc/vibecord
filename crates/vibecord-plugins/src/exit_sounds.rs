use std::mem;

use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, Effect, Fetch, Fetched, GatewayCommand, HookContext, Opcode, Plugin,
    PluginMeta, PluginSettings, SendFlow, SettingSpec, Snowflake, Timestamp,
};

use crate::voice_rooms::{self, VoiceRooms};

const SOUND: &str = "sound";
const SERVER: &str = "server";
const RESUMED: &str = "RESUMED";
const READY: &str = "READY";
const MARKER: &str = "vibecord_exit";
const WAIT_MILLIS: u64 = 1500;
const TIMER_SLACK_MILLIS: i64 = 100;

static META: PluginMeta = PluginMeta {
    id: "exit-sounds",
    name: "Exit Sounds",
    description: "Plays a soundboard sound of your choice to the others when you leave a voice \
                  channel, holding the leave back for at most 1.5 seconds while it starts.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec::text(SOUND, "Id of the soundboard sound to play.", ""),
        SettingSpec::text(
            SERVER,
            "Id of the server the sound belongs to; leave empty for Discord's own sounds.",
            "",
        ),
    ],
};

struct Held {
    serial: u64,
    data: Value,
    guild: Option<Snowflake>,
    since: Timestamp,
}

#[derive(Default)]
pub struct ExitSounds {
    sound: Option<Snowflake>,
    server: Option<Snowflake>,
    rooms: VoiceRooms,
    held: Option<Held>,
    released: Option<(u64, Value)>,
    void_below: u64,
    serial: u64,
    effects: Vec<Effect>,
}

impl ExitSounds {
    fn send(&mut self, serial: u64, data: &Value) {
        let mut marked = data.clone();

        marked[MARKER] = json!(serial);
        self.effects.push(Effect::Gateway(GatewayCommand {
            op: Opcode::VOICE_STATE_UPDATE,
            data: marked,
        }));
    }

    fn release(&mut self) {
        if let Some(held) = self.held.take() {
            self.send(held.serial, &held.data);
            self.released = Some((held.serial, held.data));
        }
    }

    fn resend_unsent(&mut self) {
        if let Some((serial, data)) = self.released.clone() {
            self.send(serial, &data);
        }
    }

    fn own_channel(&self, context: HookContext<'_>, guild: Option<Snowflake>) -> Option<Snowflake> {
        let state = self.rooms.state_of(context.session.user_id?)?;
        let ours = context.session.gateway_session.as_deref();

        if let (Some(ours), Some(theirs)) = (ours, state.session.as_deref())
            && ours != theirs
        {
            return None;
        }

        (guild.is_none() || guild == state.guild).then_some(state.channel)
    }

    fn hold(&mut self, context: HookContext<'_>, data: &Value) -> SendFlow {
        let guild = Snowflake::field(data, "guild_id");
        let Some(sound) = self.sound else {
            return SendFlow::Forward;
        };
        let Some(channel) = self.own_channel(context, guild) else {
            return SendFlow::Forward;
        };

        self.serial += 1;
        self.held = Some(Held {
            serial: self.serial,
            data: data.clone(),
            guild,
            since: context.now,
        });

        let mut body = json!({ "sound_id": sound.json() });

        if let Some(server) = self.server {
            body["source_guild_id"] = server.json();
        }

        self.effects.push(Effect::Timer {
            after_millis: WAIT_MILLIS,
        });
        self.effects.push(Effect::Fetch(vec![
            Fetch::discord(
                Method::POST,
                format!("/channels/{channel}/send-soundboard-sound"),
            )
            .json(body)
            .tagged(self.serial.to_string()),
        ]));

        SendFlow::Drop
    }

    fn pass_own(&mut self, command: &mut GatewayCommand, serial: u64) -> SendFlow {
        if let Some(object) = command.data.as_object_mut() {
            object.remove(MARKER);
        }

        if serial < self.void_below {
            return SendFlow::Drop;
        }

        if self
            .released
            .as_ref()
            .is_some_and(|(sent, _)| *sent == serial)
        {
            self.released = None;
        }

        SendFlow::Forward
    }
}

impl Plugin for ExitSounds {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.sound = settings.text(SOUND).trim().parse().ok();
        self.server = settings.text(SERVER).trim().parse().ok();
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        mem::take(&mut self.effects)
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        voice_rooms::WATCHED.contains(&name) || name == RESUMED
    }

    fn on_dispatch(&mut self, _context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        self.rooms.observe(event);

        if event.is(READY) || event.is(RESUMED) {
            if self.held.is_some() {
                self.release();
            } else {
                self.resend_unsent();
            }
        }

        DispatchFlow::Forward
    }

    fn wants_command(&self, op: Opcode) -> bool {
        op == Opcode::VOICE_STATE_UPDATE
    }

    fn on_command(&mut self, context: HookContext<'_>, command: &mut GatewayCommand) -> SendFlow {
        if let Some(serial) = command.data.get(MARKER).and_then(Value::as_u64) {
            return self.pass_own(command, serial);
        }

        let joins = Snowflake::field(&command.data, "channel_id").is_some();
        let leaves = command.data.get("channel_id") == Some(&Value::Null);

        if joins {
            self.held = None;
            self.released = None;
            self.void_below = self.serial + 1;

            return SendFlow::Forward;
        }

        if !leaves {
            return SendFlow::Forward;
        }

        let guild = Snowflake::field(&command.data, "guild_id");

        if let Some(held) = &self.held {
            if guild.is_none() || held.guild.is_none() || guild == held.guild {
                self.held = None;
            }

            return SendFlow::Forward;
        }

        if self.released.is_some() {
            return SendFlow::Forward;
        }

        self.hold(context, &command.data.clone())
    }

    fn on_background_fetched(
        &mut self,
        _context: HookContext<'_>,
        fetched: &[Fetched],
    ) -> Vec<Dispatch> {
        let answered = self
            .held
            .as_ref()
            .is_some_and(|held| Fetched::tagged(fetched, &held.serial.to_string()).is_some());

        if answered {
            self.release();
        }

        Vec::new()
    }

    fn on_timer(&mut self, context: HookContext<'_>) {
        let due = self.held.as_ref().is_some_and(|held| {
            let waited = context.now.unix_millis - held.since.unix_millis;

            waited < 0 || waited >= WAIT_MILLIS as i64 - TIMER_SLACK_MILLIS
        });

        if due {
            self.release();
        }
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{FetchError, FetchResponse, FetchTarget, Session};

    use super::*;
    use crate::testing::{NOW, Queued, configured, queued, reconfigure};

    fn session() -> Session {
        Session {
            user_id: Some(Snowflake(1)),
            gateway_session: Some("mine".to_owned()),
            ..Session::default()
        }
    }

    fn at(session: &Session, millis: i64) -> HookContext<'_> {
        HookContext {
            session,
            now: Timestamp::from_unix_millis(NOW.unix_millis + millis),
        }
    }

    fn event(plugin: &mut ExitSounds, name: &str, data: Value) {
        let session = session();

        assert!(plugin.wants_dispatch(name));

        plugin.on_dispatch(at(&session, 0), &mut Dispatch::new(name, None, data));
    }

    fn state(plugin: &mut ExitSounds, device: &str, channel: Value) {
        event(
            plugin,
            "VOICE_STATE_UPDATE",
            json!({ "user_id": "1", "guild_id": "7", "session_id": device, "channel_id": channel }),
        );
    }

    fn joined() -> ExitSounds {
        let mut plugin = configured(
            ExitSounds::default(),
            json!({ "sound": "9", "server": "7" }),
        );

        state(&mut plugin, "mine", json!("200"));

        plugin
    }

    fn command(plugin: &mut ExitSounds, millis: i64, data: Value) -> (SendFlow, Value) {
        let session = session();
        let mut command = GatewayCommand {
            op: Opcode::VOICE_STATE_UPDATE,
            data,
        };

        let flow = plugin.on_command(at(&session, millis), &mut command);

        (flow, command.data)
    }

    fn leave() -> Value {
        json!({ "guild_id": "7", "channel_id": null, "self_mute": false })
    }

    fn held(plugin: &mut ExitSounds) -> Queued {
        assert_eq!(command(plugin, 0, leave()).0, SendFlow::Drop);

        queued(plugin)
    }

    fn timer(plugin: &mut ExitSounds, millis: i64) -> Vec<GatewayCommand> {
        let session = session();

        plugin.on_timer(at(&session, millis));

        queued(plugin).gateway
    }

    fn answered(plugin: &mut ExitSounds, fetch: Fetch, status: Option<u16>) -> Vec<GatewayCommand> {
        let session = session();
        let result = status
            .map(|status| FetchResponse {
                status,
                content_type: None,
                body: Vec::new(),
            })
            .ok_or(FetchError::NoDiscordSession);

        plugin.on_background_fetched(at(&session, 300), &[Fetched { fetch, result }]);

        queued(plugin).gateway
    }

    fn sent_once(plugin: &mut ExitSounds, commands: Vec<GatewayCommand>) {
        assert_eq!(commands.len(), 1);

        let (flow, data) = command(plugin, 400, commands[0].data.clone());

        assert_eq!((flow, data), (SendFlow::Forward, leave()));
        assert!(queued(plugin).is_empty());
    }

    #[test]
    fn the_leave_waits_for_the_sound_and_goes_out_once() {
        for status in [Some(200), Some(403), None] {
            let mut plugin = joined();

            let effects = held(&mut plugin);
            let sound = effects.fetches[0].clone();

            assert_eq!(effects.timers, vec![WAIT_MILLIS]);
            assert!(effects.gateway.is_empty());
            assert_eq!(
                sound.target,
                FetchTarget::Discord {
                    route: "/channels/200/send-soundboard-sound".into()
                }
            );
            assert_eq!(
                sound.body,
                Some(json!({ "sound_id": "9", "source_guild_id": "7" }))
            );

            let released = answered(&mut plugin, sound.clone(), status);

            assert!(timer(&mut plugin, 1500).is_empty());
            assert!(answered(&mut plugin, sound, status).is_empty());

            sent_once(&mut plugin, released);
        }
    }

    #[test]
    fn the_timer_releases_it_when_no_answer_comes() {
        let mut plugin = joined();

        let sound = held(&mut plugin).fetches[0].clone();

        assert!(timer(&mut plugin, 700).is_empty());

        let released = timer(&mut plugin, 1500);

        assert!(answered(&mut plugin, sound, Some(200)).is_empty());

        sent_once(&mut plugin, released);
    }

    #[test]
    fn a_second_leave_goes_straight_out_and_cancels_the_held_one() {
        let mut plugin = joined();

        let sound = held(&mut plugin).fetches[0].clone();

        assert_eq!(command(&mut plugin, 100, leave()).0, SendFlow::Forward);
        assert!(timer(&mut plugin, 1500).is_empty());
        assert!(answered(&mut plugin, sound, Some(200)).is_empty());
    }

    #[test]
    fn joining_again_cancels_the_held_leave_even_once_queued() {
        let join = json!({ "guild_id": "7", "channel_id": "300" });
        let mut plugin = joined();

        held(&mut plugin);
        command(&mut plugin, 100, join.clone());

        assert!(timer(&mut plugin, 1500).is_empty());

        held(&mut plugin);

        let released = timer(&mut plugin, 1500);

        command(&mut plugin, 1600, join);

        assert_eq!(
            command(&mut plugin, 1700, released[0].data.clone()).0,
            SendFlow::Drop
        );
    }

    #[test]
    fn a_reconnect_releases_a_held_leave_and_repeats_an_unsent_one() {
        for name in [READY, RESUMED] {
            let mut plugin = joined();

            held(&mut plugin);
            event(&mut plugin, name, json!({}));

            assert_eq!(queued(&mut plugin).gateway.len(), 1);

            event(&mut plugin, name, json!({}));

            let again = queued(&mut plugin).gateway;

            sent_once(&mut plugin, again);
            event(&mut plugin, name, json!({}));

            assert!(queued(&mut plugin).is_empty());
        }
    }

    #[test]
    fn a_leave_that_is_not_ours_to_hold_goes_out_at_once() {
        let mut no_sound = joined();
        let mut bad_sound = joined();
        let mut other_server = joined();
        let mut other_device = joined();
        let mut not_in_voice = configured(ExitSounds::default(), json!({ "sound": "9" }));

        reconfigure(&mut no_sound, json!({}));
        reconfigure(&mut bad_sound, json!({ "sound": "airhorn" }));
        state(&mut other_device, "phone", json!("200"));

        for plugin in [
            &mut no_sound,
            &mut bad_sound,
            &mut other_device,
            &mut not_in_voice,
        ] {
            assert_eq!(command(plugin, 0, leave()).0, SendFlow::Forward);
            assert!(queued(plugin).is_empty());
        }

        for data in [
            json!({ "guild_id": "8", "channel_id": null }),
            json!({ "guild_id": "7" }),
            json!("nonsense"),
        ] {
            assert_eq!(command(&mut other_server, 0, data).0, SendFlow::Forward);
        }

        assert!(queued(&mut other_server).is_empty());
    }
}
