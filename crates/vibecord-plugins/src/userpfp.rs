use std::collections::HashMap;

use http::Method;
use serde::Deserialize;
use serde_json::{Map, Value};
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, Effect, Fetched, HookContext, Plugin, PluginMeta, PluginSettings,
    RequestFlow, RequestHead, RestRequest, RestResponse, SettingSpec, Snowflake, Timestamp,
};
use vibecord_surface::Surface;

use crate::{
    background,
    borrowed_images::{self, ANIMATED_PREFIX, Listing},
    carriers, routes,
};

const DEFAULT_DATABASE: &str = "https://userpfp.github.io/UserPFP/source/data.json";
const DATABASE_TAG: &str = "database";
const HASH_MARK: &str = "75706670";
const MAX_ENTRIES: usize = 100_000;
const MEMBER_LIST: &str = "GUILD_MEMBER_LIST_UPDATE";

static META: PluginMeta = PluginMeta {
    id: "userpfp",
    name: "UserPFP",
    description: "Shows the avatars people submitted to UserPFP (userpfp.github.io), animated ones included, without Nitro. That site learns you downloaded its list, at each launch and daily after; the images come from raw.githubusercontent.com or wherever the list points, which learns whose avatar you load. Has the client's image host pass through vibecord, from the next launch.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec::bool(
            "nitro_first",
            "Keep a Nitro animated avatar when someone has both.",
            true,
        ),
        SettingSpec::bool(
            "server_avatars",
            "Show it in place of a server avatar too.",
            true,
        ),
        SettingSpec::text(
            "database_url",
            "Where the list of UserPFP avatars is downloaded from.",
            DEFAULT_DATABASE,
        ),
    ],
};

struct Avatar {
    hash: String,
    image: String,
}

impl Avatar {
    fn new(image: String) -> Self {
        let digest = borrowed_images::digest_hash(HASH_MARK, &image);
        let path = image.split_once('?').map_or(&*image, |(path, _)| path);

        let hash = if path.to_ascii_lowercase().ends_with(".gif") {
            format!("{ANIMATED_PREFIX}{digest}")
        } else {
            digest
        };

        Self { hash, image }
    }
}

#[derive(Deserialize)]
struct RawDatabase {
    avatars: HashMap<String, Value>,
}

type Avatars = HashMap<Snowflake, Avatar>;

fn parse(bytes: &[u8]) -> Option<Avatars> {
    let raw: RawDatabase = serde_json::from_slice(bytes).ok()?;

    Some(
        raw.avatars
            .into_iter()
            .filter_map(|(id, image)| {
                let Value::String(image) = image else {
                    return None;
                };

                Some((id.parse().ok()?, image))
            })
            .filter(|(_, image)| borrowed_images::is_listable_url(image))
            .take(MAX_ENTRIES)
            .map(|(id, image)| (id, Avatar::new(image)))
            .collect(),
    )
}

fn avatar_request(head: &RequestHead) -> Option<(Snowflake, &str)> {
    let rest = head.path.strip_prefix("/avatars/")?;
    let (user, file) = rest.split_once('/')?;
    let hash = borrowed_images::made_up_file(file, HASH_MARK)?;

    Some((user.parse().ok()?, hash))
}

fn is_nitro_animated(object: &Map<String, Value>) -> bool {
    object
        .get("avatar")
        .and_then(Value::as_str)
        .and_then(|hash| hash.strip_prefix(ANIMATED_PREFIX))
        .is_some_and(|hash| !hash.starts_with(HASH_MARK))
}

pub struct UserPfp {
    cdn: String,
    nitro_first: bool,
    server_avatars: bool,
    database: Listing<Avatars>,
    effects: Vec<Effect>,
}

impl UserPfp {
    pub fn new(surface: &Surface) -> Self {
        Self {
            cdn: surface.media.cdn.clone(),
            nitro_first: true,
            server_avatars: true,
            database: Listing::new(DATABASE_TAG, DEFAULT_DATABASE),
            effects: Vec::new(),
        }
    }

    fn load(&mut self, now: Timestamp) {
        if let Some(fetch) = self.database.due(now) {
            background::queue(&mut self.effects, vec![fetch]);
        }
    }

    fn apply(&self, value: &mut Value) {
        let Some(avatars) = self.database.entries() else {
            return;
        };

        carriers::each_object(value, &mut |object, owner| {
            if object.contains_key("username") {
                let avatar = Snowflake::from_json(object.get("id").unwrap_or(&Value::Null))
                    .and_then(|id| avatars.get(&id));

                if let Some(avatar) = avatar
                    && !(self.nitro_first && is_nitro_animated(object))
                {
                    object.insert("avatar".into(), Value::String(avatar.hash.clone()));
                }
            } else if self.server_avatars
                && carriers::is_member(object)
                && owner.is_some_and(|owner| avatars.contains_key(&owner))
                && !(self.nitro_first && is_nitro_animated(object))
                && let Some(server_avatar) = object.get_mut("avatar")
            {
                *server_avatar = Value::Null;
            }
        });
    }
}

impl Plugin for UserPfp {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.database.point_at(settings.address("database_url"));
        self.nitro_first = settings.bool("nitro_first");
        self.server_avatars = settings.bool("server_avatars");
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
        self.load(context.now);
        self.apply(&mut event.data);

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
        self.load(context.now);

        if let Some(body) = response.body.as_mut() {
            self.apply(body);
        }
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        head.method == Method::GET && head.host == self.cdn && avatar_request(head).is_some()
    }

    fn on_request(&mut self, _context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        let image = avatar_request(&request.head).and_then(|(user, hash)| {
            self.database
                .entries()?
                .get(&user)
                .filter(|avatar| avatar.hash == hash)
                .map(|avatar| avatar.image.clone())
        });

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
    use serde_json::json;
    use vibecord_plugin_api::{FetchResponse, FetchTarget, Session, SyntheticResponse};

    use super::*;
    use crate::testing::{configured, context, fetches, head};

    const IMAGE: &str = "https://raw.githubusercontent.com/UserPFP/img/main/Avatars/5/5.gif";

    fn answered(fetch: &vibecord_plugin_api::Fetch, body: Vec<u8>) -> Fetched {
        Fetched {
            fetch: fetch.clone(),
            result: Ok(FetchResponse {
                status: 200,
                content_type: Some("image/gif".into()),
                body,
            }),
        }
    }

    fn loaded(settings: Value) -> UserPfp {
        let mut plugin = configured(UserPfp::new(&Surface::default()), settings);
        let session = Session::default();
        let mut ready = Dispatch::new("READY", Some(1), json!({}));

        plugin.on_dispatch(context(&session), &mut ready);

        let fetches = fetches(&mut plugin);
        let listing = json!({ "avatars": {
            "5": IMAGE,
            "6": "http://insecure.example/6.png",
            "7": 12,
            "bad": IMAGE,
            "9": "https://shiggy.thororen.com/9.webp",
        } });

        plugin.on_background_fetched(
            context(&session),
            &[answered(&fetches[0], listing.to_string().into_bytes())],
        );

        plugin
    }

    fn message(plugin: &mut UserPfp, author: Value, member: Value) -> Value {
        let session = Session::default();
        let mut event = Dispatch::new(
            "MESSAGE_CREATE",
            Some(2),
            json!({ "author": author, "member": member }),
        );

        plugin.on_dispatch(context(&session), &mut event);

        event.data
    }

    fn user(id: &str, avatar: Value) -> Value {
        json!({ "id": id, "username": "u", "avatar": avatar })
    }

    #[test]
    fn listed_people_get_a_made_up_avatar_that_the_cdn_answers() {
        let mut plugin = loaded(json!({}));
        let session = Session::default();

        let shown = message(
            &mut plugin,
            user("5", json!("abc")),
            json!({ "roles": [], "avatar": "def" }),
        );
        let hash = shown["author"]["avatar"].as_str().unwrap().to_owned();

        assert!(hash.starts_with("a_75706670"));
        assert_eq!(hash.len(), 34);
        assert_eq!(shown["member"]["avatar"], Value::Null);

        let mut request = RestRequest {
            head: RequestHead {
                method: Method::GET,
                host: "cdn.discordapp.com".into(),
                path: format!("/avatars/5/{hash}.webp"),
                query: Some("size=128".into()),
            },
            body: None,
        };

        assert!(plugin.wants_request(&request.head));

        let RequestFlow::Fetch(fetches) = plugin.on_request(context(&session), &mut request) else {
            panic!("expected a fetch");
        };

        assert_eq!(fetches[0].target, FetchTarget::Web { url: IMAGE.into() });
        assert_eq!(
            plugin.on_request_fetched(
                context(&session),
                &mut request,
                &[answered(&fetches[0], vec![1, 2])]
            ),
            RequestFlow::Respond(SyntheticResponse::bytes(200, "image/gif", vec![1, 2]))
        );

        request.head.path = format!("/avatars/8/{hash}.png");

        assert_eq!(
            plugin.on_request(context(&session), &mut request),
            RequestFlow::Forward
        );
        assert!(!plugin.wants_request(&head(Method::GET, "/avatars/5/abc.png")));
    }

    #[test]
    fn others_and_nitro_avatars_stay() {
        let mut plugin = loaded(json!({}));

        let insecure = message(&mut plugin, user("6", json!("abc")), json!({ "roles": [] }));
        let nitro = message(
            &mut plugin,
            user("5", json!("a_abc")),
            json!({ "roles": [], "avatar": "a_def" }),
        );
        let still = message(&mut plugin, user("9", Value::Null), json!({ "roles": [] }));

        assert_eq!(insecure["author"], user("6", json!("abc")));
        assert_eq!(nitro["author"], user("5", json!("a_abc")));
        assert_eq!(nitro["member"]["avatar"], json!("a_def"));
        assert!(
            still["author"]["avatar"]
                .as_str()
                .unwrap()
                .starts_with(HASH_MARK)
        );

        let mut forced = loaded(json!({ "nitro_first": false, "server_avatars": false }));

        let shown = message(
            &mut forced,
            user("5", json!("a_abc")),
            json!({ "roles": [], "avatar": "def" }),
        );

        assert!(
            shown["author"]["avatar"]
                .as_str()
                .unwrap()
                .starts_with("a_75706670")
        );
        assert_eq!(shown["member"]["avatar"], json!("def"));
    }

    #[test]
    fn a_broken_list_changes_nothing() {
        let mut plugin = loaded(json!({}));

        assert!(parse(b"[1]").is_none());
        assert!(parse(b"nope").is_none());

        plugin
            .database
            .point_at("https://elsewhere.example/data.json");

        assert_eq!(
            message(&mut plugin, user("5", json!("abc")), json!(null))["author"],
            user("5", json!("abc"))
        );
    }
}
