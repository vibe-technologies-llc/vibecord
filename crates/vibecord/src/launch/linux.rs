use std::{
    env,
    ffi::OsString,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::ExitStatus,
    sync::Arc,
    time::{Duration, Instant},
};

use tokio::{
    process::{Child, Command},
    signal::unix::{Signal, SignalKind, signal},
    task::JoinHandle,
};
use tracing::{info, warn};
use vibecord_control::SOCKET_ENV as CONTROL_SOCKET_ENV;
use vibecord_inject::{
    CACHE_PATH_ENV as INJECT_CACHE_ENV, FINGERPRINT_TAG, InjectReport,
    STATUS_PATH_ENV as INJECT_STATUS_ENV,
};
use vibecord_proxy::{About, ProxyError};
use vibecord_surface::{
    LocalRpc, SHIM_INJECT_CLIENT_ENV, SHIM_INTERCEPT_ENV, SHIM_PROXY_PORT_ENV,
    SHIM_REFUSE_PORTS_ENV, SHIM_REFUSE_SOCKET_PREFIX_ENV, SHIM_TARGET_ROOT_ENV,
};

use super::{LaunchError, Session, report_chain};
use crate::{
    autostart,
    crash_guard::{self, CrashGuard},
    effects, handoff, install,
    paths::Paths,
    phoenix::{Install, Process},
    restart::{Lineage, newly_started},
    sync::ProfileReport,
    update,
};

const PRELOAD_ENV: &str = "LD_PRELOAD";
const CERT_FILE_ENV: &str = "SSL_CERT_FILE";
const FINGERPRINT_PREFIX: &str = "vibecord-inject-fingerprint:";
const FINGERPRINT_END: u8 = b';';
const STATUS_POLL: Duration = Duration::from_millis(500);
const STATUS_WAIT: Duration = Duration::from_secs(90);
const SERVING_TIMEOUT: Duration = Duration::from_millis(250);
const AUTOSTART_POLL: Duration = Duration::from_secs(2);
const RESTARTED_POLL: Duration = Duration::from_millis(500);
const CRASHED_TITLE: &str = "Discord started without vibecord's in-client features";
const CRASHED_ONCE: &str = "It crashed right after starting with them. Plugins that work on the network still run, and the next start tries again.";
const CRASHED_REPEATEDLY: &str = "It keeps crashing right after starting with them. Plugins that work on the network still run. The features stay off until Discord or vibecord updates, or you run `vibecord hooks --retry`.";

pub fn shim_fingerprint(library: &[u8]) -> Option<&str> {
    let start = memchr::memmem::find(library, FINGERPRINT_PREFIX.as_bytes())?;
    let end = start + memchr::memchr(FINGERPRINT_END, &library[start..])? + 1;

    std::str::from_utf8(&library[start..end]).ok()
}

pub fn check_shim(path: &Path) -> Result<(), LaunchError> {
    let library = std::fs::read(path).map_err(|source| LaunchError::ShimUnreadable {
        path: path.to_owned(),
        source,
    })?;

    match shim_fingerprint(&library) {
        Some(found) if found == FINGERPRINT_TAG => Ok(()),
        found => Err(LaunchError::StaleShim {
            path: path.to_owned(),
            found: found.unwrap_or("no fingerprint").to_owned(),
            expected: FINGERPRINT_TAG,
        }),
    }
}

pub fn reports_on(report: &InjectReport, client: &Path) -> bool {
    let resolved = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());

    report.hooks.is_empty() || resolved(Path::new(&report.image)) == resolved(client)
}

async fn report_hooks(status: PathBuf, client: PathBuf) {
    let mut waited = Duration::ZERO;

    let report = loop {
        if let Ok(report) = InjectReport::load(&status)
            && reports_on(&report, &client)
        {
            break report;
        }

        if waited >= STATUS_WAIT {
            warn!(
                path = %status.display(),
                "the client wrote no injection status, so no in-client hook ran; `vibecord doctor` checks why"
            );
            return;
        }

        tokio::time::sleep(STATUS_POLL).await;
        waited += STATUS_POLL;
    };

    info!(
        installed = report.installed(),
        hooks = report.hooks.len(),
        "in-client hooks reported"
    );

    for hook in report
        .hooks
        .iter()
        .filter(|hook| !hook.state.is_installed())
    {
        warn!(
            hook = %hook.id,
            state = ?hook.state,
            detail = %hook.detail,
            "an in-client hook did not install; `vibecord hooks` lists them all"
        );
    }
}

fn point_autostart_at(entry: &Path, binary: &Path) -> bool {
    match autostart::take_over(entry, binary) {
        Ok(true) => {
            info!(entry = %entry.display(), "Discord's start-at-login entry now starts it through vibecord");
            true
        }

        Ok(false) => true,

        Err(error) => {
            warn!(error = %report_chain(&error), "Discord's start-at-login entry could not be pointed at vibecord");
            false
        }
    }
}

async fn keep_autostart(entry: PathBuf, binary: PathBuf) {
    while point_autostart_at(&entry, &binary) {
        tokio::time::sleep(AUTOSTART_POLL).await;
    }
}

fn preload_with(shim: &Path) -> OsString {
    let mut preload = shim.as_os_str().to_owned();

    if let Some(existing) = env::var_os(PRELOAD_ENV).filter(|existing| !existing.is_empty()) {
        preload.push(":");
        preload.push(existing);
    }

    preload
}

pub fn vibecord_is_serving(control_socket: &Path) -> bool {
    vibecord_control::Client::connect(control_socket, SERVING_TIMEOUT)
        .and_then(|mut client| client.plugins())
        .is_ok()
}

pub(super) fn hand_off_to_running(install: &Install, running: &[u32], args: &[String]) {
    let Some(port_file) = install.hand_off_file() else {
        warn!(pids = ?running, dropped_args = ?args, "Phoenix already runs through vibecord, and its install has no data directory to hand this launch to");
        return;
    };

    match handoff::hand_off(&port_file, args) {
        Ok(()) => {
            info!(pids = ?running, ?args, "Phoenix already runs through vibecord; handed this launch to it")
        }

        Err(error) => warn!(
            pids = ?running,
            dropped_args = ?args,
            error = %report_chain(&error),
            "Phoenix already runs through vibecord, and handing this launch to it failed"
        ),
    }
}

pub(super) async fn launch(session: Session<'_>) -> Result<ExitStatus, LaunchError> {
    let Session {
        paths,
        install,
        config,
        extra_args,
        proxy,
        port,
        intercept,
        local_rpc_refusal,
        updates,
    } = session;

    let client = install.client_binary();
    let mut guard = CrashGuard::load(&paths.inject_crashes, &install.version_label());

    let injects = config.inject.enabled && client.is_some() && !guard.holds_hooks_back();

    if config.inject.enabled && client.is_none() {
        warn!(
            "in-client injection is enabled but no client binary was found; launching without it"
        );
    }

    if config.inject.enabled && guard.holds_hooks_back() {
        warn!(
            crashes = guard.crashes(),
            "this Phoenix build kept crashing right after starting with the in-client hooks; launching without them until Phoenix or vibecord changes, or `vibecord hooks --retry` runs"
        );
    }

    let about = About {
        version: update::short_version(),
        inject: config.inject.enabled,
        config_file: paths.config_file.clone(),
        data_dir: paths.data_directory.clone(),
        sync: Arc::new(ProfileReport::new(&paths.data_directory)),
    };

    let control = match proxy.bind_control(&paths.control_socket, about, updates) {
        Ok(control) => Some(control),

        Err(error) => {
            warn!(
                error = %report_chain(&error),
                "the control socket is unavailable, so vibecord's in-client settings page cannot reach plugins"
            );
            None
        }
    };
    let control_path = control.as_ref().map(|control| control.path().to_owned());
    let control_inode = control_path.as_deref().and_then(socket_inode);

    if let Some(control) = control {
        tokio::spawn(async move {
            if let Err(error) = control.run().await {
                warn!(error = %report_chain(&error), "the control socket stopped");
            }
        });
    }

    let mut proxy_task = tokio::spawn(proxy.run());

    let phoenix = PhoenixLaunch {
        install,
        client: client.clone().unwrap_or_else(|| install.launcher.clone()),
        paths,
        args: config.phoenix.args.iter().chain(extra_args).collect(),
        port,
        intercept,
        local_rpc_refusal,
        control_socket: control_path.clone(),
    };

    let installed = install::installed_binary(paths);
    let autostart_task = installed
        .clone()
        .map(|binary| tokio::spawn(keep_autostart(paths.autostart_entry.clone(), binary)));

    let mut watch = Watch {
        proxy_task: &mut proxy_task,
        terminate: signal(SignalKind::terminate()).map_err(LaunchError::Signals)?,
        interrupt: signal(SignalKind::interrupt()).map_err(LaunchError::Signals)?,
    };

    let outcome = phoenix
        .run_guarded(client.filter(|_| injects), &mut guard, &mut watch)
        .await;

    if let Some(task) = autostart_task {
        task.abort();
    }

    if let Some(binary) = &installed {
        point_autostart_at(&paths.autostart_entry, binary);
    }

    if let Some(control) = control_path.filter(|path| socket_inode(path) == control_inode) {
        let _ = std::fs::remove_file(control);
    }

    outcome
}

fn socket_inode(path: &Path) -> Option<u64> {
    std::fs::metadata(path).ok().map(|metadata| metadata.ino())
}

struct Watch<'a> {
    proxy_task: &'a mut JoinHandle<Result<(), ProxyError>>,
    terminate: Signal,
    interrupt: Signal,
}

struct PhoenixLaunch<'a> {
    install: &'a Install,
    client: PathBuf,
    paths: &'a Paths,
    args: Vec<&'a String>,
    port: u16,
    intercept: String,
    local_rpc_refusal: Option<LocalRpc>,
    control_socket: Option<PathBuf>,
}

impl PhoenixLaunch<'_> {
    async fn run_guarded(
        &self,
        inject: Option<PathBuf>,
        guard: &mut CrashGuard,
        watch: &mut Watch<'_>,
    ) -> Result<ExitStatus, LaunchError> {
        let started = Instant::now();
        let status = self.run_once(inject.as_deref(), watch).await?;

        if inject.is_none() {
            return Ok(status);
        }

        if !crash_guard::crashed_early(status, started.elapsed()) {
            if started.elapsed() >= crash_guard::EARLY {
                guard
                    .clear()
                    .unwrap_or_else(|error| warn!(%error, "forgetting earlier crashes failed"));
            }

            return Ok(status);
        }

        guard
            .record()
            .unwrap_or_else(|error| warn!(%error, "remembering the crash failed"));

        warn!(%status, crashes = guard.crashes(), "Phoenix crashed right after starting with the in-client hooks; starting it again without them");

        let body = if guard.holds_hooks_back() {
            CRASHED_REPEATEDLY
        } else {
            CRASHED_ONCE
        };

        tokio::spawn(effects::notify(CRASHED_TITLE, body));

        self.run_once(None, watch).await
    }

    async fn run_once(
        &self,
        inject: Option<&Path>,
        watch: &mut Watch<'_>,
    ) -> Result<ExitStatus, LaunchError> {
        if inject.is_some() {
            let _ = std::fs::remove_file(&self.paths.inject_status);
        }

        let mut child = self
            .command(inject)
            .spawn()
            .map_err(|source| LaunchError::Spawn {
                path: self.install.launcher.clone(),
                source,
            })?;

        if let Some(client) = inject {
            tokio::spawn(report_hooks(
                self.paths.inject_status.clone(),
                client.to_owned(),
            ));
        }

        let status = supervise(&mut child, watch).await?;

        self.follow_restarts(inject.is_some(), watch).await?;

        Ok(status)
    }

    fn command(&self, inject: Option<&Path>) -> Command {
        let mut command = Command::new(&self.install.launcher);

        command
            .args(&self.args)
            .env(PRELOAD_ENV, preload_with(&self.paths.shim))
            .env(SHIM_PROXY_PORT_ENV, self.port.to_string())
            .env(SHIM_INTERCEPT_ENV, &self.intercept)
            .env(SHIM_TARGET_ROOT_ENV, &self.install.root)
            .env(CERT_FILE_ENV, &self.paths.trust_bundle)
            .kill_on_drop(true);

        set_local_rpc_refusal(&mut command, self.local_rpc_refusal.as_ref());

        if let Some(control) = &self.control_socket {
            command.env(CONTROL_SOCKET_ENV, control);
        }

        if let Some(client) = inject {
            command
                .env(SHIM_INJECT_CLIENT_ENV, client)
                .env(INJECT_STATUS_ENV, &self.paths.inject_status)
                .env(INJECT_CACHE_ENV, &self.paths.inject_cache);
        }

        command
    }

    async fn follow_restarts(
        &self,
        injected: bool,
        watch: &mut Watch<'_>,
    ) -> Result<(), LaunchError> {
        let lineage = Lineage::new(&self.install.root, &self.client, self.port);

        let mut following: Option<Process> = None;

        loop {
            let running = lineage.successors().await;

            if running.is_empty() {
                return Ok(());
            }

            if let Some(process) = newly_started(&running, following.as_ref()) {
                info!(
                    pid = process.pid,
                    client = %process.executable.display(),
                    "Phoenix restarted itself; vibecord stays with it"
                );

                if injected {
                    tokio::spawn(report_hooks(
                        self.paths.inject_status.clone(),
                        process.executable.clone(),
                    ));
                }

                following = Some(process.clone());
            }

            tokio::select! {
                () = tokio::time::sleep(RESTARTED_POLL) => {}
                outcome = &mut *watch.proxy_task => {
                    warn!(?outcome, "proxy stopped; closing Phoenix");
                    terminate_all(&running);
                    return Err(LaunchError::ProxyStopped);
                }
                _ = watch.terminate.recv() => terminate_all(&running),
                _ = watch.interrupt.recv() => {
                    info!("closing Phoenix");
                    terminate_all(&running);
                }
            }
        }
    }
}

fn set_local_rpc_refusal(command: &mut Command, refusal: Option<&LocalRpc>) {
    match refusal {
        Some(local_rpc) => {
            command
                .env(SHIM_REFUSE_SOCKET_PREFIX_ENV, &local_rpc.socket_prefix)
                .env(SHIM_REFUSE_PORTS_ENV, local_rpc.ports_env());
        }

        None => {
            command
                .env_remove(SHIM_REFUSE_SOCKET_PREFIX_ENV)
                .env_remove(SHIM_REFUSE_PORTS_ENV);
        }
    }
}

fn terminate(pid: u32) {
    if let Ok(pid) = i32::try_from(pid) {
        unsafe { libc::kill(pid, libc::SIGTERM) };
    }
}

fn terminate_all(processes: &[Process]) {
    for process in processes {
        terminate(process.pid);
    }
}

async fn supervise(child: &mut Child, watch: &mut Watch<'_>) -> Result<ExitStatus, LaunchError> {
    loop {
        tokio::select! {
            status = child.wait() => return status.map_err(LaunchError::Wait),
            outcome = &mut *watch.proxy_task => {
                warn!(?outcome, "proxy stopped; closing Phoenix");
                let _ = child.kill().await;
                return Err(LaunchError::ProxyStopped);
            }
            _ = watch.terminate.recv() => {
                if let Some(pid) = child.id() {
                    terminate(pid);
                }
            }
            _ = watch.interrupt.recv() => info!("waiting for Phoenix to exit"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn environment(refusal: Option<&LocalRpc>) -> BTreeMap<OsString, Option<OsString>> {
        let mut command = Command::new("phoenix");

        set_local_rpc_refusal(&mut command, refusal);

        command
            .as_std()
            .get_envs()
            .map(|(name, value)| (name.to_owned(), value.map(ToOwned::to_owned)))
            .collect()
    }

    #[test]
    fn the_shim_is_told_what_to_refuse_only_while_asked() {
        let local_rpc = LocalRpc {
            socket_prefix: "discord-ipc-".into(),
            ports: vec![6463, 6464],
        };

        let on = environment(Some(&local_rpc));
        let off = environment(None);

        assert_eq!(
            on,
            BTreeMap::from([
                (SHIM_REFUSE_PORTS_ENV.into(), Some("6463,6464".into())),
                (
                    SHIM_REFUSE_SOCKET_PREFIX_ENV.into(),
                    Some("discord-ipc-".into())
                ),
            ])
        );
        assert_eq!(
            off,
            BTreeMap::from([
                (SHIM_REFUSE_PORTS_ENV.into(), None),
                (SHIM_REFUSE_SOCKET_PREFIX_ENV.into(), None),
            ])
        );
    }

    #[test]
    fn reads_the_fingerprint_a_library_carries() {
        let library = b"\x7fELF....vibecord-inject-fingerprint:0123abcd;\0more";

        assert_eq!(
            shim_fingerprint(library),
            Some("vibecord-inject-fingerprint:0123abcd;")
        );
        assert_eq!(shim_fingerprint(b"\x7fELF without a tag"), None);
    }
}
