mod app;
mod authority;
mod background;
mod codec;
mod control;
mod crypto;
mod error;
mod etf;
mod exchange;
mod fetch;
mod gateway;
mod host;
mod signing;
mod upstream;

use std::{
    net::SocketAddr,
    path::Path,
    sync::{Arc, atomic::AtomicBool},
};

use parking_lot::Mutex;
use tokio::{net::TcpListener, sync::mpsc};
use tracing::{debug, info};
use vibecord_surface::Surface;

pub use self::{
    app::{
        APPLICATION_ID, Answer, App, Interaction, Pending, SessionOnlySettings, SettingsChange,
        SettingsStore, StoreError,
    },
    authority::{AuthorityError, CertificateAuthority},
    codec::{GatewayEncoder, ZlibInflater},
    control::{About, ControlServer, ControlSocketError},
    crypto::missing_cpu_features,
    error::ProxyError,
    etf::{EtfError, EtfKeys, decode_etf, encode_etf},
    gateway::{GatewayEncoding, GatewayPlan, PassthroughReason},
    host::{
        BackgroundFetch, ControlError, EffectSink, HostedPlugin, Inbound, NoEffects, Outbound,
        PluginHost, PluginState,
    },
    upstream::{Resolver, Upstream},
};

pub struct Proxy {
    listener: TcpListener,
    shared: Arc<Shared>,
}

pub(crate) struct Shared {
    pub authority: CertificateAuthority,
    pub upstream: Upstream,
    pub plugins: PluginHost,
    pub app: App,
    pub surface: Surface,
    pub upstream_inflate_failed: AtomicBool,
    pub latest_session: Mutex<Option<fetch::DiscordSession>>,
}

impl Proxy {
    pub async fn bind(
        address: SocketAddr,
        authority: CertificateAuthority,
        upstream: Upstream,
        plugins: PluginHost,
        settings: Box<dyn SettingsStore>,
        surface: Surface,
    ) -> Result<Self, ProxyError> {
        let listener = TcpListener::bind(address)
            .await
            .map_err(|source| ProxyError::Bind { address, source })?;

        let (background_route, background_requests) = mpsc::channel(background::QUEUE_DEPTH);

        if !plugins.route_background_fetches(background_route) {
            debug!("this plugin host already routes its background fetches elsewhere");
        }

        let shared = Arc::new(Shared {
            authority,
            upstream,
            plugins,
            app: App::new(settings),
            surface,
            upstream_inflate_failed: AtomicBool::new(false),
            latest_session: Mutex::new(None),
        });

        tokio::spawn(background::run(Arc::clone(&shared), background_requests));

        Ok(Self { listener, shared })
    }

    pub fn local_addr(&self) -> Result<SocketAddr, ProxyError> {
        self.listener.local_addr().map_err(ProxyError::LocalAddress)
    }

    pub fn bind_control(
        &self,
        path: &Path,
        about: About,
    ) -> Result<ControlServer, ControlSocketError> {
        ControlServer::bind(path, Arc::clone(&self.shared), about)
    }

    pub async fn run(self) -> Result<(), ProxyError> {
        info!(address = ?self.listener.local_addr().ok(), "proxy listening");

        loop {
            let (stream, peer) = self.listener.accept().await.map_err(ProxyError::Accept)?;
            let shared = Arc::clone(&self.shared);

            tokio::spawn(async move {
                if let Err(error) = exchange::serve(stream, shared).await {
                    debug!(%peer, error = %error, "client connection ended with an error");
                }
            });
        }
    }
}
