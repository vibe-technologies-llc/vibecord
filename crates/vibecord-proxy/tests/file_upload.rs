use std::{
    convert::Infallible,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use http::{HeaderMap, Method, Request, Response, StatusCode, header};
use http_body_util::{BodyExt, Channel, Empty, Full, combinators::BoxBody};
use hyper::{
    body::Incoming,
    client::conn::http1::{self as client_http1, SendRequest},
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use parking_lot::Mutex;
use rustls::{
    ClientConfig, RootCertStore,
    pki_types::{CertificateDer, ServerName},
    server::Acceptor,
};
use serde_json::{Value, json};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::Semaphore,
    time::{sleep, timeout},
};
use tokio_rustls::{LazyConfigAcceptor, TlsConnector};
use vibecord_plugin_api::{Plugin, PluginSettings, UPLOAD_PATH};
use vibecord_plugins::{AnonymiseFileNames, FileUpload};
use vibecord_proxy::{
    CertificateAuthority, HostedPlugin, PluginHost, Proxy, Resolver, SessionOnlySettings, Upstream,
};
use vibecord_surface::Surface;

const MB: u64 = 1024 * 1024;
const CHUNK: usize = 1024 * 1024;
const FILE_MB: u64 = 96;
const MOST_HELD_MB: u64 = 48;
const PATIENCE: Duration = Duration::from_secs(30);
const FILE_HOST: &str = "files.example:8443";

type ClientBody = BoxBody<Bytes, Infallible>;

struct World {
    may_read: Semaphore,
    status: StatusCode,
    received: AtomicU64,
    intact: AtomicBool,
    aborted: AtomicBool,
    uploads: Mutex<Vec<(Method, String, HeaderMap)>>,
    discord: Mutex<Vec<(String, Value)>>,
}

impl World {
    fn new(status: StatusCode, readable: usize) -> Arc<Self> {
        Arc::new(Self {
            may_read: Semaphore::new(readable),
            status,
            received: AtomicU64::new(0),
            intact: AtomicBool::new(true),
            aborted: AtomicBool::new(false),
            uploads: Mutex::new(Vec::new()),
            discord: Mutex::new(Vec::new()),
        })
    }

    async fn serve(self: Arc<Self>, request: Request<Incoming>) -> Response<Full<Bytes>> {
        let host = request.headers()[header::HOST].to_str().unwrap().to_owned();
        let path = request.uri().path().to_owned();

        if host == "discord.com" {
            let body = request.into_body().collect().await.unwrap().to_bytes();
            let body = serde_json::from_slice(&body).unwrap_or_default();
            let answer = Bytes::from(Value::to_string(&body));

            self.discord.lock().push((path, body));

            return Response::builder()
                .header(header::CONTENT_TYPE, "application/json")
                .body(Full::new(answer))
                .unwrap();
        }

        self.uploads.lock().push((
            request.method().clone(),
            format!("{host}{path}"),
            request.headers().clone(),
        ));

        let mut body = request.into_body();

        loop {
            let _ = self.may_read.acquire().await.unwrap();

            match body.frame().await {
                Some(Ok(frame)) => {
                    let data = frame.into_data().unwrap_or_default();

                    if data.iter().any(|byte| *byte != 7) {
                        self.intact.store(false, Ordering::SeqCst);
                    }

                    self.received.fetch_add(data.len() as u64, Ordering::SeqCst);
                }

                Some(Err(_)) => {
                    self.aborted.store(true, Ordering::SeqCst);
                    break;
                }

                None => break,
            }
        }

        Response::builder()
            .status(self.status)
            .body(Full::default())
            .unwrap()
    }
}

async fn fake_servers(world: &Arc<World>) -> (SocketAddr, RootCertStore) {
    let authority =
        CertificateAuthority::ephemeral(vec!["discord.com".into(), "files.example".into()])
            .unwrap();
    let mut roots = RootCertStore::empty();

    roots.add(authority.certificate_der().clone()).unwrap();

    let authority = Arc::new(authority);
    let world = Arc::clone(world);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();

    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let authority = Arc::clone(&authority);
            let world = Arc::clone(&world);

            tokio::spawn(async move {
                let start = LazyConfigAcceptor::new(Acceptor::default(), stream)
                    .await
                    .unwrap();
                let host = start.client_hello().server_name().unwrap().to_owned();

                let tls = start
                    .into_stream(authority.server_config(&host).unwrap())
                    .await
                    .unwrap();

                serve_http(tls, world).await;
            });
        }
    });

    (address, roots)
}

async fn serve_http(
    stream: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    world: Arc<World>,
) {
    let service = service_fn(move |request| {
        let world = Arc::clone(&world);

        async move { Ok::<_, Infallible>(world.serve(request).await) }
    });

    let _ = hyper::server::conn::http1::Builder::new()
        .serve_connection(TokioIo::new(stream), service)
        .await;
}

fn hosted(plugin: Box<dyn Plugin>, overrides: Value) -> HostedPlugin {
    HostedPlugin {
        settings: PluginSettings::resolve(plugin.meta().settings, overrides.as_object().unwrap())
            .unwrap(),
        plugin,
        enabled: true,
    }
}

struct Client {
    proxy: SocketAddr,
    authority: CertificateDer<'static>,
}

impl Client {
    async fn through_proxy(world: &Arc<World>, settings: Value) -> Self {
        let (upstream, roots) = fake_servers(world).await;
        let surface = Surface::default();
        let authority = CertificateAuthority::ephemeral(surface.certificate_domains()).unwrap();
        let certificate = authority.certificate_der().clone();

        let plugins = PluginHost::new(vec![
            hosted(Box::new(AnonymiseFileNames::default()), json!({})),
            hosted(Box::new(FileUpload::default()), settings),
        ]);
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
        let address = proxy.local_addr().unwrap();

        tokio::spawn(proxy.run());

        Self {
            proxy: address,
            authority: certificate,
        }
    }

    async fn connect(&self) -> (SendRequest<ClientBody>, tokio::task::JoinHandle<()>) {
        let mut roots = RootCertStore::empty();

        roots.add(self.authority.clone()).unwrap();

        let provider = Arc::new(rustls_graviola::default_provider());
        let config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let tcp = TcpStream::connect(self.proxy).await.unwrap();

        let tls = TlsConnector::from(Arc::new(config))
            .connect(ServerName::try_from("discord.com").unwrap(), tcp)
            .await
            .unwrap();
        let (sender, connection) = client_http1::handshake(TokioIo::new(tls)).await.unwrap();

        let driver = tokio::spawn(async move {
            let _ = connection.await;
        });

        (sender, driver)
    }

    async fn post(&self, route: &str, body: Value) -> (StatusCode, Value) {
        let (mut sender, _driver) = self.connect().await;
        let request = Request::post(format!("/api/v9/channels/2/{route}"))
            .header(header::HOST, "discord.com")
            .header(header::AUTHORIZATION, "discord-session")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Full::new(Bytes::from(body.to_string())).boxed())
            .unwrap();

        let response = sender.send_request(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();

        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    async fn attach(&self, size: u64) -> Value {
        let (status, slots) = self
            .post(
                "attachments",
                json!({ "files": [{ "id": "0", "filename": "my film.json", "file_size": size }] }),
            )
            .await;

        assert_eq!(status, StatusCode::OK);

        slots["attachments"][0].clone()
    }

    async fn send(&self, slot: &Value) -> (StatusCode, Value) {
        self.post(
            "messages",
            json!({
                "content": "look",
                "attachments": [{ "id": "0", "filename": "my film.json", "uploaded_filename": slot["upload_filename"] }],
            }),
        )
        .await
    }
}

fn put(slot: &Value, length: u64, body: ClientBody) -> Request<ClientBody> {
    let path = slot["upload_url"]
        .as_str()
        .unwrap()
        .strip_prefix("https://discord.com")
        .unwrap();

    Request::put(path)
        .header(header::HOST, "discord.com")
        .header(header::AUTHORIZATION, "discord-session")
        .header(header::COOKIE, "discord=cookie")
        .header("X-Super-Properties", "e30=")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CONTENT_LENGTH, length)
        .body(body)
        .unwrap()
}

fn feed(megabytes: u64) -> (ClientBody, Arc<AtomicU64>) {
    let (mut sender, body) = Channel::<Bytes, Infallible>::new(1);
    let fed = Arc::new(AtomicU64::new(0));
    let counted = Arc::clone(&fed);

    tokio::spawn(async move {
        let chunk = Bytes::from(vec![7; CHUNK]);

        for _ in 0..megabytes {
            if sender.send_data(chunk.clone()).await.is_err() {
                break;
            }

            counted.fetch_add(CHUNK as u64, Ordering::SeqCst);
        }
    });

    (body.boxed(), fed)
}

async fn settled(count: &AtomicU64) -> u64 {
    let mut last = count.load(Ordering::SeqCst);

    loop {
        sleep(Duration::from_millis(400)).await;

        let now = count.load(Ordering::SeqCst);

        if now == last && now > 0 {
            return now;
        }

        last = now;
    }
}

fn webdav() -> Value {
    json!({
        "service": "webdav",
        "address": format!("https://{FILE_HOST}/me"),
        "public_url": "https://pub.example/f",
        "password": "pass",
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_large_file_is_streamed_to_the_host_and_sent_as_its_link() {
    let world = World::new(StatusCode::CREATED, 0);
    let client = Client::through_proxy(&world, webdav()).await;
    let slot = client.attach(FILE_MB * MB).await;
    let (body, fed) = feed(FILE_MB);
    let (mut sender, _driver) = client.connect().await;

    let answer = tokio::spawn(sender.send_request(put(&slot, FILE_MB * MB, body)));
    let held = timeout(PATIENCE, settled(&fed)).await.unwrap();
    let (early, _) = client.send(&slot).await;

    assert!(held < MOST_HELD_MB * MB, "{held} bytes were taken in");
    assert_eq!(early, StatusCode::BAD_REQUEST);

    world.may_read.add_permits(1);

    let answer = timeout(PATIENCE, answer).await.unwrap().unwrap().unwrap();

    assert_eq!(answer.status(), StatusCode::OK);
    assert_eq!(world.received.load(Ordering::SeqCst), FILE_MB * MB);
    assert!(world.intact.load(Ordering::SeqCst));

    let (method, target, headers) = world.uploads.lock().remove(0);
    let stored = target
        .strip_prefix(&format!("{FILE_HOST}/me/"))
        .unwrap()
        .to_owned();
    let mut names: Vec<_> = headers.keys().map(http::HeaderName::as_str).collect();

    names.sort_unstable();

    assert_eq!(method, Method::PUT);
    assert!(stored.ends_with(".json") && !stored.contains("film"));
    assert_eq!(headers[header::AUTHORIZATION], "Basic OnBhc3M=");
    assert_eq!(
        names,
        [
            "accept-encoding",
            "authorization",
            "content-length",
            "content-type",
            "host",
            "user-agent"
        ]
    );

    let (status, sent) = client.send(&slot).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        sent,
        json!({ "content": format!("look\nhttps://pub.example/f/{stored}") })
    );

    let discord = world.discord.lock();

    assert_eq!(discord.len(), 1);
    assert_eq!(discord[0].0, "/api/v9/channels/2/messages");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_that_refuses_fails_the_upload_and_the_message() {
    let world = World::new(StatusCode::INSUFFICIENT_STORAGE, 1);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let on_this_machine = Arc::clone(&world);

    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();

            tokio::spawn(serve_http(stream, Arc::clone(&on_this_machine)));
        }
    });

    let client = Client::through_proxy(
        &world,
        json!({ "address": format!("http://127.0.0.1:{port}"), "token": "t" }),
    )
    .await;
    let slot = client.attach(MB).await;
    let (body, _) = feed(1);
    let (mut sender, _driver) = client.connect().await;

    let answer = sender.send_request(put(&slot, MB, body)).await.unwrap();
    let (status, refusal) = client.send(&slot).await;

    assert_eq!(answer.status(), StatusCode::BAD_GATEWAY);
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(refusal["message"].as_str().unwrap().contains("your host"));

    let (method, target, headers) = world.uploads.lock().remove(0);

    assert_eq!(method, Method::POST);
    assert_eq!(target, format!("127.0.0.1:{port}/api/upload"));
    assert!(
        headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("multipart/form-data; boundary=")
    );
    assert_eq!(
        headers[header::CONTENT_LENGTH]
            .to_str()
            .unwrap()
            .parse::<u64>()
            .unwrap(),
        world.received.load(Ordering::SeqCst)
    );
    assert!(world.discord.lock().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_that_disconnects_aborts_the_upload() {
    let world = World::new(StatusCode::CREATED, 1);
    let client = Client::through_proxy(&world, webdav()).await;
    let slot = client.attach(4 * MB).await;
    let (body, _) = feed(1);
    let (mut sender, driver) = client.connect().await;

    let answer = tokio::spawn(sender.send_request(put(&slot, 4 * MB, body)));

    timeout(PATIENCE, async {
        while world.received.load(Ordering::SeqCst) == 0 {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    driver.abort();
    answer.abort();
    timeout(PATIENCE, async {
        while !world.aborted.load(Ordering::SeqCst) {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();

    let (status, _) = client.send(&slot).await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(world.discord.lock().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn upload_paths_never_reach_discord_even_unclaimed() {
    let world = World::new(StatusCode::CREATED, 1);
    let client = Client::through_proxy(&world, json!({})).await;
    let slot = json!({ "upload_url": format!("https://discord.com{UPLOAD_PATH}unknown") });
    let (mut sender, _driver) = client.connect().await;

    let unknown = sender
        .send_request(put(&slot, 0, Empty::new().boxed()))
        .await
        .unwrap();
    let mut partial = put(&slot, 0, Empty::new().boxed());

    partial
        .headers_mut()
        .insert(header::CONTENT_RANGE, "bytes 0-0/9".parse().unwrap());

    let (mut sender, _driver) = client.connect().await;
    let partial = sender.send_request(partial).await.unwrap();

    assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
    assert_eq!(partial.status(), StatusCode::BAD_REQUEST);
    assert!(world.discord.lock().is_empty() && world.uploads.lock().is_empty());
}
