use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    Fetch, Fetched, HookContext, Plugin, PluginMeta, PluginSettings, RequestFlow, RequestHead,
    RestRequest, SettingKind, SettingSpec, SyntheticResponse,
};

use crate::encoding::percent_encode;

const PROVIDER: &str = "provider";
const TENOR_URL: &str = "tenor_url";
const TENOR_KEY: &str = "tenor_key";
const GIPHY_URL: &str = "giphy_url";
const GIPHY_KEY: &str = "giphy_key";
const DEFAULT_TENOR_URL: &str = "https://api.tenor.com/v1";
const DEFAULT_TENOR_KEY: &str = "3Z0688EVWYKH";
const DEFAULT_GIPHY_URL: &str = "https://api.giphy.com/v1";
const DEFAULT_GIPHY_KEY: &str = "Gc7131jiJuvI7IdN0HZ1D7nh0ow5BU6g";
const RESULTS_TAG: &str = "results";
const PREVIEW_TAG: &str = "preview";
const MAX_LIMIT: u64 = 50;
const SUGGESTIONS: u64 = 5;
const DEFAULT_LOCALE: &str = "en-US";

static META: PluginMeta = PluginMeta {
    id: "gif-provider-switcher",
    name: "GIF Provider Switcher",
    description: "Fills the GIF picker from Tenor or Giphy instead of Discord's own provider. What you search for goes to api.tenor.com or api.giphy.com.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    settings: &[
        SettingSpec {
            key: PROVIDER,
            description: "Where GIF searches, suggestions and trending GIFs come from.",
            kind: SettingKind::Choice {
                default: "tenor",
                options: &["tenor", "giphy"],
            },
        },
        SettingSpec {
            key: TENOR_URL,
            description: "Tenor's v1 API.",
            kind: SettingKind::Text {
                default: DEFAULT_TENOR_URL,
            },
        },
        SettingSpec {
            key: TENOR_KEY,
            description: "The Tenor API key (Vencord's public one by default).",
            kind: SettingKind::Text {
                default: DEFAULT_TENOR_KEY,
            },
        },
        SettingSpec {
            key: GIPHY_URL,
            description: "Giphy's v1 API.",
            kind: SettingKind::Text {
                default: DEFAULT_GIPHY_URL,
            },
        },
        SettingSpec {
            key: GIPHY_KEY,
            description: "The Giphy API key (Vencord's public one by default).",
            kind: SettingKind::Text {
                default: DEFAULT_GIPHY_KEY,
            },
        },
    ],
    message_commands: &[],
    chat_commands: &[],
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Provider {
    Tenor,
    Giphy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Route {
    Search,
    TrendingGifs,
    Suggest,
    Trending,
}

impl Route {
    fn of(head: &RequestHead) -> Option<Self> {
        [
            ("search", Self::Search),
            ("trending-gifs", Self::TrendingGifs),
            ("suggest", Self::Suggest),
            ("trending", Self::Trending),
        ]
        .into_iter()
        .find(|(segment, _)| head.matches(&Method::GET, &["gifs", segment]))
        .map(|(_, route)| route)
    }
}

fn is_select(head: &RequestHead) -> bool {
    head.matches(&Method::POST, &["gifs", "select"])
}

fn limit(head: &RequestHead) -> u64 {
    head.query_value("limit")
        .and_then(|limit| limit.parse::<u64>().ok())
        .unwrap_or(MAX_LIMIT)
        .clamp(1, MAX_LIMIT)
}

fn locale(head: &RequestHead) -> String {
    head.query_value("locale")
        .filter(|locale| !locale.is_empty())
        .unwrap_or_else(|| DEFAULT_LOCALE.to_owned())
        .to_ascii_lowercase()
}

fn wants_webp(head: &RequestHead) -> bool {
    head.query_value("media_format")
        .is_some_and(|format| format.contains("webp"))
}

fn giphy_language(locale: &str) -> String {
    match locale.strip_prefix("zh") {
        Some(region) if region.contains("tw") || region.contains("hant") => "zh-TW".to_owned(),
        Some(_) => "zh-CN".to_owned(),
        None => locale.split(['-', '_']).next().unwrap_or("en").to_owned(),
    }
}

fn text(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.is_empty())
}

fn tenor_gif(item: &Value, webp: bool) -> Option<Value> {
    let media = item.get("media")?.get(0)?;
    let shown = media.get(if webp { "webp" } else { "tinywebm" })?;
    let dims = shown.get("dims")?;
    let title = text(&item["title"]).or_else(|| text(&item["h1_title"]));

    Some(json!({
        "id": text(&item["id"])?,
        "title": title.unwrap_or_default(),
        "url": text(&item["itemurl"])?,
        "src": text(&shown["url"])?,
        "gif_src": text(&media["gif"]["url"])?,
        "width": dims.get(0)?.as_u64()?,
        "height": dims.get(1)?.as_u64()?,
        "preview": text(&shown["preview"]).unwrap_or_default(),
    }))
}

fn giphy_gif(item: &Value, webp: bool) -> Option<Value> {
    let images = item.get("images")?;
    let shown = images.get("fixed_height")?;
    let gif_src = text(&images["original"]["url"])?;
    let dimension = |key: &str| shown.get(key)?.as_str()?.parse::<u64>().ok();

    Some(json!({
        "id": text(&item["id"])?,
        "title": text(&item["title"]).unwrap_or_default(),
        "url": text(&item["url"])?,
        "src": text(&shown[if webp { "webp" } else { "mp4" }])?,
        "gif_src": gif_src,
        "width": dimension("width")?,
        "height": dimension("height")?,
        "preview": text(&images["fixed_height_still"]["url"]).unwrap_or(gif_src),
    }))
}

fn json_of(fetched: &[Fetched], tag: &str) -> Option<Value> {
    Fetched::tagged(fetched, tag)?
        .response()
        .filter(|response| (200..300).contains(&response.status))?
        .json()
}

pub struct GifProviderSwitcher {
    provider: Provider,
    tenor_url: String,
    tenor_key: String,
    giphy_url: String,
    giphy_key: String,
}

impl Default for GifProviderSwitcher {
    fn default() -> Self {
        Self {
            provider: Provider::Tenor,
            tenor_url: DEFAULT_TENOR_URL.to_owned(),
            tenor_key: DEFAULT_TENOR_KEY.to_owned(),
            giphy_url: DEFAULT_GIPHY_URL.to_owned(),
            giphy_key: DEFAULT_GIPHY_KEY.to_owned(),
        }
    }
}

impl GifProviderSwitcher {
    fn url(&self, head: &RequestHead, path: &str, parameters: &[(&str, String)]) -> String {
        let locale = locale(head);
        let (base, own) = match self.provider {
            Provider::Tenor => (
                &self.tenor_url,
                [
                    ("key", self.tenor_key.clone()),
                    ("locale", locale.replace('-', "_")),
                ],
            ),
            Provider::Giphy => (
                &self.giphy_url,
                [
                    ("api_key", self.giphy_key.clone()),
                    ("lang", giphy_language(&locale)),
                ],
            ),
        };
        let query: Vec<String> = own
            .iter()
            .chain(parameters)
            .map(|(key, value)| format!("{key}={}", percent_encode(value)))
            .collect();

        format!("{}{path}?{}", base.trim_end_matches('/'), query.join("&"))
    }

    fn fetch(&self, head: &RequestHead, path: &str, parameters: &[(&str, String)]) -> Fetch {
        Fetch::web(Method::GET, self.url(head, path, parameters))
    }

    fn gifs_path(&self, tenor: &'static str, giphy: &'static str) -> &'static str {
        match self.provider {
            Provider::Tenor => tenor,
            Provider::Giphy => giphy,
        }
    }

    fn fetches(&self, route: Route, head: &RequestHead) -> Vec<Fetch> {
        let query = head.query_value("q").unwrap_or_default();
        let limit = limit(head).to_string();

        match route {
            Route::Search => vec![
                self.fetch(
                    head,
                    self.gifs_path("/search", "/gifs/search"),
                    &[("q", query), ("limit", limit)],
                )
                .tagged(RESULTS_TAG),
            ],
            Route::TrendingGifs => vec![
                self.fetch(
                    head,
                    self.gifs_path("/trending", "/gifs/trending"),
                    &[("limit", limit)],
                )
                .tagged(RESULTS_TAG),
            ],
            Route::Suggest => vec![
                self.fetch(
                    head,
                    self.gifs_path("/search_suggestions", "/gifs/search/tags"),
                    &[("q", query), ("limit", SUGGESTIONS.to_string())],
                )
                .tagged(RESULTS_TAG),
            ],
            Route::Trending => vec![
                match self.provider {
                    Provider::Tenor => {
                        self.fetch(head, "/categories", &[("type", "featured".to_owned())])
                    }
                    Provider::Giphy => self.fetch(head, "/gifs/categories", &[]),
                }
                .tagged(RESULTS_TAG),
                self.fetch(
                    head,
                    self.gifs_path("/trending", "/gifs/trending"),
                    &[("limit", "1".to_owned())],
                )
                .tagged(PREVIEW_TAG),
            ],
        }
    }

    fn gifs(&self, answer: &Value, webp: bool) -> Option<Vec<Value>> {
        let (items, convert): (_, fn(&Value, bool) -> Option<Value>) = match self.provider {
            Provider::Tenor => (answer.get("results")?, tenor_gif),
            Provider::Giphy => (answer.get("data")?, giphy_gif),
        };

        Some(
            items
                .as_array()?
                .iter()
                .filter_map(|item| convert(item, webp))
                .collect(),
        )
    }

    fn suggestions(&self, answer: &Value) -> Option<Vec<Value>> {
        let suggestions = match self.provider {
            Provider::Tenor => answer.get("results")?.as_array()?.clone(),
            Provider::Giphy => answer
                .get("data")?
                .as_array()?
                .iter()
                .filter_map(|tag| tag.get("name").cloned())
                .collect(),
        };

        Some(suggestions)
    }

    fn categories(&self, answer: &Value) -> Option<Vec<Value>> {
        let categories: Vec<Value> = match self.provider {
            Provider::Tenor => answer
                .get("tags")?
                .as_array()?
                .iter()
                .filter_map(|tag| {
                    Some(json!({ "name": text(&tag["searchterm"])?, "src": text(&tag["image"])? }))
                })
                .collect(),
            Provider::Giphy => answer
                .get("data")?
                .as_array()?
                .iter()
                .filter_map(|category| {
                    let src = text(&category["gif"]["images"]["fixed_height"]["url"])?;

                    Some(json!({ "name": text(&category["name"])?, "src": src }))
                })
                .collect(),
        };

        (!categories.is_empty()).then_some(categories)
    }

    fn answer(&self, route: Route, head: &RequestHead, fetched: &[Fetched]) -> Option<Value> {
        let results = json_of(fetched, RESULTS_TAG)?;
        let webp = wants_webp(head);

        match route {
            Route::Search | Route::TrendingGifs => {
                Some(Value::Array(self.gifs(&results, webp)?)).filter(|gifs| gifs != &json!([]))
            }
            Route::Suggest => self.suggestions(&results).map(Value::Array),
            Route::Trending => {
                let categories = self.categories(&results)?;
                let preview: Vec<Value> = json_of(fetched, PREVIEW_TAG)
                    .and_then(|answer| self.gifs(&answer, webp))
                    .unwrap_or_default()
                    .into_iter()
                    .take(1)
                    .collect();

                Some(json!({ "categories": categories, "gifs": preview }))
            }
        }
    }
}

impl Plugin for GifProviderSwitcher {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.provider = match settings.text(PROVIDER) {
            "giphy" => Provider::Giphy,
            _ => Provider::Tenor,
        };
        self.tenor_url = settings.text(TENOR_URL).trim().to_owned();
        self.tenor_key = settings.text(TENOR_KEY).trim().to_owned();
        self.giphy_url = settings.text(GIPHY_URL).trim().to_owned();
        self.giphy_key = settings.text(GIPHY_KEY).trim().to_owned();
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        Route::of(head).is_some() || is_select(head)
    }

    fn on_request(&mut self, _context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        if is_select(&request.head) {
            return RequestFlow::Respond(SyntheticResponse::no_content());
        }

        match Route::of(&request.head) {
            Some(route) => RequestFlow::Fetch(self.fetches(route, &request.head)),
            None => RequestFlow::Forward,
        }
    }

    fn on_request_fetched(
        &mut self,
        _context: HookContext<'_>,
        request: &mut RestRequest,
        fetched: &[Fetched],
    ) -> RequestFlow {
        Route::of(&request.head)
            .and_then(|route| self.answer(route, &request.head, fetched))
            .map_or(RequestFlow::Forward, |body| {
                RequestFlow::Respond(SyntheticResponse::json(200, body))
            })
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{FetchResponse, FetchTarget, Session};

    use super::*;
    use crate::testing::{configured, context};

    fn get(path_and_query: &str) -> RestRequest {
        let (path, query) = path_and_query
            .split_once('?')
            .map_or((path_and_query, None), |(path, query)| {
                (path, Some(query.to_owned()))
            });

        RestRequest {
            head: RequestHead {
                method: Method::GET,
                host: "discord.com".into(),
                path: path.into(),
                query,
            },
            body: None,
        }
    }

    fn asked(plugin: &mut GifProviderSwitcher, request: &mut RestRequest) -> Vec<Fetch> {
        let session = Session::default();

        match plugin.on_request(context(&session), request) {
            RequestFlow::Fetch(fetches) => fetches,
            other => panic!("expected fetches, got {other:?}"),
        }
    }

    fn url(fetch: &Fetch) -> &str {
        match &fetch.target {
            FetchTarget::Web { url } => url,
            FetchTarget::Discord { route } => route,
            FetchTarget::Stored { key } => key,
        }
    }

    fn answered(fetch: Fetch, status: u16, body: Value) -> Fetched {
        Fetched {
            fetch,
            result: Ok(FetchResponse {
                status,
                content_type: Some("application/json".into()),
                body: body.to_string().into_bytes(),
            }),
        }
    }

    fn resume(
        plugin: &mut GifProviderSwitcher,
        request: &mut RestRequest,
        fetched: &[Fetched],
    ) -> RequestFlow {
        let session = Session::default();

        plugin.on_request_fetched(context(&session), request, fetched)
    }

    fn tenor_item() -> Value {
        json!({
            "id": "123",
            "title": "",
            "h1_title": "Cat Dance",
            "itemurl": "https://tenor.com/view/cat-dance-123",
            "media": [{
                "gif": { "url": "https://media.tenor.com/a.gif", "dims": [498, 280] },
                "webp": { "url": "https://media.tenor.com/a.webp", "dims": [220, 124], "preview": "https://media.tenor.com/a.png" },
                "tinywebm": { "url": "https://media.tenor.com/a.webm", "dims": [220, 124], "preview": "https://media.tenor.com/b.png" },
            }],
        })
    }

    fn giphy_item() -> Value {
        json!({
            "id": "xyz",
            "title": "Dog GIF",
            "url": "https://giphy.com/gifs/dog-xyz",
            "images": {
                "original": { "url": "https://media.giphy.com/o.gif", "width": "480", "height": "270" },
                "fixed_height": { "url": "https://media.giphy.com/f.gif", "width": "356", "height": "200", "mp4": "https://media.giphy.com/f.mp4", "webp": "https://media.giphy.com/f.webp" },
                "fixed_height_still": { "url": "https://media.giphy.com/s.gif" },
            },
        })
    }

    #[test]
    fn tenor_searches_become_discord_gifs() {
        let mut plugin = configured(GifProviderSwitcher::default(), json!({}));
        let mut request =
            get("/api/v9/gifs/search?q=cat+dance&media_format=tinywebp&locale=en-GB&limit=80");

        let fetches = asked(&mut plugin, &mut request);

        assert_eq!(
            url(&fetches[0]),
            "https://api.tenor.com/v1/search?key=3Z0688EVWYKH&locale=en_gb&q=cat%20dance&limit=50"
        );

        let flow = resume(
            &mut plugin,
            &mut request,
            &[answered(
                fetches[0].clone(),
                200,
                json!({ "results": [tenor_item(), { "id": "broken" }] }),
            )],
        );

        assert_eq!(
            flow,
            RequestFlow::Respond(SyntheticResponse::json(
                200,
                json!([{
                    "id": "123",
                    "title": "Cat Dance",
                    "url": "https://tenor.com/view/cat-dance-123",
                    "src": "https://media.tenor.com/a.webp",
                    "gif_src": "https://media.tenor.com/a.gif",
                    "width": 220,
                    "height": 124,
                    "preview": "https://media.tenor.com/a.png",
                }])
            ))
        );
    }

    #[test]
    fn giphy_searches_and_suggestions_use_its_shapes() {
        let mut plugin = configured(
            GifProviderSwitcher::default(),
            json!({ "provider": "giphy" }),
        );
        let mut search = get("/api/v9/gifs/trending-gifs?media_format=mp4&locale=zh-TW");
        let mut suggest = get("/api/v9/gifs/suggest?q=do&locale=de");

        let trending = asked(&mut plugin, &mut search);
        let suggested = asked(&mut plugin, &mut suggest);

        assert_eq!(
            url(&trending[0]),
            "https://api.giphy.com/v1/gifs/trending?api_key=Gc7131jiJuvI7IdN0HZ1D7nh0ow5BU6g&lang=zh-TW&limit=50"
        );
        assert_eq!(
            url(&suggested[0]),
            "https://api.giphy.com/v1/gifs/search/tags?api_key=Gc7131jiJuvI7IdN0HZ1D7nh0ow5BU6g&lang=de&q=do&limit=5"
        );

        let gifs = resume(
            &mut plugin,
            &mut search,
            &[answered(
                trending[0].clone(),
                200,
                json!({ "data": [giphy_item()] }),
            )],
        );
        let words = resume(
            &mut plugin,
            &mut suggest,
            &[answered(
                suggested[0].clone(),
                200,
                json!({ "data": [{ "name": "dog" }, { "name": "dogs" }] }),
            )],
        );

        let RequestFlow::Respond(SyntheticResponse {
            body: Some(gifs), ..
        }) = gifs
        else {
            panic!("expected an answer, got {gifs:?}");
        };

        assert_eq!(gifs[0]["src"], json!("https://media.giphy.com/f.mp4"));
        assert_eq!(gifs[0]["gif_src"], json!("https://media.giphy.com/o.gif"));
        assert_eq!(gifs[0]["width"], json!(356));
        assert_eq!(gifs[0]["preview"], json!("https://media.giphy.com/s.gif"));
        assert_eq!(
            words,
            RequestFlow::Respond(SyntheticResponse::json(200, json!(["dog", "dogs"])))
        );
    }

    #[test]
    fn trending_carries_categories_and_one_gif() {
        let mut plugin = configured(GifProviderSwitcher::default(), json!({}));
        let mut request = get("/api/v9/gifs/trending?media_format=webm");

        let fetches = asked(&mut plugin, &mut request);

        let flow = resume(
            &mut plugin,
            &mut request,
            &[
                answered(
                    fetches[0].clone(),
                    200,
                    json!({ "tags": [{ "searchterm": "hello", "image": "https://media.tenor.com/h.gif" }] }),
                ),
                answered(
                    fetches[1].clone(),
                    200,
                    json!({ "results": [tenor_item()] }),
                ),
            ],
        );

        let RequestFlow::Respond(SyntheticResponse {
            body: Some(body), ..
        }) = flow
        else {
            panic!("expected an answer, got {flow:?}");
        };

        assert!(url(&fetches[0]).contains("/categories?"));
        assert!(url(&fetches[0]).ends_with("&type=featured"));
        assert_eq!(
            body["categories"],
            json!([{ "name": "hello", "src": "https://media.tenor.com/h.gif" }])
        );
        assert_eq!(
            body["gifs"][0]["src"],
            json!("https://media.tenor.com/a.webm")
        );
    }

    #[test]
    fn failures_fall_back_to_discord_and_selections_stay_local() {
        let mut plugin = configured(GifProviderSwitcher::default(), json!({}));
        let session = Session::default();
        let mut request = get("/api/v9/gifs/search?q=cat");
        let mut select = RestRequest {
            head: RequestHead {
                method: Method::POST,
                ..get("/api/v9/gifs/select").head
            },
            body: Some(json!({ "id": "123", "q": "cat" })),
        };

        let fetches = asked(&mut plugin, &mut request);

        let refused = resume(
            &mut plugin,
            &mut request,
            &[answered(fetches[0].clone(), 429, json!({}))],
        );
        let empty = resume(
            &mut plugin,
            &mut request,
            &[answered(fetches[0].clone(), 200, json!({ "results": [] }))],
        );

        assert_eq!(refused, RequestFlow::Forward);
        assert_eq!(empty, RequestFlow::Forward);
        assert!(plugin.wants_request(&select.head));
        assert_eq!(
            plugin.on_request(context(&session), &mut select),
            RequestFlow::Respond(SyntheticResponse::no_content())
        );
        assert!(!plugin.wants_request(&get("/api/v9/gifs/other").head));
    }
}
