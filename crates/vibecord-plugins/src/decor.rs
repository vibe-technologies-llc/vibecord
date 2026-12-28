use std::{collections::BTreeSet, time::Duration};

use http::Method;
use serde_json::{Map, Value, json};
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, Effect, Fetch, Fetched, HookContext, Plugin, PluginMeta,
    PluginSettings, RequestFlow, RequestHead, RestRequest, RestResponse, SettingSpec, Snowflake,
    Timestamp,
};
use vibecord_surface::Surface;

use crate::{
    background::{self, Lookups, Settled},
    borrowed_images::{self, ANIMATED_PREFIX},
    bounded::Bounded,
    carriers, encoding, routes,
};

const API: &str = "https://decor.fieryflames.dev/api/users";
const IMAGES: &str = "https://ugc.decor.fieryflames.dev";
const SKU: &str = "100101099111114";
const HASH_MARK: &str = "6465636f72";
const LOOKUP_TAG: &str = "users:";
const MEMBER_LIST: &str = "GUILD_MEMBER_LIST_UPDATE";
const DECORATION: &str = "avatar_decoration_data";
const STILL_QUERY: &str = "passthrough=false";
const REMEMBERED: usize = 5_000;
const IDS_PER_FETCH: usize = 50;
const IDS_PER_EVENT: usize = IDS_PER_FETCH * 8;
const MAX_ASSET_DIGITS: usize = 64;
const FORGET_AFTER_MILLIS: i64 = 24 * 60 * 60 * 1000;
const PROFILE_WAIT: Duration = Duration::from_secs(2);

static META: PluginMeta = PluginMeta {
    id: "decor",
    name: "Decor",
    description: "Shows the avatar decorations people picked in Decor (decor.fieryflames.dev). That site is sent the ids of the people Discord shows you, to ask for theirs, and images come from ugc.decor.fieryflames.dev. Has the client's image host pass through vibecord, from the next launch.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[SettingSpec::bool(
        "nitro_first",
        "Keep a Discord decoration when someone has both.",
        false,
    )],
};

fn is_asset(asset: &str) -> bool {
    let digits = asset.strip_prefix(ANIMATED_PREFIX).unwrap_or(asset);

    (1..=MAX_ASSET_DIGITS).contains(&digits.len())
        && digits.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn made_up(asset: &str) -> String {
    let digest = borrowed_images::digest_hash(HASH_MARK, asset);

    if asset.starts_with(ANIMATED_PREFIX) {
        format!("{ANIMATED_PREFIX}{digest}")
    } else {
        digest
    }
}

fn image_url(asset: &str, still: bool) -> String {
    let asset = match asset.strip_prefix(ANIMATED_PREFIX) {
        Some(bare) if still => bare,
        _ => asset,
    };

    format!("{IMAGES}/{asset}.png")
}

fn lookup(ids: &[Snowflake]) -> Fetch {
    let ids: Vec<String> = ids.iter().map(ToString::to_string).collect();
    let listed = encoding::percent_encode(&json!(ids).to_string());

    Fetch::web(Method::GET, format!("{API}?ids={listed}"))
        .tagged(format!("{LOOKUP_TAG}{}", ids.join(",")))
}

fn decoration_request(head: &RequestHead) -> Option<&str> {
    borrowed_images::made_up_file(
        head.path.strip_prefix("/avatar-decoration-presets/")?,
        HASH_MARK,
    )
}

fn has_discord_decoration(object: &Map<String, Value>) -> bool {
    object
        .get(DECORATION)
        .is_some_and(|data| !data.is_null() && data.get("sku_id") != Some(&json!(SKU)))
}

pub struct Decor {
    cdn: String,
    nitro_first: bool,
    lookups: Lookups<Snowflake, Option<String>>,
    assets: Bounded<String, String>,
    forgotten_at: Option<Timestamp>,
    effects: Vec<Effect>,
}

impl Decor {
    pub fn new(surface: &Surface) -> Self {
        Self {
            cdn: surface.media.cdn.clone(),
            nitro_first: false,
            lookups: Lookups::new(REMEMBERED),
            assets: Bounded::new(REMEMBERED),
            forgotten_at: None,
            effects: Vec::new(),
        }
    }

    fn forget_stale(&mut self, now: Timestamp) {
        let since = *self.forgotten_at.get_or_insert(now);

        if (now.unix_millis - since.unix_millis).abs() >= FORGET_AFTER_MILLIS {
            self.lookups.clear();
            self.forgotten_at = Some(now);
        }
    }

    fn ask(&mut self, now: Timestamp, value: &mut Value) {
        self.forget_stale(now);

        let mut seen = BTreeSet::new();

        carriers::each_object(value, &mut |object, _| {
            if object.contains_key("username")
                && let Some(id) = object.get("id").and_then(Snowflake::from_json)
            {
                seen.insert(id);
            }
        });

        let mut budget = IDS_PER_EVENT;

        let wanted: Vec<Snowflake> = seen
            .into_iter()
            .filter(|id| self.lookups.ask(*id, now, &mut budget))
            .collect();

        background::queue(
            &mut self.effects,
            wanted.chunks(IDS_PER_FETCH).map(lookup).collect(),
        );
    }

    fn learn(&mut self, fetched: &[Fetched]) {
        for answer in fetched {
            let Some(ids) = answer.fetch.tag.strip_prefix(LOOKUP_TAG) else {
                continue;
            };

            for id in ids.split(',').filter_map(|id| id.parse::<Snowflake>().ok()) {
                let asset = match self.lookups.settle(&id, answer) {
                    Settled::Retry => continue,
                    Settled::Refused => None,
                    Settled::Found(listed) => listed
                        .get(id.to_string())
                        .and_then(Value::as_str)
                        .filter(|asset| is_asset(asset))
                        .map(str::to_owned),
                };

                if let Some(asset) = &asset {
                    self.assets.insert(made_up(asset), asset.clone());
                }

                self.lookups.remember(id, asset);
            }
        }
    }

    fn decoration_of(&self, id: Snowflake) -> Option<&String> {
        self.lookups.known(&id)?.as_ref()
    }

    fn apply(&self, value: &mut Value) {
        carriers::each_object(value, &mut |object, owner| {
            if self.nitro_first && has_discord_decoration(object) {
                return;
            }

            if object.contains_key("username") {
                let asset = object
                    .get("id")
                    .and_then(Snowflake::from_json)
                    .and_then(|id| self.decoration_of(id));

                if let Some(asset) = asset {
                    object.insert(
                        DECORATION.into(),
                        json!({ "asset": made_up(asset), "sku_id": SKU, "expires_at": null }),
                    );
                }
            } else if carriers::is_member(object)
                && owner.and_then(|owner| self.decoration_of(owner)).is_some()
                && let Some(server_decoration) = object.get_mut(DECORATION)
            {
                *server_decoration = Value::Null;
            }
        });
    }

    fn see(&mut self, now: Timestamp, value: &mut Value) {
        self.ask(now, value);
        self.apply(value);
    }
}

impl Plugin for Decor {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.nitro_first = settings.bool("nitro_first");
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    fn intercept_hosts(&self) -> Vec<String> {
        vec![self.cdn.clone()]
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        carriers::USER_EVENTS.contains(&name) || name == MEMBER_LIST
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        self.see(context.now, &mut event.data);

        DispatchFlow::Forward
    }

    fn wants_response(&self, head: &RequestHead) -> bool {
        routes::is_profile(head) || routes::is_message_list(head)
    }

    fn on_response(
        &mut self,
        context: HookContext<'_>,
        _head: &RequestHead,
        response: &mut RestResponse,
    ) {
        if let Some(body) = response.body.as_mut() {
            self.see(context.now, body);
        }
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        routes::is_profile(head)
            || (head.method == Method::GET
                && head.host == self.cdn
                && decoration_request(head).is_some())
    }

    fn on_request(&mut self, context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        if routes::is_profile(&request.head) {
            self.forget_stale(context.now);

            let mut budget = 1;

            return match routes::profile_user(&request.head) {
                Some(user) if self.lookups.ask(user, context.now, &mut budget) => {
                    RequestFlow::Fetch(vec![lookup(&[user]).within(PROFILE_WAIT)])
                }

                _ => RequestFlow::Forward,
            };
        }

        let still = request
            .head
            .query
            .as_deref()
            .is_some_and(|query| query.split('&').any(|pair| pair == STILL_QUERY));
        let image = decoration_request(&request.head)
            .and_then(|hash| self.assets.get(&hash.to_owned()))
            .map(|asset| image_url(asset, still));

        match image {
            Some(url) => borrowed_images::fetch_image(url),
            None => RequestFlow::Forward,
        }
    }

    fn on_request_fetched(
        &mut self,
        _context: HookContext<'_>,
        request: &mut RestRequest,
        fetched: &[Fetched],
    ) -> RequestFlow {
        if routes::is_profile(&request.head) {
            self.learn(fetched);

            return RequestFlow::Forward;
        }

        borrowed_images::answer_image(fetched)
    }

    fn on_background_fetched(
        &mut self,
        _context: HookContext<'_>,
        fetched: &[Fetched],
    ) -> Vec<Dispatch> {
        self.learn(fetched);

        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{FetchResponse, FetchTarget, Session, SyntheticResponse};

    use super::*;
    use crate::testing::{NOW, configured, context, fetches, head};

    const ASSET: &str = "a_0d90d7dd56184baeda9640115b3d2f13";

    fn answered(fetch: &Fetch, status: u16, body: Vec<u8>) -> Fetched {
        Fetched {
            fetch: fetch.clone(),
            result: Ok(FetchResponse {
                status,
                content_type: Some("image/png".into()),
                body,
            }),
        }
    }

    fn plugin(settings: Value) -> Decor {
        configured(Decor::new(&Surface::default()), settings)
    }

    fn message(plugin: &mut Decor, user: Value) -> Value {
        let session = Session::default();
        let mut event = Dispatch::new(
            "MESSAGE_CREATE",
            Some(2),
            json!({ "author": user, "member": { "roles": [], DECORATION: { "asset": "x" } } }),
        );

        plugin.on_dispatch(context(&session), &mut event);

        event.data
    }

    fn user(id: &str, decoration: Value) -> Value {
        json!({ "id": id, "username": "u", DECORATION: decoration })
    }

    fn knowing(settings: Value) -> Decor {
        let mut plugin = plugin(settings);

        message(&mut plugin, user("5", Value::Null));

        let asked = fetches(&mut plugin);
        let listed = json!({ "5": ASSET, "6": "../secret" }).to_string();

        plugin.on_background_fetched(
            context(&Session::default()),
            &[answered(&asked[0], 200, listed.into_bytes())],
        );

        plugin
    }

    #[test]
    fn people_are_asked_about_once_and_then_decorated() {
        let mut plugin = plugin(json!({}));

        let before = message(&mut plugin, user("5", Value::Null));
        let asked = fetches(&mut plugin);

        assert_eq!(before["author"], user("5", Value::Null));
        assert_eq!(
            asked[0].target,
            FetchTarget::Web {
                url: format!("{API}?ids=%5B%225%22%5D")
            }
        );

        message(&mut plugin, user("5", Value::Null));

        assert!(fetches(&mut plugin).is_empty());

        let mut plugin = knowing(json!({}));

        let shown = message(
            &mut plugin,
            user("5", json!({ "asset": "n", "sku_id": "1" })),
        );

        assert_eq!(shown["author"][DECORATION]["asset"], json!(made_up(ASSET)));
        assert_eq!(shown["author"][DECORATION]["sku_id"], json!(SKU));
        assert_eq!(shown["member"][DECORATION], Value::Null);
        assert!(fetches(&mut plugin).is_empty());

        let mut keeping = knowing(json!({ "nitro_first": true }));
        let own = user("5", json!({ "asset": "n", "sku_id": "1" }));

        assert_eq!(message(&mut keeping, own.clone())["author"], own);
    }

    #[test]
    fn only_made_up_decorations_are_answered_from_decor() {
        let mut plugin = knowing(json!({}));
        let session = Session::default();
        let mut request = RestRequest {
            head: RequestHead {
                method: Method::GET,
                host: "cdn.discordapp.com".into(),
                path: format!("/avatar-decoration-presets/{}.png", made_up(ASSET)),
                query: Some("size=96&passthrough=false".into()),
            },
            body: None,
        };

        assert!(plugin.wants_request(&request.head));

        let RequestFlow::Fetch(asked) = plugin.on_request(context(&session), &mut request) else {
            panic!("expected a fetch");
        };

        assert_eq!(
            asked[0].target,
            FetchTarget::Web {
                url: format!("{IMAGES}/0d90d7dd56184baeda9640115b3d2f13.png")
            }
        );
        assert_eq!(
            plugin.on_request_fetched(
                context(&session),
                &mut request,
                &[answered(&asked[0], 200, vec![1])]
            ),
            RequestFlow::Respond(SyntheticResponse::bytes(200, "image/png", vec![1]))
        );

        request.head.path = format!("/avatar-decoration-presets/{}.png", made_up("ff"));

        assert_eq!(
            plugin.on_request(context(&session), &mut request),
            RequestFlow::Forward
        );
        assert!(!plugin.wants_request(&head(Method::GET, "/avatar-decoration-presets/a_abc.png")));
    }

    #[test]
    fn a_profile_waits_for_its_decoration() {
        let mut plugin = plugin(json!({}));
        let session = Session::default();
        let mut request = RestRequest {
            head: head(Method::GET, "/api/v9/users/5/profile"),
            body: None,
        };

        let RequestFlow::Fetch(asked) = plugin.on_request(context(&session), &mut request) else {
            panic!("expected a lookup");
        };

        plugin.on_request_fetched(
            context(&session),
            &mut request,
            &[answered(
                &asked[0],
                200,
                json!({ "5": ASSET }).to_string().into_bytes(),
            )],
        );

        let mut response = RestResponse {
            status: 200,
            body: Some(json!({ "user": user("5", Value::Null) })),
        };

        plugin.on_response(context(&session), &request.head, &mut response);

        assert_eq!(
            response.body.unwrap()["user"][DECORATION]["asset"],
            json!(made_up(ASSET))
        );
    }

    #[test]
    fn bad_answers_are_not_shown_and_server_errors_are_asked_again() {
        let mut plugin = plugin(json!({}));
        let session = Session::default();

        message(&mut plugin, user("6", Value::Null));

        let asked = fetches(&mut plugin);

        plugin.on_background_fetched(context(&session), &[answered(&asked[0], 500, Vec::new())]);
        message(&mut plugin, user("6", Value::Null));

        let again = fetches(&mut plugin);

        assert_eq!(again.len(), 1);

        plugin.on_background_fetched(
            context(&session),
            &[answered(&again[0], 200, br#"{"6":"../x"}"#.to_vec())],
        );

        assert_eq!(
            message(&mut plugin, user("6", Value::Null))["author"],
            user("6", Value::Null)
        );

        plugin.forget_stale(Timestamp::from_unix_millis(
            NOW.unix_millis + FORGET_AFTER_MILLIS,
        ));
        message(&mut plugin, user("6", Value::Null));

        assert_eq!(fetches(&mut plugin).len(), 1);
    }
}
