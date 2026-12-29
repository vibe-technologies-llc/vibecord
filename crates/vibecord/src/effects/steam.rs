use std::process::Stdio;
#[cfg(unix)]
use std::{fs, path::Path};

use tokio::process::Command;
use tracing::{debug, warn};
use vibecord_plugin_api::SteamStatus;
#[cfg(windows)]
use windows_registry::CURRENT_USER;

#[cfg(windows)]
use crate::phoenix::{Access, ProcessHandle};

#[cfg(unix)]
const OPENER: &str = "xdg-open";
#[cfg(windows)]
const OPENER: &str = "explorer.exe";

#[cfg(windows)]
const ACTIVE_PROCESS_KEY: &str = r"Software\Valve\Steam\ActiveProcess";
#[cfg(windows)]
const PID_VALUE: &str = "pid";

fn link(status: SteamStatus) -> &'static str {
    match status {
        SteamStatus::Online => "steam://friends/status/online",
        SteamStatus::Away => "steam://friends/status/away",
        SteamStatus::Busy => "steam://friends/status/busy",
        SteamStatus::Invisible => "steam://friends/status/invisible",
        SteamStatus::Offline => "steam://friends/status/offline",
    }
}

#[cfg(unix)]
fn is_running_at(pid_file: &Path, proc_root: &Path) -> bool {
    let Ok(contents) = fs::read_to_string(pid_file) else {
        return false;
    };
    let Ok(pid) = contents.trim().parse::<u32>() else {
        return false;
    };

    if pid == 0 {
        return false;
    }

    let comm = proc_root.join(pid.to_string()).join("comm");
    let Ok(name) = fs::read_to_string(comm) else {
        return false;
    };

    name.trim().eq_ignore_ascii_case("steam")
}

#[cfg(unix)]
fn is_running() -> bool {
    let Some(home) = dirs::home_dir() else {
        return false;
    };

    is_running_at(&home.join(".steam").join("steam.pid"), Path::new("/proc"))
}

#[cfg(windows)]
fn is_running() -> bool {
    let Ok(key) = CURRENT_USER.open(ACTIVE_PROCESS_KEY) else {
        return false;
    };
    let Ok(pid) = key.get_u32(PID_VALUE) else {
        return false;
    };

    pid != 0 && ProcessHandle::open(pid, Access::Look).is_some_and(|process| process.is_alive())
}

pub(super) fn apply(plugin: &'static str, status: SteamStatus) {
    tokio::spawn(async move {
        let running = tokio::task::spawn_blocking(is_running)
            .await
            .unwrap_or(false);

        if !running {
            debug!(
                plugin,
                ?status,
                "Steam is not running; leaving its status alone"
            );
            return;
        }

        let target = link(status);
        let child = Command::new(OPENER)
            .arg(target)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();

        let mut child = match child {
            Ok(child) => child,

            Err(error) => {
                warn!(
                    plugin,
                    ?status,
                    %error,
                    "starting {OPENER} to set Steam status failed"
                );
                return;
            }
        };

        match child.wait().await {
            Ok(exit) if cfg!(windows) || exit.success() => {
                debug!(plugin, ?status, "updated Steam status");
            }

            Ok(exit) => {
                warn!(
                    plugin,
                    ?status,
                    %exit,
                    "{OPENER} exited unsuccessfully while setting Steam status"
                );
            }

            Err(error) => {
                warn!(
                    plugin,
                    ?status,
                    %error,
                    "waiting for {OPENER} to set Steam status failed"
                );
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_status_maps_to_its_steam_link() {
        assert_eq!(link(SteamStatus::Online), "steam://friends/status/online");
        assert_eq!(link(SteamStatus::Away), "steam://friends/status/away");
        assert_eq!(link(SteamStatus::Busy), "steam://friends/status/busy");
        assert_eq!(
            link(SteamStatus::Invisible),
            "steam://friends/status/invisible"
        );
        assert_eq!(link(SteamStatus::Offline), "steam://friends/status/offline");
    }

    #[cfg(unix)]
    #[test]
    fn running_check_requires_a_live_steam_process() {
        use std::{
            path::PathBuf,
            time::{SystemTime, UNIX_EPOCH},
        };

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root: PathBuf =
            std::env::temp_dir().join(format!("vibecord-steam-{}-{nanos}", std::process::id()));
        let pid_file = root.join("steam.pid");
        let proc_root = root.join("proc");

        fs::create_dir_all(&proc_root).unwrap();

        assert!(!is_running_at(&pid_file, &proc_root));

        fs::write(&pid_file, "not-a-pid\n").unwrap();

        assert!(!is_running_at(&pid_file, &proc_root));

        fs::write(&pid_file, "4242\n").unwrap();

        assert!(!is_running_at(&pid_file, &proc_root));

        let comm_dir = proc_root.join("4242");

        fs::create_dir_all(&comm_dir).unwrap();
        fs::write(comm_dir.join("comm"), "bash\n").unwrap();

        assert!(!is_running_at(&pid_file, &proc_root));

        fs::write(comm_dir.join("comm"), "steam\n").unwrap();

        assert!(is_running_at(&pid_file, &proc_root));

        fs::remove_dir_all(&root).unwrap();
    }
}
