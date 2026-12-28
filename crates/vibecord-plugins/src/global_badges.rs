use std::collections::HashMap;

use http::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, Effect, Fetched, HookContext, Plugin, PluginMeta, PluginSettings,
    RequestFlow, RequestHead, RestRequest, RestResponse, SettingSpec, Snowflake, Timestamp,
};
use vibecord_surface::Surface;

use crate::{
    background,
    borrowed_images::{self, Listing},
    routes,
};

const DEFAULT_DATABASE: &str = "https://badges.equicord.org/users";
const DATABASE_TAG: &str = "database";
const HASH_MARK: &str = "676261646765";
const MODS: &str = "mods";
const MAX_USERS: usize = 100_000;
const MAX_LISTED_PER_USER: usize = 64;
const MAX_ADDED: usize = 8;
const MAX_TOOLTIP_CHARS: usize = 128;

const MOD_NAMES: &[(&str, &str)] = &[
    ("vencord", "Vencord"),
    ("equicord", "Equicord"),
    ("badgevault", "BadgeVault"),
    ("nekocord", "Nekocord"),
    ("reviewdb", "ReviewDB"),
    ("aero", "Aero"),
    ("aliucord", "Aliucord"),
    ("raincord", "Raincord"),
    ("velocity", "Velocity"),
    ("enmity", "Enmity"),
    ("paicord", "Paicord"),
    ("bunny", "Bunny"),
    ("goosemod", "GooseMod"),
    ("replugged", "Replugged"),
    ("betterdiscord", "BetterDiscord"),
    ("vendroidenhanced", "Vendroid Enhanced"),
    ("revenge", "Revenge"),
    ("record", "ReCord"),
];

static META: PluginMeta = PluginMeta {
    id: "global-badges",
    name: "Global Badges",
    description: "Adds the badges other client mods give people to their profiles. The list is downloaded from badges.equicord.org at each launch and daily after; icons come from the hosts it names (badges.vencord.dev, gb.obamabot.me and others), which learn which icons you load. Has the client's image host pass through vibecord, from the next launch.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec::list(
            MODS,
            "Whose badges to show.",
            &[
                "vencord",
                "equicord",
                "badgevault",
                "nekocord",
                "reviewdb",
                "aero",
                "aliucord",
                "raincord",
                "velocity",
                "enmity",
                "paicord",
                "bunny",
                "goosemod",
                "replugged",
                "betterdiscord",
                "vendroidenhanced",
                "revenge",
                "record",
            ],
            MOD_NAMES,
        ),
        SettingSpec::text(
            "database_url",
            "Where the list of badges is downloaded from.",
            DEFAULT_DATABASE,
        ),
    ],
};

struct Badge {
    client: &'static str,
    name: &'static str,
    tooltip: Option<String>,
    icon: String,
}

#[derive(Default)]
struct Badges {
    users: HashMap<Snowflake, Vec<Badge>>,
    icons: HashMap<String, String>,
}

#[derive(Deserialize)]
struct RawDatabase {
    users: HashMap<String, Vec<Value>>,
}

fn is_raster(url: &str) -> bool {
    let path = url.split_once('?').map_or(url, |(path, _)| path);

    !path.to_ascii_lowercase().ends_with(".svg")
}

fn badge(raw: &Value) -> Option<(Badge, &str)> {
    let client = raw.get("mod").and_then(Value::as_str)?;
    let (client, name) = MOD_NAMES.iter().find(|(known, _)| *known == client)?;
    let url = raw
        .get("badge")
        .and_then(Value::as_str)
        .filter(|url| borrowed_images::is_listable_url(url) && is_raster(url))?;
    let tooltip = raw
        .get("tooltip")
        .and_then(Value::as_str)
        .filter(|tooltip| !tooltip.is_empty())
        .map(|tooltip| tooltip.chars().take(MAX_TOOLTIP_CHARS).collect());

    let badge = Badge {
        client,
        name,
        tooltip,
        icon: borrowed_images::digest_hash(HASH_MARK, url),
    };

    Some((badge, url))
}

fn parse(bytes: &[u8]) -> Option<Badges> {
    let raw: RawDatabase = serde_json::from_slice(bytes).ok()?;
    let mut badges = Badges::default();

    let users = raw
        .users
        .iter()
        .filter_map(|(id, listed)| Some((id.parse().ok()?, listed)))
        .take(MAX_USERS);

    for (user, listed) in users {
        let mut kept = Vec::new();

        for (badge, url) in listed.iter().filter_map(badge).take(MAX_LISTED_PER_USER) {
            badges
                .icons
                .entry(badge.icon.clone())
                .or_insert_with(|| url.to_owned());
            kept.push(badge);
        }

        badges.users.insert(user, kept);
    }

    Some(badges)
}

fn icon_request(head: &RequestHead) -> Option<&str> {
    borrowed_images::made_up_file(head.path.strip_prefix("/badge-icons/")?, HASH_MARK)
}

pub struct GlobalBadges {
    cdn: String,
    mods: Vec<String>,
    database: Listing<Badges>,
    effects: Vec<Effect>,
}

impl GlobalBadges {
    pub fn new(surface: &Surface) -> Self {
        Self {
            cdn: surface.media.cdn.clone(),
            mods: MOD_NAMES.iter().map(|(id, _)| (*id).to_owned()).collect(),
            database: Listing::new(DATABASE_TAG, DEFAULT_DATABASE),
            effects: Vec::new(),
        }
    }

    fn load(&mut self, now: Timestamp) {
        if let Some(fetch) = self.database.due(now) {
            background::queue(&mut self.effects, vec![fetch]);
        }
    }

    fn additions(&self, user: Snowflake, present: &[Value]) -> Vec<Value> {
        self.database
            .entries()
            .and_then(|badges| badges.users.get(&user))
            .into_iter()
            .flatten()
            .filter(|badge| self.mods.iter().any(|chosen| chosen == badge.client))
            .map(|badge| {
                let id = format!("vibecord-{}-{}", badge.client, badge.icon);
                let description = badge.tooltip.as_deref().unwrap_or(badge.name);

                (id, description, &badge.icon)
            })
            .filter(|(id, _, _)| {
                !present
                    .iter()
                    .any(|shown| shown.get("id").and_then(Value::as_str) == Some(id))
            })
            .take(MAX_ADDED)
            .map(|(id, description, icon)| {
                json!({ "id": id, "description": description, "icon": icon })
            })
            .collect()
    }
}

impl Plugin for GlobalBadges {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.database.point_at(settings.address("database_url"));
        self.mods = settings.list(MODS).to_vec();
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    fn intercept_hosts(&self) -> Vec<String> {
        vec![self.cdn.clone()]
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        name == "READY"
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, _event: &mut Dispatch) -> DispatchFlow {
        self.load(context.now);

        DispatchFlow::Forward
    }

    fn wants_response(&self, head: &RequestHead) -> bool {
        routes::is_profile(head)
    }

    fn on_response(
        &mut self,
        context: HookContext<'_>,
        _head: &RequestHead,
        response: &mut RestResponse,
    ) {
        self.load(context.now);

        let Some(body) = response.body.as_mut().and_then(Value::as_object_mut) else {
            return;
        };
        let Some(user) = body
            .get("user")
            .and_then(|user| Snowflake::field(user, "id"))
        else {
            return;
        };

        let present = match body.get("badges") {
            Some(Value::Array(present)) => present.as_slice(),
            Some(Value::Null) | None => &[],
            Some(_) => return,
        };
        let additions = self.additions(user, present);

        if additions.is_empty() {
            return;
        }

        let badges = body.entry("badges").or_insert_with(|| json!([]));

        if badges.is_null() {
            *badges = json!([]);
        }

        if let Some(badges) = badges.as_array_mut() {
            badges.extend(additions);
        }
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        head.method == Method::GET && head.host == self.cdn && icon_request(head).is_some()
    }

    fn on_request(&mut self, _context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        let image = icon_request(&request.head)
            .and_then(|icon| self.database.entries()?.icons.get(icon).cloned());

        match image {
            Some(url) => borrowed_images::fetch_image(url),
            None => RequestFlow::Forward,
        }
    }

    fn on_request_fetched(
        &mut self,
        _context: HookContext<'_>,
        _request: &mut RestRequest,
        fetched: &[Fetched],
    ) -> RequestFlow {
        borrowed_images::answer_image(fetched)
    }

    fn on_background_fetched(
        &mut self,
        context: HookContext<'_>,
        fetched: &[Fetched],
    ) -> Vec<Dispatch> {
        self.database.settle(context.now, fetched, parse);

        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{Fetch, FetchResponse, FetchTarget, Session, SyntheticResponse};

    use super::*;
    use crate::testing::{configured, context, fetches, head};

    const ICON: &str = "https://badges.vencord.dev/badges/5/donor.png";

    fn answered(fetch: &Fetch, content_type: &str, body: Vec<u8>) -> Fetched {
        Fetched {
            fetch: fetch.clone(),
            result: Ok(FetchResponse {
                status: 200,
                content_type: Some(content_type.into()),
                body,
            }),
        }
    }

    fn loaded(settings: Value) -> GlobalBadges {
        let mut plugin = configured(GlobalBadges::new(&Surface::default()), settings);
        let session = Session::default();
        let mut ready = Dispatch::new("READY", Some(1), json!({}));

        plugin.on_dispatch(context(&session), &mut ready);

        let fetches = fetches(&mut plugin);
        let mut many: Vec<Value> = (0..12)
            .map(|index| json!({ "mod": "aliucord", "badge": format!("https://a.example/{index}.png") }))
            .collect();

        many.push(json!({ "mod": "vencord", "badge": "http://a.example/x.png" }));

        let listing = json!({ "status": 200, "users": {
            "5": [
                { "mod": "vencord", "badge": ICON, "tooltip": "Vencord Donor" },
                { "mod": "equicord", "badge": "https://a.example/vector.svg?v=1" },
                { "mod": "unheard-of", "badge": ICON },
                { "mod": "replugged" },
                7,
            ],
            "6": many,
            "bad": [],
        } });

        plugin.on_background_fetched(
            context(&session),
            &[answered(
                &fetches[0],
                "application/json",
                listing.to_string().into_bytes(),
            )],
        );

        plugin
    }

    fn profile(plugin: &mut GlobalBadges, body: Value) -> Value {
        let session = Session::default();
        let mut response = RestResponse {
            status: 200,
            body: Some(body),
        };

        plugin.on_response(
            context(&session),
            &head(Method::GET, "/api/v9/users/5/profile"),
            &mut response,
        );

        response.body.unwrap()
    }

    #[test]
    fn badges_follow_discords_and_their_icons_are_answered() {
        let mut plugin = loaded(json!({}));
        let session = Session::default();
        let own = json!({ "id": "staff", "description": "Staff", "icon": "abc" });

        let shown = profile(
            &mut plugin,
            json!({ "user": { "id": "5" }, "badges": [own] }),
        );
        let badges = shown["badges"].as_array().unwrap();

        assert_eq!(badges.len(), 2);
        assert_eq!(badges[0], own);
        assert_eq!(badges[1]["description"], json!("Vencord Donor"));
        assert_eq!(profile(&mut plugin, shown.clone()), shown);

        let icon = badges[1]["icon"].as_str().unwrap();
        let mut request = RestRequest {
            head: RequestHead {
                method: Method::GET,
                host: "cdn.discordapp.com".into(),
                path: format!("/badge-icons/{icon}.png"),
                query: None,
            },
            body: None,
        };

        assert!(plugin.wants_request(&request.head));

        let RequestFlow::Fetch(fetches) = plugin.on_request(context(&session), &mut request) else {
            panic!("expected a fetch");
        };

        assert_eq!(fetches[0].target, FetchTarget::Web { url: ICON.into() });
        assert_eq!(
            plugin.on_request_fetched(
                context(&session),
                &mut request,
                &[answered(&fetches[0], "image/png", vec![1])]
            ),
            RequestFlow::Respond(SyntheticResponse::bytes(200, "image/png", vec![1]))
        );

        request.head.path = format!("/badge-icons/{HASH_MARK}00000000000000000000.png");

        assert_eq!(
            plugin.on_request(context(&session), &mut request),
            RequestFlow::Forward
        );
        assert!(!plugin.wants_request(&head(Method::GET, "/badge-icons/abc.png")));
    }

    #[test]
    fn at_most_eight_are_added_from_the_chosen_mods() {
        let mut plugin = loaded(json!({}));
        let mut only_vencord = loaded(json!({ "mods": ["vencord"] }));

        let many = profile(&mut plugin, json!({ "user": { "id": "6" } }));
        let none = profile(&mut only_vencord, json!({ "user": { "id": "6" } }));

        assert_eq!(many["badges"].as_array().unwrap().len(), MAX_ADDED);
        assert_eq!(many["badges"][0]["description"], json!("Aliucord"));
        assert_eq!(none.get("badges"), None);
    }

    #[test]
    fn unlisted_people_and_odd_shapes_are_left_alone() {
        let mut plugin = loaded(json!({}));

        for body in [
            json!({ "user": { "id": "8" }, "badges": [] }),
            json!({ "user": { "id": "5" }, "badges": "odd" }),
            json!({ "badges": [] }),
            json!([1]),
        ] {
            assert_eq!(profile(&mut plugin, body.clone()), body);
        }

        assert!(parse(b"{}").is_none());
    }
}
