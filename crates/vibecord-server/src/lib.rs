pub mod config;
pub mod logins;
pub mod oauth;
pub mod routes;
pub mod store;

use std::{
    io,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
};

use hyper::{server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use rustls::{
    ServerConfig as TlsServerConfig,
    pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tracing::{debug, info};
use vibecord_sync::{HttpError, HttpsClient};

use crate::{
    config::{ConfigError, ServerConfig, TlsConfig},
    logins::Logins,
    oauth::Discord,
    routes::App,
    store::{Store, StoreError},
};

#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("building the HTTPS client for Discord failed")]
    Client(#[source] HttpError),
    #[error("reading the TLS certificate chain {path} failed")]
    Certificate {
        path: PathBuf,
        #[source]
        source: rustls::pki_types::pem::Error,
    },
    #[error("reading the TLS private key {path} failed")]
    PrivateKey {
        path: PathBuf,
        #[source]
        source: rustls::pki_types::pem::Error,
    },
    #[error("the TLS certificate and key do not make a server configuration")]
    Tls(#[source] rustls::Error),
    #[error("listening on {address} failed")]
    Bind {
        address: SocketAddr,
        #[source]
        source: io::Error,
    },
}

fn acceptor(tls: &TlsConfig) -> Result<TlsAcceptor, ServerError> {
    let certificates = CertificateDer::pem_file_iter(&tls.certificate)
        .and_then(|certificates| certificates.collect::<Result<Vec<_>, _>>())
        .map_err(|source| ServerError::Certificate {
            path: tls.certificate.clone(),
            source,
        })?;
    let key = PrivateKeyDer::from_pem_file(&tls.private_key).map_err(|source| {
        ServerError::PrivateKey {
            path: tls.private_key.clone(),
            source,
        }
    })?;

    let mut config =
        TlsServerConfig::builder_with_provider(Arc::new(rustls_graviola::default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(ServerError::Tls)?
            .with_no_client_auth()
            .with_single_cert(certificates, key)
            .map_err(ServerError::Tls)?;

    config.alpn_protocols = vec![b"http/1.1".to_vec()];

    Ok(TlsAcceptor::from(Arc::new(config)))
}

pub async fn serve(config_path: &Path) -> Result<(), ServerError> {
    let config = ServerConfig::load(config_path)?;
    let secret = config.client_secret()?;
    let store = Store::open(&config.data_dir)?;
    let client = HttpsClient::new().map_err(ServerError::Client)?;
    let tls = config.tls.as_ref().map(acceptor).transpose()?;
    let listener = TcpListener::bind(config.listen)
        .await
        .map_err(|source| ServerError::Bind {
            address: config.listen,
            source,
        })?;

    let app = Arc::new(App {
        discord: Discord::new(client, &config, secret),
        store,
        logins: Logins::default(),
        config,
    });

    info!(
        address = %app.config.listen,
        tls = tls.is_some(),
        public_url = %app.config.public_url,
        "vibecord-server is listening"
    );

    accept(listener, app, tls).await
}

pub async fn accept(listener: TcpListener, app: Arc<App>, tls: Option<TlsAcceptor>) -> ! {
    loop {
        let (stream, peer) = match listener.accept().await {
            Ok(accepted) => accepted,

            Err(error) => {
                debug!(%error, "accepting a connection failed");
                continue;
            }
        };
        let app = Arc::clone(&app);
        let tls = tls.clone();

        tokio::spawn(async move {
            let service = service_fn(move |request| Arc::clone(&app).handle(request));
            let served = match tls {
                Some(tls) => match tls.accept(stream).await {
                    Ok(stream) => {
                        http1::Builder::new()
                            .serve_connection(TokioIo::new(stream), service)
                            .await
                    }

                    Err(error) => {
                        debug!(%peer, %error, "a TLS handshake failed");
                        return;
                    }
                },

                None => {
                    http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), service)
                        .await
                }
            };

            if let Err(error) = served {
                debug!(%peer, %error, "a connection ended with an error");
            }
        });
    }
}

#[cfg(test)]
mod flow {
    use std::convert::Infallible;

    use bytes::Bytes;
    use http::{Method, Request, Response};
    use http_body_util::Full;
    use hyper::body::Incoming;
    use serde_json::json;
    use vibecord_sync::{
        Contents, DeviceList, KdfParams, NameRequest, Outgoing, SealedName, StoreRequest, Stored,
        TokenAnswer, TokenRequest, challenge_of, open, seal,
    };

    use super::*;

    const USER: &str = "123456789012345678";
    const VERIFIER: &str = "a-verifier-only-the-cli-knows-0123456789abc";

    async fn fake_discord(request: Request<Incoming>) -> Result<Response<Full<Bytes>>, Infallible> {
        let body = match request.uri().path() {
            "/api/oauth2/token" => json!({ "access_token": "discord-access" }),
            "/api/users/@me" => json!({ "id": USER, "username": "someone" }),
            _ => json!({}),
        };

        Ok(Response::new(Full::new(Bytes::from(body.to_string()))))
    }

    async fn spawn_discord() -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();

        tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();

                tokio::spawn(
                    http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), service_fn(fake_discord)),
                );
            }
        });

        address
    }

    fn text(response: &vibecord_sync::Incoming) -> String {
        String::from_utf8(response.body.clone()).unwrap()
    }

    #[tokio::test]
    async fn a_login_stores_and_returns_only_ciphertext() {
        let discord = spawn_discord().await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let root = std::env::temp_dir().join(format!(
            "vibecord-server-flow-{}",
            vibecord_sync::random_token().unwrap()
        ));
        let config = ServerConfig::parse(
            Path::new("flow.toml"),
            &format!(
                r#"
                listen = "{address}"
                public_url = "http://{address}"
                data_dir = {}
                allowed_users = ["{USER}"]

                [discord]
                client_id = "42"
                client_secret_file = "/nonexistent"
                api = "http://{discord}/api"
                authorize_url = "http://{discord}/authorize"
                "#,
                toml::Value::String(root.display().to_string())
            ),
        )
        .unwrap();
        let client = HttpsClient::new().unwrap();

        let app = Arc::new(App {
            discord: Discord::new(client.clone(), &config, "secret".into()),
            store: Store::open(&root).unwrap(),
            logins: Logins::default(),
            config,
        });

        tokio::spawn(accept(listener, app, None));

        let base = format!("http://{address}");
        let started = client
            .send(Outgoing::new(
                Method::GET,
                format!(
                    "{base}/v1/login?port=40123&state=state-from-the-cli-0001&challenge={}",
                    challenge_of(VERIFIER)
                ),
            ))
            .await
            .unwrap();

        assert_eq!(started.status, 302);

        let raw = TcpStreamProbe::get(
            address,
            "/v1/login?port=40123&state=state-from-the-cli-0001&challenge=".to_owned()
                + &challenge_of(VERIFIER),
        )
        .await;
        let server_state = raw
            .split("state=")
            .nth(1)
            .unwrap()
            .split(['&', '\r', '\n'])
            .next()
            .unwrap()
            .to_owned();

        let callback = TcpStreamProbe::get(
            address,
            format!("/v1/oauth/callback?code=from-discord&state={server_state}"),
        )
        .await;
        let back = callback
            .lines()
            .find_map(|line| line.strip_prefix("location: "))
            .unwrap()
            .to_owned();

        assert!(back.starts_with("http://127.0.0.1:40123/callback?code="));
        assert!(back.ends_with("&state=state-from-the-cli-0001"));

        let code = back
            .split("code=")
            .nth(1)
            .unwrap()
            .split('&')
            .next()
            .unwrap();
        let wrong = client
            .send(
                Outgoing::new(Method::POST, format!("{base}/v1/token")).json(&TokenRequest {
                    code: code.to_owned(),
                    verifier: "someone-else".into(),
                }),
            )
            .await
            .unwrap();

        assert_eq!(wrong.status, 400);

        let redo = TcpStreamProbe::get(
            address,
            "/v1/login?port=40123&state=state-from-the-cli-0001&challenge=".to_owned()
                + &challenge_of(VERIFIER),
        )
        .await;
        let redo_state = redo
            .split("state=")
            .nth(1)
            .unwrap()
            .split(['&', '\r', '\n'])
            .next()
            .unwrap()
            .to_owned();
        let redo_back = TcpStreamProbe::get(
            address,
            format!("/v1/oauth/callback?code=x&state={redo_state}"),
        )
        .await;
        let code = redo_back
            .split("code=")
            .nth(1)
            .unwrap()
            .split('&')
            .next()
            .unwrap()
            .to_owned();

        let answer: TokenAnswer = client
            .send(
                Outgoing::new(Method::POST, format!("{base}/v1/token")).json(&TokenRequest {
                    code,
                    verifier: VERIFIER.into(),
                }),
            )
            .await
            .unwrap()
            .json()
            .unwrap();

        assert_eq!(answer.user_id, USER);

        let kdf = KdfParams {
            memory_kib: 64,
            iterations: 1,
            ..KdfParams::fresh().unwrap()
        };
        let key = kdf.derive("passphrase").unwrap();
        let contents = Contents {
            generation: 1,
            written_at_ms: 0,
            plugins: serde_json::from_value(json!({ "read-all": { "enabled": true } })).unwrap(),
            documents: Default::default(),
        };

        let envelope = seal(&key, &kdf, USER, &contents).unwrap();
        let settings = format!("{base}/v1/settings");

        let unsigned = client
            .send(Outgoing::new(Method::GET, &settings))
            .await
            .unwrap();
        let first = client
            .send(
                Outgoing::new(Method::PUT, &settings)
                    .bearer(&answer.token)
                    .json(&StoreRequest {
                        if_revision: 0,
                        envelope: envelope.clone(),
                    }),
            )
            .await
            .unwrap();
        let stale = client
            .send(
                Outgoing::new(Method::PUT, &settings)
                    .bearer(&answer.token)
                    .json(&StoreRequest {
                        if_revision: 0,
                        envelope: envelope.clone(),
                    }),
            )
            .await
            .unwrap();
        let stored: Stored = client
            .send(Outgoing::new(Method::GET, &settings).bearer(&answer.token))
            .await
            .unwrap()
            .json()
            .unwrap();

        assert_eq!(unsigned.status, 401);
        assert_eq!(first.status, 200);
        assert_eq!(stale.status, 409);
        assert_eq!(stored.revision, 1);
        assert_eq!(
            open(&key, USER, &stored.envelope.unwrap()).unwrap(),
            contents
        );

        let on_disk = std::fs::read_to_string(root.join(format!("accounts/{USER}.json"))).unwrap();

        assert!(!on_disk.contains("read-all"));
        assert!(
            !std::fs::read_to_string(root.join("tokens.json"))
                .unwrap()
                .contains(&answer.token)
        );

        let signed_out = client
            .send(Outgoing::new(Method::DELETE, format!("{base}/v1/token")).bearer(&answer.token))
            .await
            .unwrap();
        let after = client
            .send(Outgoing::new(Method::GET, &settings).bearer(&answer.token))
            .await
            .unwrap();

        assert_eq!(signed_out.status, 204);
        assert_eq!(after.status, 401);
        assert_eq!(text(&after), r#"{"error":"invalid_token"}"#);
        assert!(started.body.is_empty());

        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn device_routes_stay_inside_the_account_of_a_live_token() {
        const OTHER: &str = "223456789012345678";

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let root = std::env::temp_dir().join(format!(
            "vibecord-server-devices-{}",
            vibecord_sync::random_token().unwrap()
        ));
        let config = ServerConfig::parse(
            Path::new("devices.toml"),
            &format!(
                r#"
                listen = "{address}"
                public_url = "http://{address}"
                data_dir = {}
                allowed_users = ["{USER}", "{OTHER}"]

                [discord]
                client_id = "42"
                client_secret_file = "/nonexistent"
                "#,
                toml::Value::String(root.display().to_string())
            ),
        )
        .unwrap();
        let client = HttpsClient::new().unwrap();
        let store = Store::open(&root).unwrap();

        let mine = store.add_token("mine", USER).unwrap();
        let lost = store.add_token("lost", USER).unwrap();
        let foreign = store.add_token("foreign", OTHER).unwrap();

        let app = Arc::new(App {
            discord: Discord::new(client.clone(), &config, "secret".into()),
            store,
            logins: Logins::default(),
            config,
        });

        tokio::spawn(accept(listener, Arc::clone(&app), None));

        let base = format!("http://{address}/v1/devices");
        let sealed = |ciphertext: &str| NameRequest {
            name: SealedName {
                nonce: "AAAA".into(),
                ciphertext: ciphertext.into(),
            },
        };
        let named = |device: &str, name: NameRequest| {
            client.send(
                Outgoing::new(Method::PUT, format!("{base}/{device}/name"))
                    .bearer("mine")
                    .json(&name),
            )
        };
        let revoked = |device: &str| {
            client.send(Outgoing::new(Method::DELETE, format!("{base}/{device}")).bearer("mine"))
        };

        let unsigned = client
            .send(Outgoing::new(Method::GET, &base))
            .await
            .unwrap();

        assert_eq!(unsigned.status, 401);
        assert_eq!(named(&lost, sealed("AAAA")).await.unwrap().status, 204);
        assert_eq!(
            named(&lost, sealed(&"A".repeat(1024)))
                .await
                .unwrap()
                .status,
            400
        );
        assert_eq!(
            named(&lost, sealed(&"A".repeat(8192)))
                .await
                .unwrap()
                .status,
            400
        );
        assert_eq!(named(&foreign, sealed("AAAA")).await.unwrap().status, 404);

        let listing = client
            .send(Outgoing::new(Method::GET, &base).bearer("mine"))
            .await
            .unwrap();
        let listed = listing.json::<DeviceList>().unwrap().devices;

        assert_eq!(listed.len(), 2);
        assert_eq!(listed[1].name, Some(sealed("AAAA").name));
        assert!(!text(&listing).contains(&foreign) && !text(&listing).contains("hash"));

        let other_account = revoked(&foreign).await.unwrap();
        let unknown = revoked("0123456789abcdef").await.unwrap();
        let own = revoked(&mine).await.unwrap();

        assert_eq!(other_account.status, 404);
        assert_eq!(
            (unknown.status, &unknown.body),
            (other_account.status, &other_account.body)
        );
        assert_eq!(
            (own.status, text(&own).as_str()),
            (409, r#"{"error":"own_device"}"#)
        );

        let mut slow = tokio::net::TcpStream::connect(address).await.unwrap();
        let body = serde_json::to_string(&sealed("BBBB")).unwrap();

        tokio::io::AsyncWriteExt::write_all(
            &mut slow,
            format!(
                "PUT /v1/devices/{mine}/name HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer lost\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        assert_eq!(revoked(&lost).await.unwrap().status, 204);

        let mut answer = String::new();

        tokio::io::AsyncWriteExt::write_all(&mut slow, body.as_bytes())
            .await
            .unwrap();
        tokio::io::AsyncReadExt::read_to_string(&mut slow, &mut answer)
            .await
            .unwrap();

        assert!(answer.starts_with("HTTP/1.1 401"));
        assert!(app.store.signed_in("foreign").unwrap().is_some());

        std::fs::remove_dir_all(root).unwrap();
    }

    struct TcpStreamProbe;

    impl TcpStreamProbe {
        async fn get(address: SocketAddr, path: impl AsRef<str>) -> String {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};

            let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
            let request = format!(
                "GET {} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n",
                path.as_ref()
            );

            stream.write_all(request.as_bytes()).await.unwrap();

            let mut answer = String::new();

            stream.read_to_string(&mut answer).await.unwrap();
            answer
        }
    }
}
