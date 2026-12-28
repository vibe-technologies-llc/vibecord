use std::{
    convert::Infallible, io::Read, net::SocketAddr, path::PathBuf, sync::Arc, time::Duration,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use http::{Request, Response, StatusCode, header};
use http_body_util::{BodyExt, Full};
use hyper::{body::Incoming, service::service_fn};
use hyper_util::rt::TokioIo;
use rustls::{
    ClientConfig, RootCertStore,
    pki_types::{CertificateDer, ServerName},
    server::Acceptor,
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{Mutex, mpsc},
};
use tokio_rustls::{LazyConfigAcceptor, TlsConnector, client::TlsStream};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{Message, handshake::derive_accept_key, protocol::Role},
};
use vibecord_control::{Request as ControlRequest, Response as ControlResponse};
use vibecord_plugin_api::{
    CommandReply, Dispatch, Effect, Fetch, Fetched, GatewayCommand, HookContext, Invocation,
    MessageCommand, MessageInvocation, Opcode, Plugin, PluginMeta, PluginSettings, RequestFlow,
    RequestHead, RestRequest, SendFlow, SyntheticResponse,
};
use vibecord_proxy::{
    APPLICATION_ID, About, CertificateAuthority, EtfKeys, GatewayEncoder, HostedPlugin, NoSync,
    NoUpdates, PluginHost, Proxy, Resolver, SessionOnlySettings, SettingsChange, SettingsStore,
    StoreError, Upstream, decode_etf, encode_etf,
};
use vibecord_surface::{Surface, SurfaceOverrides, TransportCompression};

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls_graviola::default_provider())
}

struct FakeDiscord {
    address: SocketAddr,
    roots: RootCertStore,
    gateway_queries: Arc<Mutex<Vec<String>>>,
}

struct FakeTls {
    authority: Arc<CertificateAuthority>,
    roots: RootCertStore,
}

impl FakeTls {
    fn new() -> Self {
        let authority = CertificateAuthority::ephemeral(vec![
            "discord.com".into(),
            "gateway.discord.gg".into(),
            "fetch.example".into(),
            "media.discordapp.net".into(),
        ])
        .unwrap();
        let mut roots = RootCertStore::empty();

        roots.add(authority.certificate_der().clone()).unwrap();

        Self {
            authority: Arc::new(authority),
            roots,
        }
    }

    async fn accept(
        authority: &CertificateAuthority,
        stream: TcpStream,
    ) -> tokio_rustls::server::TlsStream<TcpStream> {
        let start = LazyConfigAcceptor::new(Acceptor::default(), stream)
            .await
            .unwrap();
        let host = start.client_hello().server_name().unwrap().to_owned();

        start
            .into_stream(authority.server_config(&host).unwrap())
            .await
            .unwrap()
    }
}

async fn fake_discord() -> FakeDiscord {
    let FakeTls { authority, roots } = FakeTls::new();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let gateway_queries = Arc::new(Mutex::new(Vec::new()));
    let queries = Arc::clone(&gateway_queries);

    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let authority = Arc::clone(&authority);
            let queries = Arc::clone(&queries);

            tokio::spawn(async move {
                let tls = FakeTls::accept(&authority, stream).await;
                let service =
                    service_fn(move |request| upstream_service(request, Arc::clone(&queries)));

                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(tls), service)
                    .with_upgrades()
                    .await;
            });
        }
    });

    FakeDiscord {
        address,
        roots,
        gateway_queries,
    }
}

async fn upstream_service(
    mut request: Request<Incoming>,
    queries: Arc<Mutex<Vec<String>>>,
) -> Result<Response<Full<Bytes>>, Infallible> {
    if let Some(key) = request.headers().get(header::SEC_WEBSOCKET_KEY).cloned() {
        let query = request.uri().query().unwrap_or_default().to_owned();
        let zlib = query.split('&').any(|pair| pair == "compress=zlib-stream");
        let etf = query.split('&').any(|pair| pair == "encoding=etf");

        queries.lock().await.push(query);

        let upgrade = hyper::upgrade::on(&mut request);

        tokio::spawn(async move {
            let socket = TokioIo::new(upgrade.await.unwrap());
            let mut gateway = WebSocketStream::from_raw_socket(socket, Role::Server, None).await;
            let mut encoder = GatewayEncoder::new(zlib.then_some(TransportCompression::ZlibStream));

            let mut frame = |payload: Value| {
                if etf {
                    encoder.encode_binary(&encode_etf(&payload, EtfKeys::Atom))
                } else {
                    encoder.encode(payload.to_string())
                }
                .unwrap()
            };
            let id = |value: u64| {
                if etf {
                    json!(value)
                } else {
                    json!(value.to_string())
                }
            };

            for payload in [
                json!({ "op": 0, "t": "MESSAGE_CREATE", "s": 1, "d": { "id": id(1), "channel_id": id(2), "author": { "id": id(3) }, "content": "hey" } }),
                json!({ "op": 0, "t": "MESSAGE_DELETE", "s": 2, "d": { "id": id(1), "channel_id": id(2) } }),
            ] {
                gateway.send(frame(payload)).await.unwrap();
            }

            let mut sequence = 3;

            while let Some(Ok(message)) = gateway.next().await {
                let received = match message {
                    Message::Text(text) => serde_json::from_str(text.as_str()).ok(),
                    Message::Binary(bytes) => decode_etf(&bytes).ok().map(|(value, _)| value),
                    _ => None,
                };

                if let Some(received) = received {
                    let echo = json!({ "op": 0, "t": "ECHO", "s": sequence, "d": received });

                    sequence += 1;
                    gateway.send(frame(echo)).await.unwrap();
                }
            }
        });

        let response = Response::builder()
            .status(StatusCode::SWITCHING_PROTOCOLS)
            .header(header::CONNECTION, "Upgrade")
            .header(header::UPGRADE, "websocket")
            .header(
                header::SEC_WEBSOCKET_ACCEPT,
                derive_accept_key(key.as_bytes()),
            )
            .body(Full::default())
            .unwrap();

        return Ok(response);
    }

    let path = request.uri().path().to_owned();
    let query = request.uri().query().map(str::to_owned);

    if path == "/moved" {
        return Ok(Response::builder()
            .status(StatusCode::TEMPORARY_REDIRECT)
            .header(header::LOCATION, "https://fetch.example/greeting")
            .body(Full::default())
            .unwrap());
    }

    let super_properties = request
        .headers()
        .get("x-super-properties")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let content_type = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let body = request.into_body().collect().await.unwrap().to_bytes();

    let response = match path.as_str() {
        attachment if attachment.starts_with("/attachments/") => json!({ "query": query }),
        "/echo" => json!({ "content_type": content_type, "length": body.len() }),

        "/greeting" => {
            json!({ "greeting": "hello", "super_properties": super_properties })
        }

        "/api/v9/users/@me" => {
            json!({ "id": "3", "username": "tester", "super_properties": super_properties })
        }

        "/api/v9/channels/2/messages" if body.is_empty() => {
            assert_eq!(query.as_deref(), Some("around=1&limit=3"));
            json!([{ "id": "0", "content": "older" }, { "id": "1", "channel_id": "2", "content": "raw *text*" }])
        }

        "/api/v9/channels/2/messages" => serde_json::from_slice(&body).unwrap(),
        "/api/v9/channels/2/attachments" => upload_slots(&serde_json::from_slice(&body).unwrap()),

        "/api/v9/users/@me/application-command-index" => {
            json!({ "applications": [], "application_commands": [], "version": "7" })
        }

        other => json!({ "unexpected": other }),
    };

    Ok(Response::builder()
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ALT_SVC, "h3=\":443\"")
        .body(Full::new(Bytes::from(response.to_string())))
        .unwrap())
}

fn upload_slots(request: &Value) -> Value {
    let slots: Vec<Value> = request["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| {
            let filename = file["filename"].as_str().unwrap();

            json!({
                "id": file["id"],
                "upload_url": format!("https://uploads.example/{filename}"),
                "upload_filename": format!("5e1d0a/{filename}"),
            })
        })
        .collect();

    json!({ "attachments": slots })
}

static FETCHING: PluginMeta = PluginMeta {
    id: "fetching",
    name: "Fetching",
    description: "Answers its command from requests of its own.",
    authors: &[],
    enabled_by_default: true,
    required: false,
    settings: &[],
    message_commands: &[MessageCommand {
        name: "Fetch It",
        description: "Fetches a greeting and the current user.",
        icon: None,
    }],
    chat_commands: &[],
};

struct Fetching;

impl Plugin for Fetching {
    fn meta(&self) -> &'static PluginMeta {
        &FETCHING
    }

    fn on_message_command(
        &mut self,
        _context: HookContext<'_>,
        _invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        CommandReply::fetching(vec![
            Fetch::web(http::Method::GET, "https://fetch.example/greeting").tagged("web"),
            Fetch::discord(http::Method::GET, "/users/@me").tagged("discord"),
            Fetch::web(http::Method::POST, "https://fetch.example/echo")
                .bytes("image/gif", vec![7; 3])
                .tagged("raw"),
        ])
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let json = |tag| {
            Fetched::tagged(fetched, tag)
                .and_then(Fetched::response)
                .and_then(|response| response.json())
                .unwrap_or_default()
        };
        let web = json("web");
        let discord = json("discord");
        let raw = json("raw");
        let target = match invocation {
            Invocation::Message(message) => message
                .message
                .and_then(|message| message["content"].as_str())
                .unwrap_or("gone")
                .to_owned(),
            Invocation::Chat(_) => String::new(),
        };

        CommandReply::text(format!(
            "{} {} on {target}; web sent session headers: {}, discord did: {}; raw: {} {}",
            web["greeting"].as_str().unwrap_or("?"),
            discord["username"].as_str().unwrap_or("?"),
            !web["super_properties"].is_null(),
            !discord["super_properties"].is_null(),
            raw["content_type"].as_str().unwrap_or("?"),
            raw["length"],
        ))
    }
}

static BACKGROUND: PluginMeta = PluginMeta {
    id: "background-test",
    name: "Background Test",
    description: "Fetches a greeting in the background when the client asks for one.",
    authors: &[],
    enabled_by_default: true,
    required: false,
    settings: &[],
    message_commands: &[],
    chat_commands: &[],
};

#[derive(Default)]
struct BackgroundFetching {
    effects: Vec<Effect>,
}

impl Plugin for BackgroundFetching {
    fn meta(&self) -> &'static PluginMeta {
        &BACKGROUND
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    fn wants_command(&self, op: Opcode) -> bool {
        op == Opcode::PRESENCE_UPDATE
    }

    fn on_command(&mut self, _context: HookContext<'_>, command: &mut GatewayCommand) -> SendFlow {
        match command.data["status"].as_str() {
            Some("background") => {
                self.effects.push(Effect::Fetch(vec![
                    Fetch::web(http::Method::GET, "https://fetch.example/greeting")
                        .tagged("greeting"),
                ]));

                SendFlow::Drop
            }

            Some("timer") => {
                self.effects.push(Effect::Timer { after_millis: 20 });

                SendFlow::Drop
            }

            _ => SendFlow::Forward,
        }
    }

    fn on_timer(&mut self, _context: HookContext<'_>) {
        self.effects.push(Effect::Gateway(GatewayCommand {
            op: Opcode::PRESENCE_UPDATE,
            data: json!({ "status": "timer-fired", "since": 0, "activities": [], "afk": false }),
        }));
    }

    fn on_background_fetched(
        &mut self,
        _context: HookContext<'_>,
        fetched: &[Fetched],
    ) -> Vec<Dispatch> {
        let greeting = Fetched::tagged(fetched, "greeting")
            .and_then(Fetched::response)
            .and_then(|response| response.json())
            .unwrap_or_default();

        self.effects.push(Effect::Gateway(GatewayCommand {
            op: Opcode::PRESENCE_UPDATE,
            data: json!({ "status": "injected", "since": 0, "activities": [], "afk": false }),
        }));

        vec![Dispatch::new(
            "BACKGROUND_GREETING",
            None,
            json!({ "greeting": greeting["greeting"] }),
        )]
    }
}

static ANSWERING: PluginMeta = PluginMeta {
    id: "answering-test",
    name: "Answering Test",
    description: "Answers GIF searches from requests of its own.",
    authors: &[],
    enabled_by_default: true,
    required: false,
    settings: &[],
    message_commands: &[],
    chat_commands: &[],
};

#[derive(Default)]
struct Answering {
    stored: Vec<Value>,
}

impl Plugin for Answering {
    fn meta(&self) -> &'static PluginMeta {
        &ANSWERING
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        head.matches(&http::Method::GET, &["gifs", "search"])
    }

    fn on_request(&mut self, _context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        match request.head.query_value("q").as_deref() {
            Some("pass") => return RequestFlow::Forward,

            Some("store") => {
                return RequestFlow::Fetch(vec![
                    Fetch::web(http::Method::GET, "https://fetch.example/greeting")
                        .stored_as("greeting.json")
                        .tagged("saved"),
                ]);
            }

            Some("bytes") => {
                return RequestFlow::Respond(SyntheticResponse::bytes(
                    200,
                    "image/png",
                    vec![0x89, b'P', b'N', b'G'],
                ));
            }

            _ => {}
        }

        RequestFlow::Fetch(vec![
            Fetch::web(http::Method::GET, "https://fetch.example/moved").tagged("web"),
            Fetch::discord(http::Method::GET, "/users/@me").tagged("discord"),
        ])
    }

    fn on_request_fetched(
        &mut self,
        _context: HookContext<'_>,
        request: &mut RestRequest,
        fetched: &[Fetched],
    ) -> RequestFlow {
        let step = |tag| {
            Fetched::tagged(fetched, tag).map(|item| match &item.result {
                Ok(response) => json!({ "status": response.status, "bytes": response.body.len(), "json": response.json() }),
                Err(error) => json!({ "error": error.to_string() }),
            })
        };

        if let Some(saved) = step("saved") {
            self.stored.push(saved);
            return RequestFlow::Fetch(vec![
                Fetch::stored(http::Method::GET, "greeting.json").tagged("read"),
                Fetch::stored(http::Method::GET, "../escape").tagged("refused"),
            ]);
        }

        if let Some(read) = step("read") {
            self.stored.push(read);
            self.stored.extend(step("refused"));
            return RequestFlow::Fetch(vec![
                Fetch::stored(http::Method::DELETE, "greeting.json").tagged("removed"),
            ]);
        }

        if let Some(removed) = step("removed") {
            self.stored.push(removed);
            return RequestFlow::Respond(SyntheticResponse::json(
                200,
                Value::Array(std::mem::take(&mut self.stored)),
            ));
        }

        let json = |tag| {
            Fetched::tagged(fetched, tag)
                .and_then(Fetched::response)
                .and_then(|response| response.json())
                .unwrap_or_default()
        };

        RequestFlow::Respond(SyntheticResponse::json(
            200,
            json!({
                "q": request.head.query_value("q"),
                "greeting": json("web")["greeting"],
                "username": json("discord")["username"],
            }),
        ))
    }
}

fn enabled(plugin: Box<dyn Plugin>, overrides: Value) -> HostedPlugin {
    let raw = overrides.as_object().cloned().unwrap_or_default();

    HostedPlugin {
        settings: PluginSettings::resolve(plugin.meta().settings, &raw).unwrap(),
        plugin,
        enabled: true,
    }
}

async fn start_proxy(upstream: &FakeDiscord) -> (SocketAddr, CertificateDer<'static>) {
    start_proxy_to(upstream.roots.clone(), upstream.address).await
}

async fn start_proxy_to(
    roots: RootCertStore,
    upstream: SocketAddr,
) -> (SocketAddr, CertificateDer<'static>) {
    let (proxy, authority) = bind_proxy(roots, upstream).await;
    let address = proxy.local_addr().unwrap();

    tokio::spawn(proxy.run());

    (address, authority)
}

async fn bind_proxy(
    roots: RootCertStore,
    upstream: SocketAddr,
) -> (Proxy, CertificateDer<'static>) {
    let mut surface = Surface::default();

    surface.intercept_also("media.discordapp.net").unwrap();

    let authority = CertificateAuthority::ephemeral(surface.certificate_domains()).unwrap();
    let authority_certificate = authority.certificate_der().clone();

    let plugins = PluginHost::new(vec![
        enabled(
            Box::new(vibecord_plugins::MessageLogger::default()),
            json!({}),
        ),
        enabled(
            Box::new(vibecord_plugins::SilentTyping::default()),
            json!({}),
        ),
        enabled(
            Box::new(vibecord_plugins::HideClientMods::default()),
            json!({}),
        ),
        enabled(Box::new(vibecord_plugins::ClearUrls::default()), json!({})),
        enabled(Box::new(vibecord_plugins::ViewRaw::default()), json!({})),
        enabled(
            Box::new(vibecord_plugins::AnonymiseFileNames::default()),
            json!({}),
        ),
        enabled(Box::new(Fetching), json!({})),
        enabled(Box::new(BackgroundFetching::default()), json!({})),
        enabled(Box::new(Answering::default()), json!({})),
        enabled(
            Box::new(vibecord_plugins::OriginalImages::new(&Surface::default())),
            json!({}),
        ),
    ]);

    plugins.set_file_store(std::env::temp_dir().join(format!(
        "vibecord-e2e-files-{}-{}",
        std::process::id(),
        upstream.port()
    )));

    let proxy = Proxy::bind(
        "127.0.0.1:0".parse().unwrap(),
        authority,
        Upstream::new(roots, Resolver::Fixed(upstream)),
        plugins,
        Box::new(SessionOnlySettings),
        surface,
    )
    .await
    .unwrap();

    (proxy, authority_certificate)
}

async fn connect_through(
    proxy: SocketAddr,
    authority: &CertificateDer<'static>,
    host: &str,
) -> TlsStream<TcpStream> {
    let tcp = TcpStream::connect(proxy).await.unwrap();

    tls_to(tcp, authority, host).await.unwrap()
}

async fn tls_to(
    tcp: TcpStream,
    authority: &CertificateDer<'static>,
    host: &str,
) -> std::io::Result<TlsStream<TcpStream>> {
    let mut roots = RootCertStore::empty();

    roots.add(authority.clone()).unwrap();

    let mut config = ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();

    config.alpn_protocols = vec![b"http/1.1".to_vec()];

    TlsConnector::from(Arc::new(config))
        .connect(ServerName::try_from(host.to_owned()).unwrap(), tcp)
        .await
}

async fn call(
    sender: &mut hyper::client::conn::http1::SendRequest<Full<Bytes>>,
    method: http::Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, http::HeaderMap, Bytes) {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, "discord.com")
        .header(
            "x-super-properties",
            STANDARD.encode(json!({ "os": "Linux", "has_client_mods": true }).to_string()),
        );

    if body.is_some() {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
    }

    let request = builder
        .body(Full::new(
            body.map(|body| Bytes::from(body.to_string()))
                .unwrap_or_default(),
        ))
        .unwrap();
    let response = sender.send_request(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();

    (
        status,
        headers,
        response.into_body().collect().await.unwrap().to_bytes(),
    )
}

#[tokio::test]
async fn rest_requests_pass_through_plugins() {
    let upstream = fake_discord().await;
    let (proxy, authority) = start_proxy(&upstream).await;

    let tls = connect_through(proxy, &authority, "discord.com").await;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
        .await
        .unwrap();

    tokio::spawn(connection);

    let (status, headers, body) =
        call(&mut sender, http::Method::GET, "/api/v9/users/@me", None).await;

    assert_eq!(status, StatusCode::OK);
    assert!(headers.get(header::ALT_SVC).is_none());

    let profile = serde_json::from_slice::<Value>(&body).unwrap();
    let forwarded_properties = STANDARD
        .decode(profile["super_properties"].as_str().unwrap())
        .unwrap();

    assert_eq!(profile["username"], json!("tester"));
    assert_eq!(
        serde_json::from_slice::<Value>(&forwarded_properties).unwrap(),
        json!({ "os": "Linux", "has_client_mods": false })
    );

    let (status, _, _) = call(
        &mut sender,
        http::Method::POST,
        "/api/v9/channels/2/typing",
        Some(json!({})),
    )
    .await;

    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, _, body) = call(
        &mut sender,
        http::Method::POST,
        "/api/v9/channels/2/messages",
        Some(json!({ "content": "https://youtu.be/x?si=track&t=5" })),
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["content"],
        json!("https://youtu.be/x?t=5")
    );
}

#[tokio::test]
async fn uploads_through_upload_urls_are_renamed_and_sent_with_plugins() {
    let upstream = fake_discord().await;
    let (proxy, authority) = start_proxy(&upstream).await;

    let tls = connect_through(proxy, &authority, "discord.com").await;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
        .await
        .unwrap();

    tokio::spawn(connection);

    let (status, _, body) = call(
        &mut sender,
        http::Method::POST,
        "/api/v9/channels/2/attachments",
        Some(json!({ "files": [{ "id": "0", "filename": "my tax return.pdf", "file_size": 4, "is_clip": false }] })),
    )
    .await;
    let slots = serde_json::from_slice::<Value>(&body).unwrap();
    let uploaded_filename = slots["attachments"][0]["upload_filename"]
        .as_str()
        .unwrap()
        .to_owned();
    let issued = uploaded_filename.rsplit_once('/').unwrap().1.to_owned();

    assert_eq!(status, StatusCode::OK);
    assert!(!uploaded_filename.contains("tax"));
    assert!(issued.ends_with(".pdf"));

    let (status, _, body) = call(
        &mut sender,
        http::Method::POST,
        "/api/v9/channels/2/messages",
        Some(json!({
            "content": "https://youtu.be/x?si=track&t=5",
            "attachments": [{ "id": "0", "filename": "my tax return.pdf", "uploaded_filename": uploaded_filename }],
        })),
    )
    .await;
    let sent = serde_json::from_slice::<Value>(&body).unwrap();

    assert_eq!(status, StatusCode::OK);
    assert_eq!(sent["content"], json!("https://youtu.be/x?t=5"));
    assert_eq!(sent["attachments"][0]["filename"], json!(issued));
    assert_eq!(
        sent["attachments"][0]["uploaded_filename"],
        json!(uploaded_filename)
    );
}

#[tokio::test]
async fn gateway_is_bridged_with_plugins_and_zstd_framing() {
    let upstream = fake_discord().await;
    let (proxy, authority) = start_proxy(&upstream).await;

    let tls = connect_through(proxy, &authority, "gateway.discord.gg").await;
    let (mut gateway, _) = tokio_tungstenite::client_async(
        "wss://gateway.discord.gg/?encoding=json&v=9&compress=zstd-stream",
        tls,
    )
    .await
    .unwrap();

    let mut compressed = Vec::new();

    for _ in 0..2 {
        match gateway.next().await.unwrap().unwrap() {
            Message::Binary(bytes) => compressed.extend_from_slice(&bytes),
            other => panic!("expected a zstd frame, got {other:?}"),
        }
    }

    gateway
        .send(Message::text(
            json!({ "op": 2, "d": { "token": "t", "compress": true, "properties": { "os": "Linux", "browser": "Discord Client", "has_client_mods": true } } })
                .to_string(),
        ))
        .await
        .unwrap();

    match gateway.next().await.unwrap().unwrap() {
        Message::Binary(bytes) => compressed.extend_from_slice(&bytes),
        other => panic!("expected a zstd frame, got {other:?}"),
    }

    compressed.extend_from_slice(&[0x01, 0x00, 0x00]);

    let mut decoded = Vec::new();

    ruzstd::decoding::StreamingDecoder::new(&mut compressed.as_slice())
        .unwrap()
        .read_to_end(&mut decoded)
        .unwrap();

    let payloads: Vec<Value> = serde_json::Deserializer::from_slice(&decoded)
        .into_iter::<Value>()
        .map(Result::unwrap)
        .collect();

    assert_eq!(payloads.len(), 3);
    assert_eq!(payloads[0]["t"], json!("MESSAGE_CREATE"));
    assert_eq!(payloads[1]["t"], json!("MESSAGE_UPDATE"));
    assert!(
        payloads[1]["d"]["content"]
            .as_str()
            .unwrap()
            .starts_with("-# hey (deleted)")
    );
    assert_eq!(payloads[2]["d"]["d"]["compress"], json!(false));
    assert_eq!(
        payloads[2]["d"]["d"]["properties"]["browser"],
        json!("Discord Client")
    );
    assert_eq!(
        payloads[2]["d"]["d"]["properties"]["has_client_mods"],
        json!(false)
    );
    assert_eq!(
        *upstream.gateway_queries.lock().await,
        vec!["encoding=json&v=9&compress=zlib-stream".to_owned()]
    );
}

async fn next_etf(gateway: &mut WebSocketStream<TlsStream<TcpStream>>) -> Value {
    match gateway.next().await.unwrap().unwrap() {
        Message::Binary(bytes) => decode_etf(&bytes).unwrap().0,
        other => panic!("expected a binary ETF frame, got {other:?}"),
    }
}

#[tokio::test]
async fn etf_gateway_runs_plugins_like_json() {
    let upstream = fake_discord().await;
    let (proxy, authority) = start_proxy(&upstream).await;

    let tls = connect_through(proxy, &authority, "gateway.discord.gg").await;
    let (mut gateway, _) =
        tokio_tungstenite::client_async("wss://gateway.discord.gg/?encoding=etf&v=9", tls)
            .await
            .unwrap();

    let created = next_etf(&mut gateway).await;
    let tombstone = next_etf(&mut gateway).await;

    assert_eq!(created["t"], json!("MESSAGE_CREATE"));
    assert_eq!(created["d"]["id"], json!(1));
    assert_eq!(tombstone["t"], json!("MESSAGE_UPDATE"));
    assert!(
        tombstone["d"]["content"]
            .as_str()
            .unwrap()
            .starts_with("-# hey (deleted)")
    );

    let rest = connect_through(proxy, &authority, "discord.com").await;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(rest))
        .await
        .unwrap();

    tokio::spawn(connection);

    call(
        &mut sender,
        http::Method::POST,
        "/api/v9/interactions",
        Some(json!({
            "type": 2,
            "application_id": APPLICATION_ID.json(),
            "channel_id": "2",
            "nonce": "44",
            "data": { "type": 3, "name": "View Raw", "target_id": "1" },
        })),
    )
    .await;

    let injected = next_etf(&mut gateway).await;

    assert_eq!(injected["t"], json!("INTERACTION_CREATE"));
    assert_eq!(injected["s"], json!(2));
    assert_eq!(injected["d"]["nonce"], json!("44"));
    assert_eq!(
        next_etf(&mut gateway).await["t"],
        json!("INTERACTION_SUCCESS")
    );
    assert_eq!(
        next_etf(&mut gateway).await["d"]["content"],
        json!("```\nraw *text*\n```")
    );

    let identify = json!({ "op": 2, "d": { "token": "t", "compress": true, "properties": { "os": "Linux", "browser": "Discord Client", "has_client_mods": true } } });

    gateway
        .send(Message::binary(encode_etf(&identify, EtfKeys::Atom)))
        .await
        .unwrap();

    let echo = next_etf(&mut gateway).await;

    assert_eq!(echo["d"]["d"]["compress"], json!(false));
    assert_eq!(
        echo["d"]["d"]["properties"]["browser"],
        json!("Discord Client")
    );
    assert_eq!(
        echo["d"]["d"]["properties"]["has_client_mods"],
        json!(false)
    );
    assert_eq!(
        *upstream.gateway_queries.lock().await,
        vec!["encoding=etf&v=9&compress=zlib-stream".to_owned()]
    );
}

async fn next_text(gateway: &mut WebSocketStream<TlsStream<TcpStream>>) -> Value {
    match gateway.next().await.unwrap().unwrap() {
        Message::Text(text) => serde_json::from_str(text.as_str()).unwrap(),
        other => panic!("expected a text frame, got {other:?}"),
    }
}

#[tokio::test]
async fn vibecord_app_is_listed_and_answers_over_the_gateway() {
    let upstream = fake_discord().await;
    let (proxy, authority) = start_proxy(&upstream).await;

    let tls = connect_through(proxy, &authority, "gateway.discord.gg").await;
    let (mut gateway, _) =
        tokio_tungstenite::client_async("wss://gateway.discord.gg/?encoding=json&v=9", tls)
            .await
            .unwrap();

    assert_eq!(next_text(&mut gateway).await["t"], json!("MESSAGE_CREATE"));
    assert_eq!(next_text(&mut gateway).await["s"], json!(2));

    let rest = connect_through(proxy, &authority, "discord.com").await;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(rest))
        .await
        .unwrap();

    tokio::spawn(connection);

    let (status, _, body) = call(
        &mut sender,
        http::Method::GET,
        "/api/v9/users/@me/application-command-index",
        None,
    )
    .await;
    let index: Value = serde_json::from_slice(&body).unwrap();
    let names: Vec<&str> = index["application_commands"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|command| command["name"].as_str())
        .collect();

    assert_eq!(status, StatusCode::OK);
    assert_eq!(index["applications"][0]["id"], APPLICATION_ID.json());
    assert_eq!(index["version"], json!("7"));
    assert_eq!(
        names,
        vec![
            "vibecord",
            "Edit History",
            "Remove From Log",
            "Hide From Loggers",
            "View Raw",
            "View JSON",
            "Fetch It",
            "message-log",
            "message-log-clear",
            "message-log-export",
            "message-log-import",
            "view-raw-channel",
            "view-raw-server"
        ]
    );

    let (status, _, _) = call(
        &mut sender,
        http::Method::POST,
        "/api/v9/interactions",
        Some(json!({
            "type": 2,
            "application_id": APPLICATION_ID.json(),
            "channel_id": "2",
            "nonce": "42",
            "data": { "type": 3, "name": "View Raw", "target_id": "1" },
        })),
    )
    .await;

    assert_eq!(status, StatusCode::NO_CONTENT);

    let created = next_text(&mut gateway).await;
    let succeeded = next_text(&mut gateway).await;
    let reply = next_text(&mut gateway).await;

    assert_eq!(created["t"], json!("INTERACTION_CREATE"));
    assert_eq!(created["s"], json!(2));
    assert_eq!(created["d"]["nonce"], json!("42"));
    assert_eq!(succeeded["t"], json!("INTERACTION_SUCCESS"));
    assert_eq!(reply["t"], json!("MESSAGE_CREATE"));
    assert_eq!(reply["d"]["flags"], json!(64));
    assert_eq!(reply["d"]["content"], json!("```\nraw *text*\n```"));
}

#[tokio::test]
async fn resized_images_are_asked_for_at_full_size() {
    let upstream = fake_discord().await;
    let (proxy, authority) = start_proxy(&upstream).await;

    let tls = connect_through(proxy, &authority, "media.discordapp.net").await;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
        .await
        .unwrap();

    tokio::spawn(connection);

    let (status, _, body) = call(
        &mut sender,
        http::Method::GET,
        "/attachments/1/2/cat.png?ex=6&width=400&height=300&format=webp",
        None,
    )
    .await;
    let echoed: Value = serde_json::from_slice(&body).unwrap();

    assert_eq!(status, StatusCode::OK);
    assert_eq!(echoed["query"], json!("ex=6&format=webp&quality=lossless"));
}

#[tokio::test]
async fn plugin_commands_answer_from_their_own_requests() {
    let upstream = fake_discord().await;
    let (proxy, authority) = start_proxy(&upstream).await;

    let tls = connect_through(proxy, &authority, "gateway.discord.gg").await;
    let (mut gateway, _) =
        tokio_tungstenite::client_async("wss://gateway.discord.gg/?encoding=json&v=9", tls)
            .await
            .unwrap();

    assert_eq!(next_text(&mut gateway).await["t"], json!("MESSAGE_CREATE"));
    assert_eq!(next_text(&mut gateway).await["s"], json!(2));

    let rest = connect_through(proxy, &authority, "discord.com").await;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(rest))
        .await
        .unwrap();

    tokio::spawn(connection);

    let (status, _, _) = call(
        &mut sender,
        http::Method::POST,
        "/api/v9/interactions",
        Some(json!({
            "type": 2,
            "application_id": APPLICATION_ID.json(),
            "channel_id": "2",
            "nonce": "43",
            "data": { "type": 3, "name": "Fetch It", "target_id": "1" },
        })),
    )
    .await;

    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        next_text(&mut gateway).await["t"],
        json!("INTERACTION_CREATE")
    );
    assert_eq!(
        next_text(&mut gateway).await["t"],
        json!("INTERACTION_SUCCESS")
    );

    let loading = next_text(&mut gateway).await;
    let answer = next_text(&mut gateway).await;

    assert_eq!(loading["t"], json!("MESSAGE_CREATE"));
    assert_eq!(loading["d"]["flags"], json!(192));
    assert_eq!(answer["t"], json!("MESSAGE_UPDATE"));
    assert_eq!(answer["d"]["id"], loading["d"]["id"]);
    assert_eq!(answer["d"]["flags"], json!(64));
    assert_eq!(
        answer["d"]["content"],
        json!(
            "hello tester on raw *text*; web sent session headers: false, discord did: true; raw: image/gif 3"
        )
    );
}

async fn read_head(stream: &mut (impl AsyncReadExt + Unpin)) -> String {
    let mut head = Vec::new();
    let mut byte = [0];

    while !head.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).await.unwrap();
        head.push(byte[0]);
    }

    String::from_utf8(head).unwrap()
}

#[tokio::test]
async fn header_case_is_preserved_both_ways() {
    let FakeTls { authority, roots } = FakeTls::new();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream = listener.local_addr().unwrap();

    let received = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut tls = FakeTls::accept(&authority, stream).await;

        let head = read_head(&mut tls).await;

        tls.write_all(b"HTTP/1.1 200 OK\r\nX-Mixed-Case: 1\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
        tls.flush().await.unwrap();

        head
    });

    let (proxy, authority) = start_proxy_to(roots, upstream).await;

    let mut client = connect_through(proxy, &authority, "discord.com").await;

    client
        .write_all(b"GET /api/v9/gateway HTTP/1.1\r\nHost: discord.com\r\nOrigin: https://discord.com\r\nuser-agent: test\r\n\r\n")
        .await
        .unwrap();

    let response = read_head(&mut client).await;
    let request = received.await.unwrap();

    assert!(
        request.contains("\r\nOrigin: https://discord.com\r\n"),
        "{request}"
    );
    assert!(request.contains("\r\nuser-agent: test\r\n"), "{request}");
    assert!(response.contains("\r\nX-Mixed-Case: 1\r\n"), "{response}");
}

#[tokio::test]
async fn background_fetches_answer_with_dispatches_and_commands_over_the_gateway() {
    let upstream = fake_discord().await;
    let (proxy, authority) = start_proxy(&upstream).await;

    let tls = connect_through(proxy, &authority, "gateway.discord.gg").await;
    let (mut gateway, _) =
        tokio_tungstenite::client_async("wss://gateway.discord.gg/?encoding=json&v=9", tls)
            .await
            .unwrap();

    assert_eq!(next_text(&mut gateway).await["t"], json!("MESSAGE_CREATE"));
    assert_eq!(next_text(&mut gateway).await["s"], json!(2));

    let identify = json!({ "op": 2, "d": { "token": "t", "properties": {} } });

    gateway
        .send(Message::Text(identify.to_string().into()))
        .await
        .unwrap();

    assert_eq!(next_text(&mut gateway).await["t"], json!("ECHO"));

    let presence = json!({ "op": 3, "d": { "status": "background", "since": 0, "activities": [], "afk": false } });

    gateway
        .send(Message::Text(presence.to_string().into()))
        .await
        .unwrap();

    let pushed = next_text(&mut gateway).await;
    let echoed = next_text(&mut gateway).await;

    assert_eq!(pushed["t"], json!("BACKGROUND_GREETING"));
    assert_eq!(pushed["d"]["greeting"], json!("hello"));
    assert_eq!(echoed["t"], json!("ECHO"));
    assert_eq!(echoed["d"]["op"], json!(3));
    assert_eq!(echoed["d"]["d"]["status"], json!("injected"));

    let timer =
        json!({ "op": 3, "d": { "status": "timer", "since": 0, "activities": [], "afk": false } });

    gateway
        .send(Message::Text(timer.to_string().into()))
        .await
        .unwrap();

    let fired = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let next = next_text(&mut gateway).await;

            if next["t"] == json!("ECHO") && next["d"]["d"]["status"] == json!("timer-fired") {
                break next;
            }
        }
    })
    .await
    .expect("the timer hook fired");

    assert_eq!(fired["d"]["d"]["status"], json!("timer-fired"));
}

#[tokio::test]
async fn request_hooks_answer_from_their_own_requests() {
    let upstream = fake_discord().await;
    let (proxy, authority) = start_proxy(&upstream).await;

    let rest = connect_through(proxy, &authority, "discord.com").await;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(rest))
        .await
        .unwrap();

    tokio::spawn(connection);

    let (answered_status, _, answered) = call(
        &mut sender,
        http::Method::GET,
        "/api/v9/gifs/search?q=cute+cats&media_format=tinywebp",
        None,
    )
    .await;
    let (_, _, passed) = call(
        &mut sender,
        http::Method::GET,
        "/api/v9/gifs/search?q=pass",
        None,
    )
    .await;

    let (_, image_headers, image) = call(
        &mut sender,
        http::Method::GET,
        "/api/v9/gifs/search?q=bytes",
        None,
    )
    .await;

    let answered: Value = serde_json::from_slice(&answered).unwrap();
    let passed: Value = serde_json::from_slice(&passed).unwrap();

    assert_eq!(image_headers[header::CONTENT_TYPE], "image/png");
    assert_eq!(&image[..], &[0x89, b'P', b'N', b'G']);

    assert_eq!(answered_status, StatusCode::OK);
    assert_eq!(
        answered,
        json!({ "q": "cute cats", "greeting": "hello", "username": "tester" })
    );
    assert_eq!(passed, json!({ "unexpected": "/api/v9/gifs/search" }));

    let (_, _, steps) = call(
        &mut sender,
        http::Method::GET,
        "/api/v9/gifs/search?q=store",
        None,
    )
    .await;
    let steps: Value = serde_json::from_slice(&steps).unwrap();

    assert_eq!(
        steps,
        json!([
            { "status": 200, "bytes": 0, "json": null },
            { "status": 200, "bytes": steps[1]["bytes"], "json": { "greeting": "hello", "super_properties": null } },
            { "error": "`../escape` is not a name a plugin's file can have" },
            { "status": 204, "bytes": 0, "json": null },
        ])
    );
}

async fn tunnel(proxy: SocketAddr, destination: &str) -> TcpStream {
    let mut tcp = TcpStream::connect(proxy).await.unwrap();
    let request = format!("CONNECT {destination} HTTP/1.1\r\nHost: {destination}\r\n\r\n");

    tcp.write_all(request.as_bytes()).await.unwrap();
    tcp
}

#[tokio::test]
async fn explicit_proxy_runs_plugins_on_rest_and_gateway_connections() {
    let upstream = fake_discord().await;
    let (proxy, authority) = bind_proxy(upstream.roots, upstream.address).await;
    let address = proxy.local_addr().unwrap();

    tokio::spawn(proxy.run_connect(|_| true));

    let mut rest = tunnel(address, "Discord.com:443").await;

    assert!(read_head(&mut rest).await.starts_with("HTTP/1.1 200"));

    let tls = tls_to(rest, &authority, "discord.com").await.unwrap();
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
        .await
        .unwrap();

    tokio::spawn(connection);

    let (status, _, _) = call(
        &mut sender,
        http::Method::POST,
        "/api/v9/channels/1/typing",
        None,
    )
    .await;

    assert_eq!(status, StatusCode::NO_CONTENT);

    let mut gateway = tunnel(address, "gateway.discord.gg:443").await;

    assert!(read_head(&mut gateway).await.starts_with("HTTP/1.1 200"));

    let tls = tls_to(gateway, &authority, "gateway.discord.gg")
        .await
        .unwrap();
    let (mut socket, _) = tokio_tungstenite::client_async(
        "wss://gateway.discord.gg/?encoding=json&v=9&compress=zstd-stream",
        tls,
    )
    .await
    .unwrap();

    assert!(socket.next().await.unwrap().unwrap().is_binary());
    assert!(upstream.gateway_queries.lock().await[0].contains("compress=zlib-stream"));
}

#[tokio::test]
async fn explicit_proxy_limits_tunnels_and_passes_other_hosts_through_unchanged() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (proxy, authority) =
        bind_proxy(RootCertStore::empty(), listener.local_addr().unwrap()).await;
    let address = proxy.local_addr().unwrap();

    tokio::spawn(proxy.run_connect(|_| true));

    let mut wrong_port = tunnel(address, "discord.com:80").await;

    assert!(read_head(&mut wrong_port).await.starts_with("HTTP/1.1 403"));

    let mut mismatch = tunnel(address, "discord.com:443").await;

    assert!(read_head(&mut mismatch).await.starts_with("HTTP/1.1 200"));
    assert!(
        tls_to(mismatch, &authority, "gateway.discord.gg")
            .await
            .is_err()
    );

    let mut client = tunnel(address, "other.example:443").await;

    assert!(read_head(&mut client).await.starts_with("HTTP/1.1 200"));

    let (mut server, _) = listener.accept().await.unwrap();
    let mut bytes = [0; 4];

    client.write_all(b"ping").await.unwrap();
    server.read_exact(&mut bytes).await.unwrap();

    assert_eq!(&bytes, b"ping");

    server.write_all(b"pong").await.unwrap();
    client.read_exact(&mut bytes).await.unwrap();

    assert_eq!(&bytes, b"pong");
}

#[tokio::test]
async fn voice_tunnels_use_the_requested_port_and_leave_voice_tls_alone() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (proxy, _) = bind_proxy(RootCertStore::empty(), listener.local_addr().unwrap()).await;
    let address = proxy.local_addr().unwrap();

    tokio::spawn(proxy.run_connect(|_| true));

    for host in [
        "region.discord.media:8443",
        "region.discord.media:443",
        "region.discord.media",
    ] {
        let mut client = tunnel(address, host).await;

        assert!(
            read_head(&mut client).await.starts_with("HTTP/1.1 200"),
            "{host}"
        );

        let (mut server, _) = listener.accept().await.unwrap();
        let mut bytes = [0; 5];

        client.write_all(b"voice").await.unwrap();
        server.read_exact(&mut bytes).await.unwrap();

        assert_eq!(&bytes, b"voice");
    }

    for host in [
        "other.example:8443",
        "discord.media.example:8443",
        "region.discord.media:0",
    ] {
        let mut client = tunnel(address, host).await;

        assert!(
            read_head(&mut client).await.starts_with("HTTP/1.1 403"),
            "{host}"
        );
    }
}

#[tokio::test]
async fn explicit_proxy_connects_to_the_advertised_voice_port() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let surface = Surface::from_overrides(&SurfaceOverrides {
        voice_hosts: Some(vec!["127.0.0.1".into()]),
        ..SurfaceOverrides::default()
    })
    .unwrap();
    let proxy = Proxy::bind(
        "127.0.0.1:0".parse().unwrap(),
        CertificateAuthority::ephemeral(surface.certificate_domains()).unwrap(),
        Upstream::public(Resolver::System),
        PluginHost::new(Vec::new()),
        Box::new(SessionOnlySettings),
        surface,
    )
    .await
    .unwrap();
    let address = proxy.local_addr().unwrap();

    tokio::spawn(proxy.run_connect(|_| true));

    let mut client = tunnel(address, &listener.local_addr().unwrap().to_string()).await;

    assert!(read_head(&mut client).await.starts_with("HTTP/1.1 200"));

    let (mut server, _) = listener.accept().await.unwrap();
    let mut bytes = [0; 5];

    server.write_all(b"voice").await.unwrap();
    client.read_exact(&mut bytes).await.unwrap();

    assert_eq!(&bytes, b"voice");
}

struct RecordingEnabledStore(mpsc::UnboundedSender<(String, bool)>);

impl SettingsStore for RecordingEnabledStore {
    fn save(&self, change: SettingsChange<'_>) -> Result<(), StoreError> {
        if let SettingsChange::Enabled { plugin, enabled } = change {
            let _ = self.0.send((plugin.to_owned(), enabled));
        }

        Ok(())
    }
}

#[tokio::test]
async fn silent_messages_one_send_turns_itself_off_and_persists() {
    let upstream = fake_discord().await;
    let surface = Surface::default();
    let authority = CertificateAuthority::ephemeral(surface.certificate_domains()).unwrap();
    let authority_certificate = authority.certificate_der().clone();
    let plugins = PluginHost::new(vec![enabled(
        Box::new(vibecord_plugins::SilentMessages::default()),
        json!({ "one_send": true }),
    )]);
    let (saved_tx, mut saved_rx) = mpsc::unbounded_channel();

    let proxy = Proxy::bind(
        "127.0.0.1:0".parse().unwrap(),
        authority,
        Upstream::new(upstream.roots.clone(), Resolver::Fixed(upstream.address)),
        plugins,
        Box::new(RecordingEnabledStore(saved_tx)),
        surface,
    )
    .await
    .unwrap();
    let address = proxy.local_addr().unwrap();
    let control = proxy.control(
        About {
            version: "0.0.0".to_owned(),
            inject: false,
            config_file: PathBuf::from("config.toml"),
            data_dir: PathBuf::from("data"),
            sync: Arc::new(NoSync),
        },
        Arc::new(NoUpdates),
    );

    tokio::spawn(proxy.run());

    let tls = connect_through(address, &authority_certificate, "discord.com").await;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
        .await
        .unwrap();

    tokio::spawn(connection);

    let (first_status, _, first_body) = call(
        &mut sender,
        http::Method::POST,
        "/api/v9/channels/2/messages",
        Some(json!({ "content": "first" })),
    )
    .await;
    let (second_status, _, second_body) = call(
        &mut sender,
        http::Method::POST,
        "/api/v9/channels/2/messages",
        Some(json!({ "content": "second" })),
    )
    .await;

    let first = serde_json::from_slice::<Value>(&first_body).unwrap();
    let second = serde_json::from_slice::<Value>(&second_body).unwrap();

    assert_eq!(first_status, StatusCode::OK);
    assert_eq!(second_status, StatusCode::OK);
    assert_eq!(first["flags"], json!(4096));
    assert!(second.get("flags").is_none());

    let saved = tokio::time::timeout(Duration::from_secs(5), saved_rx.recv())
        .await
        .unwrap();

    assert_eq!(saved, Some(("silent-messages".to_owned(), false)));

    let ControlResponse::Plugins { plugins } = control.request(ControlRequest::List) else {
        panic!("expected plugin list");
    };
    let silent = plugins
        .iter()
        .find(|plugin| plugin.id == "silent-messages")
        .unwrap();

    assert!(!silent.enabled);
}
