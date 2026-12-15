use std::{borrow::Cow, collections::HashMap};

use http::Method;
use serde::Deserialize;
use serde_json::Value;
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, Effect, Fetch, Fetched, HookContext, Plugin, PluginMeta,
    PluginSettings, RequestFlow, RequestHead, RestRequest, RestResponse, SettingKind, SettingSpec,
    Snowflake, SyntheticResponse, Timestamp,
};
use vibecord_surface::Surface;

use crate::{background, routes};

const DEFAULT_DATABASE: &str = "https://usrbg.is-hardly.online/users";
const DATABASE_TAG: &str = "database";
const IMAGE_TAG: &str = "image";
const HASH_MARK: &str = "7573726267";
const HASH_LENGTH: usize = 32;
const MAX_ETAG_DIGITS: usize = HASH_LENGTH - HASH_MARK.len();
const FALLBACK_TYPE: &str = "image/png";

static META: PluginMeta = PluginMeta {
    id: "usrbg",
    name: "USRBG",
    description: "Shows the profile banners people set through USRBG (usrbg.is-hardly.online), so anyone can have one without Nitro. The list of banners is downloaded from that site at each launch and banner images come from it. Has the client's image host pass through vibecord, from the next launch.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec {
            key: "nitro_first",
            description: "Keep a Nitro banner when someone has both.",
            kind: SettingKind::Bool { default: true },
        },
        SettingSpec {
            key: "database_url",
            description: "Where the list of USRBG banners is downloaded from.",
            kind: SettingKind::Text {
                default: DEFAULT_DATABASE,
            },
        },
    ],
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Etag {
    value: u64,
    digits: u8,
}

impl Etag {
    fn parse(text: &str) -> Option<Self> {
        let digits = u8::try_from(text.len())
            .ok()
            .filter(|digits| (1..=MAX_ETAG_DIGITS).contains(&usize::from(*digits)))?;

        Some(Self {
            value: u64::from_str_radix(text, 16).ok()?,
            digits,
        })
    }

    fn text(self) -> String {
        format!("{:0width$x}", self.value, width = usize::from(self.digits))
    }

    fn banner_hash(self) -> String {
        format!(
            "{HASH_MARK}{:0width$x}",
            self.value,
            width = MAX_ETAG_DIGITS
        )
    }
}

#[derive(Debug)]
struct Database {
    images: String,
    users: HashMap<Snowflake, Etag>,
}

#[derive(Deserialize)]
struct RawDatabase<'a> {
    #[serde(borrow)]
    endpoint: Cow<'a, str>,
    #[serde(borrow)]
    bucket: Cow<'a, str>,
    #[serde(borrow)]
    prefix: Cow<'a, str>,
    #[serde(borrow)]
    users: HashMap<Cow<'a, str>, Cow<'a, str>>,
}

impl Database {
    fn parse(bytes: &[u8]) -> Option<Self> {
        let raw: RawDatabase<'_> = serde_json::from_slice(bytes).ok()?;
        let users = raw
            .users
            .iter()
            .filter_map(|(id, etag)| Some((id.parse().ok()?, Etag::parse(etag)?)))
            .collect();

        Some(Self {
            images: format!(
                "{}/{}/{}",
                raw.endpoint.trim_end_matches('/'),
                raw.bucket,
                raw.prefix
            ),
            users,
        })
    }

    fn image(&self, user: Snowflake, etag: Etag) -> String {
        format!("{}{user}?{}", self.images, etag.text())
    }
}

fn banner_request(head: &RequestHead) -> Option<(Snowflake, &str)> {
    let rest = head.path.strip_prefix("/banners/")?;
    let (user, file) = rest.split_once('/')?;
    let hash = file.split_once('.').map_or(file, |(hash, _)| hash);

    (hash.len() == HASH_LENGTH && hash.starts_with(HASH_MARK))
        .then(|| Some((user.parse().ok()?, hash)))
        .flatten()
}

pub struct Usrbg {
    cdn: String,
    database_url: String,
    nitro_first: bool,
    database: Option<Database>,
    loading_since: Option<Timestamp>,
    effects: Vec<Effect>,
}

impl Usrbg {
    pub fn new(surface: &Surface) -> Self {
        Self {
            cdn: surface.media.cdn.clone(),
            database_url: DEFAULT_DATABASE.to_owned(),
            nitro_first: true,
            database: None,
            loading_since: None,
            effects: Vec::new(),
        }
    }

    fn load(&mut self, now: Timestamp) {
        let loading = self
            .loading_since
            .is_some_and(|since| background::in_flight(since, now));

        if self.database.is_some() || loading {
            return;
        }

        self.loading_since = Some(now);
        background::queue(
            &mut self.effects,
            vec![Fetch::web(Method::GET, self.database_url.clone()).tagged(DATABASE_TAG)],
        );
    }

    fn banner_for(&self, user: &Value) -> Option<String> {
        let id = Snowflake::field(user, "id")?;
        let etag = *self.database.as_ref()?.users.get(&id)?;
        let has_own = user.get("banner").and_then(Value::as_str).is_some();

        (!has_own || !self.nitro_first).then(|| etag.banner_hash())
    }
}

impl Plugin for Usrbg {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        let database_url = settings.text("database_url").trim().to_owned();

        if database_url != self.database_url {
            self.database = None;
            self.loading_since = None;
        }

        self.database_url = database_url;
        self.nitro_first = settings.bool("nitro_first");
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

        let Some(body) = response.body.as_mut() else {
            return;
        };
        let Some(hash) = body.get("user").and_then(|user| self.banner_for(user)) else {
            return;
        };

        if let Some(user) = body.get_mut("user").and_then(Value::as_object_mut) {
            user.insert("banner".into(), Value::String(hash.clone()));
        }

        if let Some(profile) = body.get_mut("user_profile").and_then(Value::as_object_mut) {
            profile.insert("banner".into(), Value::String(hash));
        }
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        head.method == Method::GET && head.host == self.cdn && banner_request(head).is_some()
    }

    fn on_request(&mut self, _context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        let image = banner_request(&request.head).and_then(|(user, hash)| {
            let database = self.database.as_ref()?;
            let etag = *database.users.get(&user)?;

            (etag.banner_hash() == hash).then(|| database.image(user, etag))
        });

        match image {
            Some(url) => RequestFlow::Fetch(vec![Fetch::web(Method::GET, url).tagged(IMAGE_TAG)]),
            None => RequestFlow::Forward,
        }
    }

    fn on_request_fetched(
        &mut self,
        _context: HookContext<'_>,
        _request: &mut RestRequest,
        fetched: &[Fetched],
    ) -> RequestFlow {
        let image = Fetched::tagged(fetched, IMAGE_TAG)
            .and_then(Fetched::response)
            .filter(|response| response.is_success() && !response.body.is_empty());

        match image {
            Some(image) => RequestFlow::Respond(SyntheticResponse::bytes(
                200,
                image.content_type.as_deref().unwrap_or(FALLBACK_TYPE),
                image.body.clone(),
            )),
            None => RequestFlow::Forward,
        }
    }

    fn on_background_fetched(
        &mut self,
        _context: HookContext<'_>,
        fetched: &[Fetched],
    ) -> Vec<Dispatch> {
        if let Some(answer) = Fetched::tagged(fetched, DATABASE_TAG) {
            self.loading_since = None;
            self.database = answer
                .response()
                .filter(|response| response.is_success())
                .and_then(|response| Database::parse(&response.body));
        }

        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::{FetchResponse, FetchTarget, Session};

    use super::*;
    use crate::testing::{NOW, configured, context, head};

    const BANNER: &str = "75737262670000000000000000000a12";

    fn plugin(settings: Value) -> Usrbg {
        configured(Usrbg::new(&Surface::default()), settings)
    }

    fn loaded(settings: Value) -> Usrbg {
        let mut plugin = plugin(settings);
        let session = Session::default();
        let mut ready = Dispatch::new("READY", Some(1), json!({}));

        plugin.on_dispatch(context(&session), &mut ready);

        let fetches: Vec<Fetch> = plugin
            .take_effects()
            .into_iter()
            .flat_map(|effect| match effect {
                Effect::Fetch(fetches) => fetches,
                Effect::Notify(_) | Effect::Save(_) | Effect::Gateway(_) | Effect::Timer { .. } => {
                    Vec::new()
                }
            })
            .collect();

        assert_eq!(
            fetches[0].target,
            FetchTarget::Web {
                url: DEFAULT_DATABASE.into()
            }
        );

        plugin.on_background_fetched(
            context(&session),
            &[answered(
                &fetches[0],
                "application/json",
                json!({
                    "endpoint": "https://usrbg.is-hardly.online/",
                    "bucket": "usrbg",
                    "prefix": "v2/",
                    "users": { "5": "0a12", "6": "ff", "bad": "1", "7": "not hex" },
                })
                .to_string()
                .into_bytes(),
            )],
        );

        plugin
    }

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

    fn profile(plugin: &mut Usrbg, user: Value) -> Value {
        let session = Session::default();
        let mut response = RestResponse {
            status: 200,
            body: Some(json!({ "user": user, "user_profile": { "bio": "hi" } })),
        };

        plugin.on_response(
            context(&session),
            &head(Method::GET, "/api/v9/users/5/profile"),
            &mut response,
        );

        response.body.unwrap()
    }

    fn cdn(path: &str) -> RestRequest {
        RestRequest {
            head: RequestHead {
                method: Method::GET,
                host: "cdn.discordapp.com".into(),
                path: path.into(),
                query: Some("size=600".into()),
            },
            body: None,
        }
    }

    #[test]
    fn banners_are_set_where_usrbg_has_one() {
        let mut plugin = loaded(json!({}));

        let plain = profile(&mut plugin, json!({ "id": "5", "banner": null }));
        let nitro = profile(&mut plugin, json!({ "id": "5", "banner": "abc" }));
        let other = profile(&mut plugin, json!({ "id": "8", "banner": null }));

        assert_eq!(plain["user"]["banner"], json!(BANNER));
        assert_eq!(plain["user_profile"]["banner"], json!(BANNER));
        assert_eq!(nitro["user"]["banner"], json!("abc"));
        assert_eq!(other["user"]["banner"], Value::Null);

        let mut usrbg_first = loaded(json!({ "nitro_first": false }));

        assert_eq!(
            profile(&mut usrbg_first, json!({ "id": "5", "banner": "abc" }))["user"]["banner"],
            json!(BANNER)
        );
    }

    #[test]
    fn the_cdn_answers_usrbg_banners_with_its_image() {
        let mut plugin = loaded(json!({}));
        let session = Session::default();
        let mut request = cdn(&format!("/banners/5/{BANNER}.png"));

        assert_eq!(plugin.intercept_hosts(), vec!["cdn.discordapp.com"]);
        assert!(plugin.wants_request(&request.head));
        assert!(!plugin.wants_request(&cdn("/banners/5/abc.png").head));
        assert!(!plugin.wants_request(&cdn(&format!("/avatars/5/{BANNER}.png")).head));

        let RequestFlow::Fetch(fetches) = plugin.on_request(context(&session), &mut request) else {
            panic!("expected a fetch");
        };

        assert_eq!(
            fetches[0].target,
            FetchTarget::Web {
                url: "https://usrbg.is-hardly.online/usrbg/v2/5?0a12".into()
            }
        );

        let image = answered(&fetches[0], "image/jpeg", vec![0xff, 0xd8]);

        assert_eq!(
            plugin.on_request_fetched(context(&session), &mut request, &[image]),
            RequestFlow::Respond(SyntheticResponse::bytes(
                200,
                "image/jpeg",
                vec![0xff, 0xd8]
            ))
        );

        let mut stale = cdn("/banners/5/7573726267000000000000000000ffff.webp");

        assert_eq!(
            plugin.on_request(context(&session), &mut stale),
            RequestFlow::Forward
        );
    }

    #[test]
    fn a_failed_download_is_tried_again_later() {
        let mut plugin = plugin(json!({}));

        plugin.load(NOW);

        let first = plugin.take_effects();

        plugin.load(NOW);

        assert_eq!(first.len(), 1);
        assert!(plugin.take_effects().is_empty());

        plugin.on_background_fetched(
            context(&Session::default()),
            &[Fetched {
                fetch: Fetch::web(Method::GET, DEFAULT_DATABASE).tagged(DATABASE_TAG),
                result: Ok(FetchResponse {
                    status: 500,
                    content_type: None,
                    body: Vec::new(),
                }),
            }],
        );
        plugin.load(NOW);

        assert_eq!(plugin.take_effects().len(), 1);
        assert!(Etag::parse("12345678901234567890123").is_none());
        assert_eq!(Etag::parse("00ff").map(Etag::text).as_deref(), Some("00ff"));
    }
}
