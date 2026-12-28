mod clients;
mod follow;
mod job;
pub(super) mod panel;
mod peer;
mod trust;

use std::{
    path::Path,
    process::ExitStatus,
    time::{Duration, Instant},
};

use tokio::{
    process::{Child, Command},
    signal::windows,
    sync::watch,
};
use tracing::{info, warn};

use self::{
    clients::Clients,
    follow::{Course, Route, Sighting, Step},
};
use super::{LaunchError, Session};
use crate::{
    config::PhoenixConfig,
    phoenix::{self, Install},
};

const FOLLOW_POLL: Duration = Duration::from_millis(500);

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

struct Following<'a> {
    clients: &'a Clients,
    phoenix: &'a PhoenixConfig,
    port: u16,
    front: watch::Sender<Option<u32>>,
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
        self.clients
            .start(&mut command)
            .map_err(|source| LaunchError::Spawn {
                path: install.launcher.clone(),
                source,
            })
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
    let mut child = clients
        .start(&mut command)
        .map_err(|source| LaunchError::Spawn {
            path: install.launcher.clone(),
            source,
        })?;

    info!(pid = child.id(), "Windows network plugins active");

    let (front, panel_client) = watch::channel(child.id());
    let _panel = config
        .inject
        .enabled
        .then(|| panel::start(panel_client, paths, &proxy, updates));

    let following = Following {
        clients: &clients,
        phoenix: &config.phoenix,
        port,
        front,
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
