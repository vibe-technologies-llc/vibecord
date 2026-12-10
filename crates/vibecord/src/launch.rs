use std::{
    env,
    ffi::OsString,
    io,
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    process::ExitStatus,
};

use tokio::{
    process::Command,
    signal::unix::{SignalKind, signal},
};
use tracing::{info, warn};
use vibecord_inject::STATUS_PATH_ENV as INJECT_STATUS_ENV;
use vibecord_proxy::{
    AuthorityError, CertificateAuthority, PluginHost, Proxy, ProxyError, Resolver, Upstream,
};
use vibecord_surface::{
    SHIM_INJECT_CLIENT_ENV, SHIM_INTERCEPT_ENV, SHIM_PROXY_PORT_ENV, SHIM_TARGET_ROOT_ENV, Surface,
    SurfaceError,
};

use crate::{
    config::{Config, ConfigError},
    paths::Paths,
    phoenix::{self, LocateError},
    settings_file::ConfigFileSettings,
    trust::{self, TrustError},
};

const PRELOAD_ENV: &str = "LD_PRELOAD";
const CERT_FILE_ENV: &str = "SSL_CERT_FILE";

#[derive(Debug, thiserror::Error)]
pub enum LaunchError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error("the `surface` section of the config is invalid")]
    Surface(#[from] SurfaceError),
    #[error(transparent)]
    Locate(#[from] LocateError),
    #[error(transparent)]
    Trust(#[from] TrustError),
    #[error("preparing the interception authority failed")]
    Authority(#[from] AuthorityError),
    #[error("starting the proxy failed")]
    Proxy(#[from] ProxyError),
    #[error(
        "Phoenix is already running (pid {pids:?}); close it first so it restarts through vibecord"
    )]
    AlreadyRunning { pids: Vec<u32> },
    #[error(
        "this CPU lacks {missing:?}, which the TLS provider (graviola) needs; vibecord cannot intercept on it"
    )]
    UnsupportedCpu { missing: Vec<&'static str> },
    #[error("listing running processes failed")]
    ProcessList(#[source] io::Error),
    #[error(
        "the interposition library {path} is missing; build the whole workspace (`cargo build --workspace`) so it sits next to vibecord"
    )]
    ShimMissing { path: PathBuf },
    #[error("starting {path} failed")]
    Spawn {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("waiting for Phoenix failed")]
    Wait(#[source] io::Error),
    #[error("installing signal handlers failed")]
    Signals(#[source] io::Error),
    #[error("the proxy stopped while Phoenix was running")]
    ProxyStopped,
}

fn preload_with(shim: &Path) -> OsString {
    let mut preload = shim.as_os_str().to_owned();

    if let Some(existing) = env::var_os(PRELOAD_ENV).filter(|existing| !existing.is_empty()) {
        preload.push(":");
        preload.push(existing);
    }

    preload
}

pub async fn run(paths: &Paths, extra_args: &[String]) -> Result<ExitStatus, LaunchError> {
    let config = Config::load(&paths.config_file)?;
    let surface = Surface::from_overrides(&config.surface)?;
    let install = phoenix::locate(&config.phoenix)?;

    let running = phoenix::running_processes(&install.root).map_err(LaunchError::ProcessList)?;

    if !running.is_empty() {
        return Err(LaunchError::AlreadyRunning { pids: running });
    }

    let missing = vibecord_proxy::missing_cpu_features();

    if !missing.is_empty() {
        return Err(LaunchError::UnsupportedCpu { missing });
    }

    if !paths.shim.is_file() {
        return Err(LaunchError::ShimMissing {
            path: paths.shim.clone(),
        });
    }

    let authority =
        CertificateAuthority::load_or_create(&paths.authority_key, surface.certificate_domains())?;

    trust::write_file(&paths.authority_certificate, authority.certificate_pem())?;
    trust::write_bundle(
        &paths.trust_bundle,
        &trust::system_bundle()?,
        authority.certificate_pem(),
    )?;

    let plugins = PluginHost::new(config.hosted_plugins(vibecord_plugins::builtin(&surface))?);
    let enabled: Vec<&str> = plugins.enabled().map(|meta| meta.id).collect();

    let inject_client = config
        .inject
        .enabled
        .then(|| install.client_binary())
        .flatten();

    if config.inject.enabled && inject_client.is_none() {
        warn!(
            "in-client injection is enabled but no client binary was found; launching without it"
        );
    }

    if inject_client.is_some() {
        let _ = std::fs::remove_file(&paths.inject_status);
    }

    let proxy = Proxy::bind(
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        authority,
        Upstream::public(Resolver::System),
        plugins,
        Box::new(ConfigFileSettings::new(paths.config_file.clone())),
        surface.clone(),
    )
    .await?;
    let port = proxy.local_addr()?.port();
    let mut proxy_task = tokio::spawn(proxy.run());

    info!(
        version = %install.version_label(),
        launcher = %install.launcher.display(),
        port,
        plugins = ?enabled,
        "launching Phoenix through vibecord"
    );

    let mut command = Command::new(&install.launcher);

    command
        .args(&config.phoenix.args)
        .args(extra_args)
        .env(PRELOAD_ENV, preload_with(&paths.shim))
        .env(SHIM_PROXY_PORT_ENV, port.to_string())
        .env(SHIM_INTERCEPT_ENV, surface.intercept_env())
        .env(SHIM_TARGET_ROOT_ENV, &install.root)
        .env(CERT_FILE_ENV, &paths.trust_bundle)
        .kill_on_drop(true);

    if let Some(client) = &inject_client {
        command
            .env(SHIM_INJECT_CLIENT_ENV, client)
            .env(INJECT_STATUS_ENV, &paths.inject_status);
    }

    let mut child = command.spawn().map_err(|source| LaunchError::Spawn {
        path: install.launcher.clone(),
        source,
    })?;

    let mut terminate = signal(SignalKind::terminate()).map_err(LaunchError::Signals)?;
    let mut interrupt = signal(SignalKind::interrupt()).map_err(LaunchError::Signals)?;

    loop {
        tokio::select! {
            status = child.wait() => return status.map_err(LaunchError::Wait),
            outcome = &mut proxy_task => {
                warn!(?outcome, "proxy stopped; closing Phoenix");
                let _ = child.kill().await;
                return Err(LaunchError::ProxyStopped);
            }
            _ = terminate.recv() => {
                if let Some(pid) = child.id().and_then(|pid| i32::try_from(pid).ok()) {
                    unsafe { libc::kill(pid, libc::SIGTERM) };
                }
            }
            _ = interrupt.recv() => info!("waiting for Phoenix to exit"),
        }
    }
}
