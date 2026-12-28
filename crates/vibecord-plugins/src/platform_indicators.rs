use std::collections::{HashMap, HashSet, VecDeque};

use serde_json::{Value, json};
use vibecord_control::known::platform_indicators;
use vibecord_plugin_api::{
    ControlRefusal, Dispatch, DispatchFlow, GatewayCommand, HookContext, Opcode, Options, Plugin,
    PluginMeta, PluginSettings, RequestHead, RestResponse, SendFlow, SettingSpec, Snowflake,
};

use crate::{bounded::Bounded, routes};

const READY: &str = "READY";
const PRESENCE_EVENTS: [&str; 7] = [
    READY,
    "READY_SUPPLEMENTAL",
    "PRESENCE_UPDATE",
    "PRESENCES_REPLACE",
    "GUILD_CREATE",
    "GUILD_MEMBERS_CHUNK",
    "GUILD_MEMBER_LIST_UPDATE",
];
const MESSAGE_EVENTS: [&str; 2] = ["MESSAGE_CREATE", "MESSAGE_UPDATE"];
const PLACES: &str = "places";
const PLACE_OPTIONS: Options = &[
    ("member-list", "Server and group member lists"),
    ("messages", "After the author's name on messages"),
    ("friends-page", "The Friends page"),
    ("active-now", "The Active Now sidebar"),
    ("dm-list", "The Direct Messages list"),
    ("profiles", "Profile popouts and full profiles"),
];
const MESSAGES_PLACE: u8 = 1 << 1;
const RECENT_AUTHORS: usize = 24;
const OWNERS_KEPT: usize = 20_000;
const PLATFORMS: [&str; 4] = ["desktop", "mobile", "web", "embedded"];
const STATUS_BITS: u32 = 2;
const STATUS_MASK: u8 = 0b11;
const DESKTOP: u8 = 0;

static META: PluginMeta = PluginMeta {
    id: platform_indicators::ID,
    name: "Platform Indicators",
    description: "Shows which devices people are online from (desktop, mobile, web, console) as \
                  icons in their status colour next to their name, in the places picked \
                  below. Works through the in-client layer (the platform hooks).",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec::bool("show_bots", "Draw the icons for bots too.", true),
        SettingSpec::list(
            PLACES,
            "Where the icons are drawn.",
            &[
                "member-list",
                "messages",
                "friends-page",
                "active-now",
                "dm-list",
                "profiles",
            ],
            PLACE_OPTIONS,
        ),
    ],
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Known {
    platforms: u8,
    changed: u64,
}

pub struct PlatformIndicators {
    epoch: u64,
    version: u64,
    users: HashMap<Snowflake, Known>,
    owners: Bounded<Snowflake, Snowflake>,
    recent: VecDeque<(Snowflake, String)>,
    places: u8,
    show_bots: bool,
    bots: HashSet<Snowflake>,
}

impl Default for PlatformIndicators {
    fn default() -> Self {
        Self {
            epoch: 0,
            version: 0,
            users: HashMap::new(),
            owners: Bounded::new(OWNERS_KEPT),
            recent: VecDeque::new(),
            places: (1 << PLACE_OPTIONS.len()) - 1,
            show_bots: true,
            bots: HashSet::new(),
        }
    }
}

impl PlatformIndicators {
    fn draws_on_messages(&self) -> bool {
        self.places & MESSAGES_PLACE != 0
    }

    fn learn_author(&mut self, message: &Value) {
        let author = message
            .get("author")
            .and_then(|author| Snowflake::field(author, "id"));

        if let (Some(id), Some(author)) = (Snowflake::field(message, "id"), author) {
            self.owners.insert(id, author);

            let user = &message["author"];

            self.learn_bot(user);

            if let Some(name) = user["global_name"]
                .as_str()
                .or_else(|| user["username"].as_str())
            {
                self.recent.retain(|(user, _)| *user != author);
                self.recent.push_front((author, name.to_owned()));
                self.recent.truncate(RECENT_AUTHORS);
            }
        }
    }

    fn recent_devices(&self) -> Value {
        let authors = self.recent.iter().filter_map(|(id, name)| {
            let known = self.users.get(id).filter(|_| !self.hides(*id))?;
            let devices: Vec<_> = PLATFORMS
                .iter()
                .enumerate()
                .filter_map(|(index, platform)| {
                    let code = known.platforms >> (index as u32 * STATUS_BITS) & STATUS_MASK;

                    let status = match code {
                        1 => "online",
                        2 => "idle",
                        3 => "dnd",
                        _ => return None,
                    };

                    Some(json!([platform, status]))
                })
                .collect();

            (!devices.is_empty()).then(|| json!({ "name": name, "devices": devices }))
        });

        Value::Array(authors.collect())
    }

    fn hides(&self, user: Snowflake) -> bool {
        !self.show_bots && self.bots.contains(&user)
    }

    fn learn_bot(&mut self, user: &Value) {
        if user.get("bot").and_then(Value::as_bool) == Some(true)
            && let Some(id) = Snowflake::field(user, "id")
            && self.bots.insert(id)
            && let Some(known) = self.users.get_mut(&id)
        {
            self.version += 1;
            known.changed = self.version;
        }
    }

    fn record(&mut self, user: Snowflake, platforms: u8) {
        if self
            .users
            .get(&user)
            .is_some_and(|known| known.platforms == platforms)
        {
            return;
        }

        self.version += 1;

        self.users.insert(
            user,
            Known {
                platforms,
                changed: self.version,
            },
        );
    }

    fn chose_status(&mut self, user: Snowflake, status: &str) {
        let shown = self.users.get(&user).map_or(0, |known| known.platforms);

        self.record(user, restatused(shown, status_code(status)));
    }

    fn walk(&mut self, value: &Value) {
        match value {
            Value::Object(object) => {
                self.learn_bot(value);

                match object.get("client_status") {
                    Some(status) => {
                        if let Some(user) = object.get("user") {
                            self.learn_bot(user);
                        }

                        if let Some(user) = presence_user(value) {
                            self.record(user, packed(status));
                        }
                    }

                    None => object.values().for_each(|inner| self.walk(inner)),
                }
            }

            Value::Array(items) => items.iter().for_each(|inner| self.walk(inner)),
            _ => {}
        }
    }

    fn answer(&self, epoch: u64, since: u64, asked: &[Snowflake]) -> Value {
        let full = epoch != self.epoch;

        let users: Vec<Value> = self
            .users
            .iter()
            .filter(|(_, known)| full || known.changed > since)
            .map(|(user, known)| {
                let platforms = if self.hides(*user) {
                    0
                } else {
                    known.platforms
                };

                json!([user.0, platforms])
            })
            .collect();

        let owners: Vec<Value> = asked
            .iter()
            .filter_map(|id| Some(json!([id.0, self.owners.get(id)?.0])))
            .collect();

        json!({
            "epoch": self.epoch,
            "version": self.version,
            "users": users,
            "owners": owners,
            "places": self.places,
        })
    }
}

impl Plugin for PlatformIndicators {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        let show_bots = settings.bool("show_bots");

        if show_bots != self.show_bots {
            self.show_bots = show_bots;
            self.epoch += 1;
        }

        self.places = PLACE_OPTIONS
            .iter()
            .enumerate()
            .filter(|(_, (value, _))| settings.contains(PLACES, value))
            .fold(0, |places, (index, _)| places | 1 << index);
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        PRESENCE_EVENTS.contains(&name)
            || (self.draws_on_messages() && MESSAGE_EVENTS.contains(&name))
    }

    fn on_dispatch(&mut self, _context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        if MESSAGE_EVENTS.contains(&event.name.as_str()) {
            self.learn_author(&event.data);

            return DispatchFlow::Forward;
        }

        if event.is(READY) {
            self.epoch += 1;
            self.version = 0;
            self.users.clear();
            self.recent.clear();
        }

        self.walk(&event.data);

        DispatchFlow::Forward
    }

    fn wants_command(&self, op: Opcode) -> bool {
        op == Opcode::PRESENCE_UPDATE
    }

    fn on_command(&mut self, context: HookContext<'_>, command: &mut GatewayCommand) -> SendFlow {
        let status = command.data.get("status").and_then(Value::as_str);

        if let (Some(user), Some(status)) = (context.session.user_id, status) {
            self.chose_status(user, status);
        }

        SendFlow::Forward
    }

    fn on_control(
        &mut self,
        _context: HookContext<'_>,
        name: &str,
        _input: &Value,
    ) -> Result<Value, ControlRefusal> {
        if name == platform_indicators::RECENT_DEVICES {
            let devices = self.draws_on_messages().then(|| self.recent_devices());

            return Ok(devices.unwrap_or_default());
        }

        let mut words = name.split_whitespace();

        if words.next() != Some(platform_indicators::PLATFORMS) {
            return Err(ControlRefusal::UnknownControl);
        }

        let epoch = words.next().and_then(|word| word.parse().ok()).unwrap_or(0);
        let since = words.next().and_then(|word| word.parse().ok()).unwrap_or(0);
        let asked: Vec<Snowflake> = words.filter_map(|word| word.parse().ok()).collect();

        Ok(self.answer(epoch, since, &asked))
    }

    fn wants_response(&self, head: &RequestHead) -> bool {
        self.draws_on_messages() && routes::is_message_list(head)
    }

    fn on_response(
        &mut self,
        _context: HookContext<'_>,
        _head: &RequestHead,
        response: &mut RestResponse,
    ) {
        if let Some(Value::Array(page)) = response.body.as_ref() {
            page.iter()
                .rev()
                .for_each(|message| self.learn_author(message));
        }
    }
}

fn presence_user(presence: &Value) -> Option<Snowflake> {
    Snowflake::field(presence, "user_id").or_else(|| {
        presence
            .get("user")
            .and_then(|user| Snowflake::field(user, "id"))
    })
}

fn status_code(status: &str) -> u8 {
    match status {
        "online" => 1,
        "idle" => 2,
        "dnd" => 3,
        _ => 0,
    }
}

fn restatused(platforms: u8, code: u8) -> u8 {
    let online: Vec<u32> = (0..PLATFORMS.len() as u32)
        .filter(|index| platforms >> (index * STATUS_BITS) & STATUS_MASK != 0)
        .collect();

    let shown = if online.is_empty() {
        vec![DESKTOP as u32]
    } else {
        online
    };

    shown
        .iter()
        .fold(0, |packed, index| packed | code << (index * STATUS_BITS))
}

fn packed(client_status: &Value) -> u8 {
    PLATFORMS
        .iter()
        .enumerate()
        .fold(0, |packed, (index, platform)| {
            let code = client_status
                .get(platform)
                .and_then(Value::as_str)
                .map_or(0, status_code);

            packed | code << (index as u32 * STATUS_BITS)
        })
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{configured, head};

    fn dispatch(plugin: &mut PlatformIndicators, name: &str, data: Value) {
        let session = Session::default();
        let mut event = Dispatch::new(name, None, data);

        plugin.on_dispatch(HookContext::new(&session), &mut event);
    }

    fn ask(plugin: &mut PlatformIndicators, question: &str) -> Value {
        let session = Session::default();

        plugin
            .on_control(HookContext::new(&session), question, &Value::Null)
            .unwrap()
    }

    fn users(answer: &Value) -> Vec<(u64, u64)> {
        let mut users: Vec<(u64, u64)> = answer["users"]
            .as_array()
            .unwrap()
            .iter()
            .map(|pair| (pair[0].as_u64().unwrap(), pair[1].as_u64().unwrap()))
            .collect();

        users.sort_unstable();

        users
    }

    #[test]
    fn each_platform_keeps_its_own_status() {
        assert_eq!(
            packed(&json!({ "desktop": "online", "mobile": "idle", "web": "dnd" })),
            0b11_10_01
        );
        assert_eq!(packed(&json!({ "embedded": "online" })), 0b01_00_00_00);
        assert_eq!(packed(&json!({ "desktop": "offline" })), 0);
    }

    #[test]
    fn presences_are_found_wherever_the_event_carries_them() {
        let mut plugin = PlatformIndicators::default();

        dispatch(&mut plugin, READY, json!({ "user": { "id": "1" } }));
        dispatch(
            &mut plugin,
            "READY_SUPPLEMENTAL",
            json!({ "merged_presences": {
                "friends": [{ "user_id": "10", "status": "online", "client_status": { "mobile": "online" } }],
                "guilds": [[{ "user_id": "11", "status": "dnd", "client_status": { "desktop": "dnd" } }]],
            } }),
        );
        dispatch(
            &mut plugin,
            "GUILD_MEMBER_LIST_UPDATE",
            json!({ "ops": [{ "op": "SYNC", "items": [
                { "group": { "id": "online" } },
                { "member": { "user": { "id": "12" }, "presence": {
                    "user": { "id": "12" }, "status": "idle", "client_status": { "web": "idle" },
                } } },
            ] }] }),
        );
        dispatch(
            &mut plugin,
            "PRESENCE_UPDATE",
            json!({ "user": { "id": "13" }, "status": "online",
                    "client_status": { "desktop": "online", "mobile": "online" } }),
        );

        assert_eq!(
            users(&ask(&mut plugin, "platforms 0 0")),
            [(10, 0b01_00), (11, 0b11), (12, 0b10_00_00), (13, 0b01_01)]
        );
    }

    #[test]
    fn a_known_epoch_gets_only_what_changed_since() {
        let mut plugin = PlatformIndicators::default();

        dispatch(&mut plugin, READY, json!({}));
        dispatch(
            &mut plugin,
            "PRESENCE_UPDATE",
            json!({ "user": { "id": "20" }, "client_status": { "desktop": "online" } }),
        );

        let first = ask(&mut plugin, "platforms 0 0");
        let (epoch, version) = (
            first["epoch"].as_u64().unwrap(),
            first["version"].as_u64().unwrap(),
        );

        dispatch(
            &mut plugin,
            "PRESENCE_UPDATE",
            json!({ "user": { "id": "21" }, "client_status": { "web": "online" } }),
        );
        dispatch(
            &mut plugin,
            "PRESENCE_UPDATE",
            json!({ "user": { "id": "20" }, "status": "offline", "client_status": {} }),
        );

        let later = ask(&mut plugin, &format!("platforms {epoch} {version}"));

        assert_eq!(users(&later), [(20, 0), (21, 0b01_00_00)]);
        assert_eq!(
            users(&ask(
                &mut plugin,
                &format!("platforms {epoch} {}", later["version"])
            )),
            []
        );
    }

    #[test]
    fn messages_are_answered_with_their_authors() {
        let mut plugin = PlatformIndicators::default();

        dispatch(
            &mut plugin,
            "MESSAGE_CREATE",
            json!({ "id": "500", "author": { "id": "40" }, "content": "hi" }),
        );

        let session = Session::default();
        let mut response = RestResponse {
            status: 200,
            body: Some(json!([{ "id": "501", "author": { "id": "41" } }, { "id": "502" }])),
        };

        plugin.on_response(
            HookContext::new(&session),
            &head(http::Method::GET, "/api/v9/channels/1/messages"),
            &mut response,
        );

        assert_eq!(
            ask(&mut plugin, "platforms 0 0 500 501 502 x")["owners"],
            json!([[500, 40], [501, 41]])
        );
    }

    #[test]
    fn a_loaded_page_lists_its_newest_author_first() {
        let mut plugin = PlatformIndicators::default();

        for id in ["41", "42"] {
            dispatch(
                &mut plugin,
                "PRESENCE_UPDATE",
                json!({ "user_id": id, "client_status": { "web": "online" } }),
            );
        }

        let session = Session::default();
        let mut newest_first = RestResponse {
            status: 200,
            body: Some(json!([
                { "id": "502", "author": { "id": "42", "username": "newer" } },
                { "id": "501", "author": { "id": "41", "username": "older" } },
            ])),
        };

        plugin.on_response(
            HookContext::new(&session),
            &head(http::Method::GET, "/api/v9/channels/1/messages"),
            &mut newest_first,
        );

        let listed = ask(&mut plugin, "recent-devices");

        assert_eq!(listed[0]["name"], json!("newer"));
        assert_eq!(listed[1]["name"], json!("older"));
    }

    #[test]
    fn a_new_login_keeps_who_wrote_each_message() {
        let mut plugin = PlatformIndicators::default();

        dispatch(
            &mut plugin,
            "MESSAGE_CREATE",
            json!({ "id": "500", "author": { "id": "40" } }),
        );
        dispatch(&mut plugin, READY, json!({}));

        assert_eq!(
            ask(&mut plugin, "platforms 0 0 500")["owners"],
            json!([[500, 40]])
        );
    }

    #[test]
    fn the_recent_author_list_uses_live_presences_and_clears_at_login() {
        let mut plugin = PlatformIndicators::default();

        for id in ["91", "92"] {
            dispatch(
                &mut plugin,
                "MESSAGE_CREATE",
                json!({ "id": id, "author": { "id": "41", "global_name": "Ari" } }),
            );
        }

        assert_eq!(ask(&mut plugin, "recent-devices"), json!([]));

        dispatch(
            &mut plugin,
            "PRESENCE_UPDATE",
            json!({ "user_id": "41", "client_status": { "mobile": "idle", "web": "online" } }),
        );

        assert_eq!(
            ask(&mut plugin, "recent-devices"),
            json!([{ "name": "Ari", "devices": [["mobile", "idle"], ["web", "online"]] }])
        );

        dispatch(&mut plugin, READY, json!({}));

        assert_eq!(ask(&mut plugin, "recent-devices"), json!([]));
        assert!(plugin.recent.is_empty());
    }

    #[test]
    fn each_place_has_its_own_switch() {
        let mut plugin = configured(
            PlatformIndicators::default(),
            json!({ "places": ["member-list", "friends-page", "dm-list", "profiles"] }),
        );

        assert_eq!(ask(&mut plugin, "platforms 0 0")["places"], 0b11_0101);
        assert!(!plugin.wants_dispatch("MESSAGE_CREATE"));
        assert!(plugin.wants_dispatch("PRESENCE_UPDATE"));
    }

    #[test]
    fn a_new_ready_starts_over() {
        let mut plugin = PlatformIndicators::default();

        dispatch(&mut plugin, READY, json!({}));
        dispatch(
            &mut plugin,
            "PRESENCE_UPDATE",
            json!({ "user": { "id": "30" }, "client_status": { "desktop": "idle" } }),
        );
        dispatch(&mut plugin, READY, json!({}));

        let answer = ask(&mut plugin, "platforms 1 0");

        assert_eq!(answer["epoch"], 2);
        assert_eq!(users(&answer), []);
        assert_eq!(
            plugin.on_control(HookContext::new(&Session::default()), "call", &Value::Null),
            Err(ControlRefusal::UnknownControl)
        );
    }

    #[test]
    fn the_user_s_own_status_applies_from_the_command_they_send() {
        let mut plugin = PlatformIndicators::default();
        let session = Session {
            user_id: Some(Snowflake(1)),
            ..Session::default()
        };

        dispatch(&mut plugin, READY, json!({ "user": { "id": "1" } }));
        dispatch(
            &mut plugin,
            "PRESENCE_UPDATE",
            json!({ "user": { "id": "1" }, "client_status": { "desktop": "online", "mobile": "online" } }),
        );

        let mut command = GatewayCommand {
            op: Opcode::PRESENCE_UPDATE,
            data: json!({ "status": "dnd", "since": 0, "activities": [], "afk": false }),
        };

        let flow = plugin.on_command(HookContext::new(&session), &mut command);

        assert_eq!(flow, SendFlow::Forward);
        assert_eq!(users(&ask(&mut plugin, "platforms 1 0")), [(1, 0b11_11)]);

        command.data["status"] = json!("invisible");
        plugin.on_command(HookContext::new(&session), &mut command);

        assert_eq!(users(&ask(&mut plugin, "platforms 1 0")), [(1, 0)]);

        command.data["status"] = json!("idle");
        plugin.on_command(HookContext::new(&session), &mut command);

        assert_eq!(users(&ask(&mut plugin, "platforms 1 0")), [(1, 0b10)]);
    }

    fn bot_and_person(plugin: &mut PlatformIndicators) {
        dispatch(
            plugin,
            "PRESENCE_UPDATE",
            json!({ "user": { "id": "30" }, "client_status": { "web": "online" } }),
        );
        dispatch(
            plugin,
            "PRESENCE_UPDATE",
            json!({ "user": { "id": "31" }, "client_status": { "web": "online" } }),
        );
        dispatch(
            plugin,
            "GUILD_MEMBERS_CHUNK",
            json!({ "members": [{ "user": { "id": "30", "bot": true } }] }),
        );
    }

    #[test]
    fn bots_show_icons_by_default() {
        let mut plugin = configured(PlatformIndicators::default(), json!({}));

        bot_and_person(&mut plugin);

        let answer = ask(&mut plugin, "platforms 0 0");

        assert!(users(&answer).iter().all(|(_, packed)| *packed != 0));
    }

    #[test]
    fn hidden_bots_answer_as_offline_and_switching_starts_a_new_epoch() {
        let mut plugin = configured(PlatformIndicators::default(), json!({}));

        bot_and_person(&mut plugin);

        let before = ask(&mut plugin, "platforms 0 0");

        crate::testing::reconfigure(&mut plugin, json!({ "show_bots": false }));

        let after = ask(&mut plugin, "platforms 0 0");

        assert!(after["epoch"].as_u64() > before["epoch"].as_u64());
        assert_eq!(users(&after), vec![(30, 0), (31, 0b01_00_00)]);
    }
}
