pub(super) mod panel;
mod peer;
mod trust;

use std::{path::Path, process::ExitStatus};

use tokio::{process::Command, signal::windows};
use tracing::{info, warn};

use super::{LaunchError, Session};

pub fn trusted_roots() -> std::io::Result<Vec<String>> {
    trust::Store::current_user_roots()?.vibecord_roots()
}

fn command<'a>(
    launcher: &Path,
    port: u16,
    args: impl Iterator<Item = &'a String>,
) -> Result<Command, LaunchError> {
    let mut command = Command::new(launcher);

    command
        .arg(format!("--proxy-server=http://127.0.0.1:{port}"))
        .kill_on_drop(true);

    for arg in args {
        if arg.starts_with("--proxy-") || arg == "--no-proxy-server" {
            return Err(LaunchError::ConflictingProxy);
        }

        command.arg(arg);
    }

    Ok(command)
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
    let mut child = command.spawn().map_err(|source| LaunchError::Spawn {
        path: install.launcher.clone(),
        source,
    })?;

    let pid = child
        .id()
        .ok_or_else(|| LaunchError::Wait(std::io::Error::other("Phoenix exited before startup")))?;

    info!(pid, "Windows network plugins active");

    let _panel = config
        .inject
        .enabled
        .then(|| panel::start(pid, paths, &proxy, updates));

    let serving = proxy.run_connect(move |address| {
        peer::belongs_to(address, port, pid).unwrap_or_else(|error| {
            warn!(%error, "could not verify the local proxy client");
            false
        })
    });
    let outcome = tokio::select! {
        status = child.wait() => status.map_err(LaunchError::Wait),
        result = serving => {
            let _ = child.kill().await;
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
            let _ = child.start_kill();
            child.wait().await.map_err(LaunchError::Wait)
        }
    };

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
