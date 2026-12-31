mod app;
mod authority;
mod background;
mod codec;
mod connect;
mod control;
mod crypto;
mod error;
mod etf;
mod exchange;
mod fetch;
mod gateway;
mod host;
mod signing;
mod socket;
mod upload;
mod upstream;

use std::{
    net::SocketAddr,
    sync::{Arc, atomic::AtomicBool},
};

use parking_lot::Mutex;
use tokio::{net::TcpListener, sync::mpsc};
use tracing::{debug, info};
use vibecord_surface::Surface;

#[cfg(any(unix, windows))]
pub use self::control::{ControlServer, ControlSocketError};
pub use self::{
    app::{
        APPLICATION_ID, Answer, App, Interaction, Pending, SessionOnlySettings, SettingsChange,
        SettingsStore, StoreError,
    },
    authority::{AUTHORITY_NAME, AuthorityError, CertificateAuthority},
    codec::{GatewayEncoder, ZlibInflater},
    control::{About, Control, NoSync, NoUpdates, SyncReport, Updates},
    crypto::missing_cpu_features,
    error::ProxyError,
    etf::{EtfError, EtfKeys, decode_etf, encode_etf},
    gateway::{GatewayEncoding, GatewayPlan, PassthroughReason},
    host::{
        BackgroundWork, ControlError, EffectSink, FaultState, HostedPlugin, Inbound, NoEffects,
        Outbound, PluginHost, PluginState,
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

        if !plugins.route_background_work(background_route) {
            debug!("this plugin host already routes its background work elsewhere");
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

    pub fn control(&self, about: About, updates: Arc<dyn Updates>) -> Control {
        Control::new(Arc::clone(&self.shared), about, updates)
    }

    #[cfg(unix)]
    pub fn bind_control(
        &self,
        path: &std::path::Path,
        about: About,
        updates: Arc<dyn Updates>,
    ) -> Result<ControlServer, ControlSocketError> {
        ControlServer::bind(path, Arc::clone(&self.shared), about, updates)
    }

    #[cfg(windows)]
    pub fn bind_control(
        &self,
        about: About,
        updates: Arc<dyn Updates>,
    ) -> Result<ControlServer, ControlSocketError> {
        ControlServer::bind(Arc::clone(&self.shared), about, updates)
    }

    pub async fn run(self) -> Result<(), ProxyError> {
        self.listen(None::<fn(SocketAddr) -> bool>).await
    }

    pub async fn run_connect(self, allow: impl Fn(SocketAddr) -> bool) -> Result<(), ProxyError> {
        self.listen(Some(allow)).await
    }

    async fn listen(self, allow: Option<impl Fn(SocketAddr) -> bool>) -> Result<(), ProxyError> {
        info!(address = ?self.listener.local_addr().ok(), "proxy listening");

        loop {
            let (stream, peer) = self.listener.accept().await.map_err(ProxyError::Accept)?;
            let explicit = allow.is_some();

            if let Some(allow) = &allow
                && (!peer.ip().is_loopback() || !allow(peer))
            {
                debug!(%peer, "refused a connection from outside the launched client");
                continue;
            }

            let shared = Arc::clone(&self.shared);
            let _ = stream.set_nodelay(true);

            tokio::spawn(async move {
                let result = if explicit {
                    connect::serve(stream, shared).await
                } else {
                    exchange::serve(stream, shared, None).await
                };

                if let Err(error) = result {
                    debug!(%peer, error = %error, "client connection ended with an error");
                }
            });
        }
    }
}
