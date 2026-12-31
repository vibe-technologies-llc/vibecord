mod clients;
mod follow;
mod inject;
mod job;
pub(super) mod panel;
mod peer;
mod trust;

use std::{
    fs,
    path::{Path, PathBuf},
    process::ExitStatus,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use tokio::{
    process::{Child, Command},
    signal::windows,
    sync::watch,
};
use tracing::{info, warn};
use vibecord_control::SOCKET_ENV as CONTROL_SOCKET_ENV;
use vibecord_inject::{
    CACHE_PATH_ENV as INJECT_CACHE_ENV, FINGERPRINT_TAG, HookState, InjectReport,
    STATUS_PATH_ENV as INJECT_STATUS_ENV,
};
use vibecord_proxy::About;
use vibecord_surface::SHIM_INJECT_CLIENT_ENV;

use self::{
    clients::Clients,
    follow::{Course, Route, Sighting, Step},
};
use super::{LaunchError, Session};
use crate::{
    config::PhoenixConfig,
    phoenix::{self, Install},
    sync::ProfileReport,
    update,
};

const FOLLOW_POLL: Duration = Duration::from_millis(500);
const FINGERPRINT_PREFIX: &str = "vibecord-inject-fingerprint:";
const FINGERPRINT_END: u8 = b';';
const STATUS_WAIT: Duration = Duration::from_secs(30);
const STATUS_POLL: Duration = Duration::from_millis(100);
const NATIVE_SETTINGS: [&str; 4] = [
    "settings-title",
    "settings-sidebar-entry",
    "page-links",
    "settings-body",
];

pub fn trusted_roots() -> std::io::Result<Vec<String>> {
    trust::Store::current_user_roots()?.vibecord_roots()
}

fn proxy_argument(port: u16) -> String {
    format!("--proxy-server=http://127.0.0.1:{port}")
}

fn command<'a>(
    launcher: &Path,
    port: u16,
    args: impl Iterator<Item = &'a String>,
) -> Result<Command, LaunchError> {
    let mut command = Command::new(launcher);

    command.arg(proxy_argument(port)).kill_on_drop(true);

    for arg in args {
        if arg.starts_with("--proxy-") || arg == "--no-proxy-server" {
            return Err(LaunchError::ConflictingProxy);
        }

        command.arg(arg);
    }

    Ok(command)
}

fn shim_fingerprint(library: &[u8]) -> Option<&str> {
    let start = memchr::memmem::find(library, FINGERPRINT_PREFIX.as_bytes())?;
    let end = start + memchr::memchr(FINGERPRINT_END, &library[start..])? + 1;

    std::str::from_utf8(&library[start..end]).ok()
}

fn native_shim(path: &Path) -> bool {
    let library = match fs::read(path) {
        Ok(library) => library,

        Err(error) => {
            warn!(%error, path = %path.display(), "the native injection DLL is unavailable");
            return false;
        }
    };

    match shim_fingerprint(&library) {
        Some(found) if found == FINGERPRINT_TAG => true,

        found => {
            warn!(
                path = %path.display(),
                found = found.unwrap_or("no fingerprint"),
                expected = FINGERPRINT_TAG,
                "the native injection DLL was built from different hook code"
            );
            false
        }
    }
}

fn settings_hook(id: &str) -> bool {
    id == "settings-body-phoenix-dev" || id == "settings-body-party-mode"
}

fn launch_status_path(directory: &Path) -> PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();

    directory.join(format!("inject-status-{}-{nonce}.json", std::process::id()))
}

fn keep_latest_report(launch_status: &Path, stable_status: &Path) {
    if !launch_status.exists() {
        return;
    }

    if let Err(error) = fs::copy(launch_status, stable_status) {
        warn!(
            %error,
            source = %launch_status.display(),
            destination = %stable_status.display(),
            "could not keep the latest Windows hook report"
        );
    }

    if let Err(error) = fs::remove_file(launch_status) {
        warn!(%error, path = %launch_status.display(), "could not remove the per-launch hook report");
    }
}

fn native_settings_ready(report: &InjectReport, client: &Path) -> bool {
    let resolved = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    let report_image = resolved(Path::new(&report.image));
    let client = resolved(client);

    if !report_image
        .to_string_lossy()
        .eq_ignore_ascii_case(&client.to_string_lossy())
    {
        return false;
    }

    NATIVE_SETTINGS.iter().all(|wanted| {
        report.hooks.iter().any(|hook| {
            let id_matches = if *wanted == "settings-body" {
                settings_hook(&hook.id)
            } else {
                hook.id == *wanted
            };

            id_matches && hook.state == HookState::Installed
        })
    })
}

async fn wait_for_native_settings(status: &Path, client: &Path, child: &mut Child) -> bool {
    let started = Instant::now();

    loop {
        if let Ok(report) = InjectReport::load(status) {
            let ready = native_settings_ready(&report, client);

            info!(
                installed = report.installed(),
                hooks = report.hooks.len(),
                native_settings = ready,
                "Windows in-client hooks reported"
            );
            return ready;
        }

        if child.try_wait().ok().flatten().is_some() || started.elapsed() >= STATUS_WAIT {
            return false;
        }

        tokio::time::sleep(STATUS_POLL).await;
    }
}

struct NativeLaunch {
    shim: PathBuf,
    cache: PathBuf,
    stable_status: PathBuf,
    data_directory: PathBuf,
    control: Option<String>,
}

impl NativeLaunch {
    fn configure(&self, command: &mut Command, client: &Path, status: &Path) {
        command
            .env(SHIM_INJECT_CLIENT_ENV, client)
            .env(INJECT_STATUS_ENV, status)
            .env(INJECT_CACHE_ENV, &self.cache);

        if let Some(control) = &self.control {
            command.env(CONTROL_SOCKET_ENV, control);
        }
    }

    fn start(
        &self,
        clients: &Clients,
        command: &mut Command,
        client: &Path,
    ) -> Result<(Child, Option<PathBuf>), LaunchError> {
        let status = launch_status_path(&self.data_directory);

        if let Err(error) = fs::remove_file(&status)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            warn!(%error, path = %status.display(), "could not clear the per-launch hook report");
        }

        self.configure(command, client, &status);

        let child = clients
            .start_suspended(command)
            .map_err(|source| LaunchError::Spawn {
                path: client.to_owned(),
                source,
            })?;

        if let Err(error) = inject::load_and_resume(&child, &self.shim) {
            warn!(%error, "loading the native injection DLL failed");
            clients
                .resume(&child)
                .map_err(|source| LaunchError::Spawn {
                    path: client.to_owned(),
                    source,
                })?;
            return Ok((child, None));
        }

        Ok((child, Some(status)))
    }
}

struct Following<'a> {
    clients: &'a Clients,
    phoenix: &'a PhoenixConfig,
    port: u16,
    front: watch::Sender<Option<u32>>,
    native: Option<&'a NativeLaunch>,
}

impl Following<'_> {
    async fn until_the_last_exits(&self, child: &mut Child) -> Result<ExitStatus, LaunchError> {
        let mut course = Course::default();

        loop {
            self.front.send_replace(child.id());

            let status = child.wait().await.map_err(LaunchError::Wait)?;

            self.front.send_replace(None);

            match self.successor(&mut course).await? {
                Some(replacement) => *child = replacement,
                None => return Ok(status),
            }
        }
    }

    async fn successor(&self, course: &mut Course) -> Result<Option<Child>, LaunchError> {
        loop {
            let seen = self.clients.sightings();

            self.forget_exited(&seen);

            match course.step(Instant::now(), &seen) {
                Step::Wait => {}
                Step::Follow(client) => self.follow(client),
                Step::End => return Ok(None),

                Step::Replace => match self.replacement() {
                    Some(install) => {
                        course.replaced();
                        return self.replace_with(&install).map(Some);
                    }

                    None => course.stop_replacing(),
                },
            }

            tokio::time::sleep(FOLLOW_POLL).await;
        }
    }

    fn forget_exited(&self, seen: &[Sighting]) {
        self.front.send_if_modified(|front| {
            let exited = front.is_some_and(|pid| seen.iter().all(|sighting| sighting.pid != pid));

            if exited {
                *front = None;
            }

            exited
        });
    }

    fn follow(&self, client: Sighting) {
        if self.front.send_replace(Some(client.pid)) == Some(client.pid) {
            return;
        }

        if client.route == Route::Direct {
            warn!(
                pid = client.pid,
                "Phoenix restarted itself without the proxy and runs without network plugins; quit it and start it through vibecord again"
            );
        } else {
            info!(
                pid = client.pid,
                "Phoenix restarted itself; vibecord stays with it"
            );
        }
    }

    fn replacement(&self) -> Option<Install> {
        match phoenix::locate(self.phoenix) {
            Ok(install) if self.clients.can_follow(&install) => Some(install),

            Ok(install) => {
                warn!(launcher = %install.launcher.display(), "the newest Phoenix is not beside the one vibecord started");
                None
            }

            Err(error) => {
                warn!(%error, "the newest Phoenix was not found");
                None
            }
        }
    }

    fn replace_with(&self, install: &Install) -> Result<Child, LaunchError> {
        warn!(
            version = %install.version_label(),
            "Phoenix restarted itself without the proxy; starting it again with plugins"
        );

        let mut command = command(&install.launcher, self.port, self.phoenix.args.iter())?;

        self.clients.stop();

        match self.native {
            Some(native) => native
                .start(self.clients, &mut command, &install.launcher)
                .map(|(child, _)| child),
            None => self
                .clients
                .start(&mut command)
                .map_err(|source| LaunchError::Spawn {
                    path: install.launcher.clone(),
                    source,
                }),
        }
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
        certificate,
        updates,
    } = session;

    let mut command = command(
        &install.launcher,
        port,
        config.phoenix.args.iter().chain(extra_args),
    )?;
    let mut interrupt = windows::ctrl_c().map_err(LaunchError::Signals)?;
    let mut cancel = windows::ctrl_break().map_err(LaunchError::Signals)?;
    let mut close = windows::ctrl_close().map_err(LaunchError::Signals)?;
    let mut shutdown = windows::ctrl_shutdown().map_err(LaunchError::Signals)?;

    let thumbprint = trust::thumbprint(&certificate).map_err(LaunchError::Trust)?;

    eprintln!(
        "Adding a temporary CA to this Windows user's trusted roots. Other apps may trust it too. Keep this terminal open until Discord exits.\nCertificate thumbprint  {thumbprint}"
    );

    let store = trust::Store::current_user_roots().map_err(LaunchError::Trust)?;
    let mut root = store.add(&certificate).map_err(LaunchError::Trust)?;
    let clients = Clients::of(install, port)?;
    let control = match proxy.bind_control(
        About {
            inject: config.inject.enabled,
            version: update::short_version(),
            config_file: paths.config_file.clone(),
            data_dir: paths.data_directory.clone(),
            sync: Arc::new(ProfileReport::new(&paths.data_directory)),
        },
        Arc::clone(&updates),
    ) {
        Ok(control) => Some(control),

        Err(error) => {
            warn!(%error, "the Windows control endpoint is unavailable");
            None
        }
    };
    let control_endpoint = control
        .as_ref()
        .map(|control| control.endpoint().to_owned());

    if let Some(control) = control {
        tokio::spawn(async move {
            if let Err(error) = control.run().await {
                warn!(%error, "the Windows control endpoint stopped");
            }
        });
    }

    let native = (config.inject.enabled && native_shim(&paths.shim)).then(|| NativeLaunch {
        shim: paths.shim.clone(),
        cache: paths.inject_cache.clone(),
        stable_status: paths.inject_status.clone(),
        data_directory: paths.data_directory.clone(),
        control: control_endpoint,
    });
    let (mut child, launch_status) = match &native {
        Some(native) => native.start(&clients, &mut command, &install.launcher)?,
        None => (
            clients
                .start(&mut command)
                .map_err(|source| LaunchError::Spawn {
                    path: install.launcher.clone(),
                    source,
                })?,
            None,
        ),
    };

    let native_ready = match (&native, launch_status) {
        (Some(native), Some(status)) => {
            let ready = wait_for_native_settings(&status, &install.launcher, &mut child).await;

            keep_latest_report(&status, &native.stable_status);
            ready
        }

        _ => false,
    };

    info!(
        pid = child.id(),
        native = native_ready,
        "Windows network plugins active"
    );

    let (front, panel_client) = watch::channel(child.id());
    let _panel = config
        .inject
        .enabled
        .then(|| (!native_ready).then(|| panel::start(panel_client, paths, &proxy, updates)))
        .flatten();

    let following = Following {
        clients: &clients,
        phoenix: &config.phoenix,
        port,
        front,
        native: native.as_ref(),
    };
    let serving = proxy.run_connect(|address| {
        clients.admits(address).unwrap_or_else(|error| {
            warn!(%error, "could not verify the local proxy client");
            false
        })
    });

    let outcome = tokio::select! {
        status = following.until_the_last_exits(&mut child) => status,
        result = serving => {
            Err(result.err().map_or(LaunchError::ProxyStopped, LaunchError::Proxy))
        }
        _ = async {
            tokio::select! {
                _ = interrupt.recv() => {}
                _ = cancel.recv() => {}
                _ = close.recv() => {}
                _ = shutdown.recv() => {}
            }
        } => {
            clients.stop();

            let _ = child.start_kill();

            child.wait().await.map_err(LaunchError::Wait)
        }
    };

    clients.stop();

    let _ = child.start_kill();

    root.remove().map_err(LaunchError::RemoveTrust)?;
    info!("removed the temporary vibecord certificate");

    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_child_gets_the_proxy_and_arguments_keep_their_order() {
        let path = Path::new(r"C:\Program Files\Discord\Discord.exe");
        let args = ["--start-minimized".to_owned(), "with spaces".to_owned()];

        let child = command(path, 1234, args.iter()).unwrap();
        let child = child.as_std();

        assert_eq!(child.get_program(), path);
        assert_eq!(child.get_envs().count(), 0);
        assert_eq!(
            child.get_args().collect::<Vec<_>>(),
            [
                "--proxy-server=http://127.0.0.1:1234",
                "--start-minimized",
                "with spaces"
            ]
        );
        assert!(matches!(
            command(path, 1234, ["--proxy-server=other".to_owned()].iter()),
            Err(LaunchError::ConflictingProxy)
        ));
    }
}
