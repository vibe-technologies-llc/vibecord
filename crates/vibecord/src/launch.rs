#[cfg(unix)]
mod linux;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;
use std::{
    io,
    net::{Ipv4Addr, SocketAddr},
    path::PathBuf,
    process::ExitStatus,
    sync::Arc,
};

use tracing::{info, warn};
#[cfg(unix)]
use vibecord_proxy::HostedPlugin;
use vibecord_proxy::{
    AuthorityError, CertificateAuthority, NoUpdates, PluginHost, Proxy, ProxyError, Resolver,
    Updates, Upstream,
};
#[cfg(unix)]
use vibecord_surface::LocalRpc;
use vibecord_surface::{Surface, SurfaceError};

#[cfg(unix)]
use self::linux::launch;
#[cfg(unix)]
pub use self::linux::{check_shim, reports_on, shim_fingerprint, vibecord_is_serving};
#[cfg(windows)]
use self::windows::launch;
#[cfg(windows)]
pub use self::windows::{panel::runtime_version, trusted_roots};
#[cfg(unix)]
use crate::trust::{self, TrustError};
use crate::{
    config::{Config, ConfigError},
    effects,
    log_file::{self, LogFile},
    paths::Paths,
    phoenix::{self, Install, LocateError},
    settings_file::ConfigFileSettings,
    sync::Syncer,
    update::{self, ClientUpdates},
};

#[derive(Debug, thiserror::Error)]
pub enum LaunchError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error("the `surface` section of the config is invalid")]
    Surface(#[from] SurfaceError),
    #[error(transparent)]
    Locate(#[from] LocateError),
    #[cfg(unix)]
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
    #[cfg(unix)]
    #[error(
        "the interposition library {path} is missing; build the whole workspace (`cargo build --workspace`) so it sits next to vibecord"
    )]
    ShimMissing { path: PathBuf },
    #[cfg(unix)]
    #[error("reading the interposition library {path} failed")]
    ShimUnreadable {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[cfg(unix)]
    #[error(
        "the interposition library {path} was built from other in-client code than this vibecord (it carries {found}, vibecord expects {expected}); build the whole workspace (`cargo build --workspace`), since `-p vibecord` leaves the library stale"
    )]
    StaleShim {
        path: PathBuf,
        found: String,
        expected: &'static str,
    },
    #[cfg(windows)]
    #[error("could not lock the vibecord data directory. Check for another running instance")]
    Lock(#[source] io::Error),
    #[cfg(windows)]
    #[error("Windows could not add the temporary certificate to the current user's trusted roots")]
    Trust(#[source] io::Error),
    #[cfg(windows)]
    #[error(
        "Windows could not remove the temporary vibecord certificate from the current user's trusted roots"
    )]
    RemoveTrust(#[source] io::Error),
    #[cfg(windows)]
    #[error("resolving the Phoenix install at {path} failed")]
    ResolveInstall {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[cfg(windows)]
    #[error("creating the job object that keeps track of Phoenix failed")]
    CreateJob(#[source] io::Error),
    #[cfg(windows)]
    #[error("Phoenix already has a proxy argument. Remove it before starting through vibecord")]
    ConflictingProxy,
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
    #[cfg(unix)]
    #[error("removing the record of crashes at {path} failed")]
    CrashRecord {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("starting the newly installed vibecord failed")]
    NewVersion(#[source] io::Error),
    #[error("the proxy stopped while Phoenix was running")]
    ProxyStopped,
}

pub fn report_chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();

    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }

    text
}

#[cfg(unix)]
pub fn is_running(paths: &Paths) -> bool {
    vibecord_is_serving(&paths.control_socket)
}

#[cfg(windows)]
pub fn is_running(paths: &Paths) -> bool {
    paths.in_use()
}

struct Session<'a> {
    paths: &'a Paths,
    install: &'a Install,
    config: &'a Config,
    extra_args: &'a [String],
    proxy: Proxy,
    port: u16,
    #[cfg(unix)]
    intercept: String,
    #[cfg(unix)]
    local_rpc_refusal: Option<LocalRpc>,
    #[cfg(windows)]
    certificate: Vec<u8>,
    updates: Arc<dyn Updates>,
}

pub async fn run(
    paths: &Paths,
    extra_args: &[String],
    log: &LogFile,
) -> Result<ExitStatus, LaunchError> {
    let config = Config::load(&paths.config_file)?;
    let mut surface = Surface::from_overrides(&config.surface)?;
    let install = phoenix::locate(&config.phoenix)?;

    let running = phoenix::running_processes(&install.root).map_err(LaunchError::ProcessList)?;

    if !running.is_empty() {
        #[cfg(unix)]
        if vibecord_is_serving(&paths.control_socket) {
            linux::hand_off_to_running(&install, &running, extra_args);
            return Ok(ExitStatus::from_raw(0));
        }

        return Err(LaunchError::AlreadyRunning { pids: running });
    }

    let updates = ClientUpdates::for_installed_copy(config.update.automatic).map(Arc::new);

    if let Some(updates) = &updates
        && updates.install_ready().await
    {
        return update::start_new_version().map_err(LaunchError::NewVersion);
    }

    #[cfg(windows)]
    let _lock = paths.lock().map_err(LaunchError::Lock)?;

    log_file::open_for_launch(log, paths);

    let missing = vibecord_proxy::missing_cpu_features();

    if !missing.is_empty() {
        return Err(LaunchError::UnsupportedCpu { missing });
    }

    #[cfg(unix)]
    {
        if !paths.shim.is_file() {
            return Err(LaunchError::ShimMissing {
                path: paths.shim.clone(),
            });
        }

        check_shim(&paths.shim)?;
    }

    let settings = ConfigFileSettings::new(paths.config_file.clone());
    let syncer = settings_syncer(paths, &surface, settings.clone());
    let config = match &syncer {
        Some(syncer) if syncer.at_launch().await => Config::load(&paths.config_file)?,
        _ => config,
    };

    let hosted = config.hosted_plugins(vibecord_plugins::builtin(&surface))?;

    for plugin in hosted.iter().filter(|plugin| plugin.enabled) {
        for host in plugin.plugin.intercept_hosts() {
            surface.intercept_also(&host)?;
        }
    }

    #[cfg(unix)]
    let local_rpc_refusal = local_rpc_refusal(&hosted, &surface);

    #[cfg(unix)]
    let authority = {
        let authority = CertificateAuthority::load_or_create(
            &paths.authority_key,
            surface.certificate_domains(),
        )?;

        trust::write_file(&paths.authority_certificate, authority.certificate_pem())?;
        trust::write_bundle(
            &paths.trust_bundle,
            &trust::system_bundle()?,
            authority.certificate_pem(),
        )?;

        authority
    };
    #[cfg(windows)]
    let authority = CertificateAuthority::ephemeral(surface.certificate_domains())?;

    let plugins = PluginHost::with_effects(hosted, effects::start(paths.plugin_state.clone()));

    plugins.set_file_store(paths.plugin_state.clone());
    set_rebuilder(&plugins, surface.clone(), paths.plugin_state.clone());
    effects::restore_all(&plugins, &paths.plugin_state);

    let enabled: Vec<&str> = plugins.enabled().map(|meta| meta.id).collect();

    #[cfg(windows)]
    let certificate = authority.certificate_der().to_vec();
    #[cfg(unix)]
    let intercept = surface.intercept_env();
    let proxy = Proxy::bind(
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        authority,
        Upstream::public(Resolver::System),
        plugins,
        Box::new(settings),
        surface,
    )
    .await?;
    let port = proxy.local_addr()?.port();

    info!(
        version = %install.version_label(),
        launcher = %install.launcher.display(),
        port,
        plugins = ?enabled,
        "launching Phoenix through vibecord"
    );

    let update_task = updates
        .clone()
        .map(|updates| tokio::spawn(async move { updates.keep_current().await }));
    let sync_task = syncer.clone().map(|syncer| tokio::spawn(syncer.watch()));
    let outcome = launch(Session {
        paths,
        install: &install,
        config: &config,
        extra_args,
        proxy,
        port,
        #[cfg(unix)]
        intercept,
        #[cfg(unix)]
        local_rpc_refusal,
        #[cfg(windows)]
        certificate,
        updates: match &updates {
            Some(updates) => updates.clone(),
            None => Arc::new(NoUpdates),
        },
    })
    .await;

    if let Some(task) = sync_task {
        task.abort();
    }

    if let Some(task) = update_task {
        task.abort();

        let _ = task.await;
    }

    if let Some(syncer) = &syncer {
        syncer.at_exit().await;
    }

    if let Some(updates) = &updates {
        updates.install_ready().await;
    }

    outcome
}

#[cfg(unix)]
fn local_rpc_refusal(hosted: &[HostedPlugin], surface: &Surface) -> Option<LocalRpc> {
    hosted
        .iter()
        .any(|plugin| plugin.enabled && plugin.plugin.refuses_local_rpc())
        .then(|| surface.local_rpc.clone())
}

fn set_rebuilder(plugins: &PluginHost, surface: Surface, plugin_state: PathBuf) {
    plugins.set_rebuilder(
        move |id| {
            vibecord_plugins::builtin(&surface)
                .into_iter()
                .find(|plugin| plugin.meta().id == id)
        },
        move |id| effects::load(&plugin_state, id),
    );
}

fn settings_syncer(
    paths: &Paths,
    surface: &Surface,
    settings: ConfigFileSettings,
) -> Option<Arc<Syncer>> {
    let (metas, documents) = crate::sync::plugin_lists(&vibecord_plugins::builtin(surface));

    match Syncer::new(
        &paths.data_directory,
        &paths.config_file,
        &paths.plugin_state,
        settings,
        metas,
        documents,
    ) {
        Ok(syncer) if syncer.is_set_up() => Some(Arc::new(syncer)),
        Ok(_) => None,

        Err(error) => {
            warn!(error = %report_chain(&error), "settings sync is unavailable for this launch");
            None
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn local_rpc_is_refused_only_while_a_plugin_asking_for_it_is_on() {
        let surface = Surface::default();
        let mut config = Config::default();

        let off = config
            .hosted_plugins(vibecord_plugins::builtin(&surface))
            .unwrap();

        assert_eq!(local_rpc_refusal(&off, &surface), None);

        config
            .plugins
            .entry("no-rpc".to_owned())
            .or_default()
            .insert("enabled".to_owned(), true.into());

        let on = config
            .hosted_plugins(vibecord_plugins::builtin(&surface))
            .unwrap();

        assert_eq!(
            local_rpc_refusal(&on, &surface),
            Some(surface.local_rpc.clone())
        );
    }
}
