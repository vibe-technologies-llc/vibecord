use std::{
    fs, io,
    net::SocketAddr,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use tokio::process::{Child, Command};
use tracing::{debug, warn};
use vibecord_surface::{install_version, is_same_client, path_in_install};

use super::{
    follow::{Role, Route, Sighting},
    job::Job,
    panel, peer, proxy_argument,
};
use crate::{
    launch::LaunchError,
    phoenix::{Access, Install, ProcessHandle},
};

const STOP_LIMIT: Duration = Duration::from_secs(3);
const STOP_POLL: Duration = Duration::from_millis(10);

#[derive(Clone, Debug)]
struct Layout {
    root: PathBuf,
    launcher: PathBuf,
}

impl Layout {
    fn resolve(install: &Install) -> Result<Self, LaunchError> {
        let resolved = |path: &Path| {
            fs::canonicalize(path).map_err(|source| LaunchError::ResolveInstall {
                path: path.to_owned(),
                source,
            })
        };

        Ok(Self {
            root: resolved(&install.root)?,
            launcher: resolved(&install.launcher)?,
        })
    }

    fn role(&self, executable: &Path) -> Role {
        if path_in_install(&self.root, executable).is_some() {
            return if is_same_client(&self.root, &self.launcher, executable) {
                Role::Client
            } else {
                Role::Helper
            };
        }

        let versioned = self
            .root
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| install_version(name).is_some());
        let beside = self
            .root
            .parent()
            .is_some_and(|discord| executable.starts_with(discord));

        if versioned && beside {
            Role::Updater
        } else {
            Role::Stranger
        }
    }

    fn role_of(&self, process: &ProcessHandle) -> Role {
        process
            .executable()
            .and_then(|executable| fs::canonicalize(executable).ok())
            .map_or(Role::Stranger, |executable| self.role(&executable))
    }
}

fn route(command_line: Option<&str>, port: u16) -> Route {
    let wanted = proxy_argument(port);

    match command_line {
        None => Route::Unknown,

        Some(line)
            if line
                .split_whitespace()
                .any(|word| word.trim_matches('"') == wanted) =>
        {
            Route::Proxied
        }

        Some(_) => Route::Direct,
    }
}

pub(super) struct Clients {
    job: Job,
    layout: Layout,
    port: u16,
}

impl Clients {
    pub(super) fn of(install: &Install, port: u16) -> Result<Self, LaunchError> {
        Ok(Self {
            job: Job::new().map_err(LaunchError::CreateJob)?,
            layout: Layout::resolve(install)?,
            port,
        })
    }

    pub(super) fn start(&self, command: &mut Command) -> io::Result<Child> {
        self.job.start(command)
    }

    pub(super) fn start_suspended(&self, command: &mut Command) -> io::Result<Child> {
        self.job.start_suspended(command)
    }

    pub(super) fn resume(&self, child: &Child) -> io::Result<()> {
        self.job.resume(child)
    }

    pub(super) fn can_follow(&self, install: &Install) -> bool {
        fs::canonicalize(&install.launcher)
            .is_ok_and(|launcher| self.layout.role(&launcher) == Role::Client)
    }

    pub(super) fn admits(&self, address: SocketAddr) -> io::Result<bool> {
        let Some(pid) = peer::owner(address, self.port)? else {
            return Ok(false);
        };

        let Some(pinned) = ProcessHandle::open(pid, Access::Inspect) else {
            return Ok(false);
        };

        Ok(self.job.contains(&pinned)?
            && self.layout.role_of(&pinned).belongs_to_phoenix()
            && peer::owner(address, self.port)? == Some(pid))
    }

    fn members(&self, access: Access) -> Vec<(ProcessHandle, Role)> {
        self.job
            .processes()
            .inspect_err(|error| warn!(%error, "could not list Phoenix's processes"))
            .unwrap_or_default()
            .into_iter()
            .filter_map(|pid| ProcessHandle::open(pid, access))
            .filter(|process| self.job.contains(process).unwrap_or(false))
            .map(|process| {
                let role = self.layout.role_of(&process);

                (process, role)
            })
            .collect()
    }

    pub(super) fn sightings(&self) -> Vec<Sighting> {
        self.members(Access::Inspect)
            .into_iter()
            .map(|(process, role)| Sighting {
                pid: process.pid(),
                role,
                window: role == Role::Client && panel::has_window(process.pid()),
                route: route(process.command_line().as_deref(), self.port),
            })
            .collect()
    }

    pub(super) fn stop(&self) {
        let deadline = Instant::now() + STOP_LIMIT;

        loop {
            let running: Vec<ProcessHandle> = self
                .members(Access::Stop)
                .into_iter()
                .filter_map(|(process, role)| role.belongs_to_phoenix().then_some(process))
                .collect();

            if running.is_empty() {
                return;
            }

            if Instant::now() >= deadline {
                warn!(
                    processes = running.len(),
                    "some of Phoenix's processes did not stop"
                );
                return;
            }

            for process in &running {
                if let Err(error) = process.terminate() {
                    debug!(pid = process.pid(), %error, "a Phoenix process could not be stopped");
                }
            }

            for process in &running {
                process.exits_within(deadline.saturating_duration_since(Instant::now()));
            }

            thread::sleep(STOP_POLL);
        }
    }
}

impl Drop for Clients {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use std::{
        env,
        net::{Ipv4Addr, TcpListener, TcpStream},
        process,
    };

    use tokio::sync::watch;

    use super::*;
    use crate::{config::PhoenixConfig, launch::windows::Following};

    const CONNECT_TO: &str = "VIBECORD_TEST_CONNECT_TO";
    const RESTART_FIRST: &str = "VIBECORD_TEST_RESTART_FIRST";
    const HELPER: &str = "launch::windows::clients::tests::connects_and_waits_when_asked";

    fn layout(root: &str) -> Layout {
        Layout {
            root: root.into(),
            launcher: Path::new(root).join("Discord.exe"),
        }
    }

    fn this_test_binary() -> Install {
        let launcher = env::current_exe().unwrap();

        Install {
            root: launcher.parent().unwrap().to_owned(),
            version: Vec::new(),
            launcher,
        }
    }

    fn helper(port: u16) -> Command {
        let mut command = Command::new(env::current_exe().unwrap());

        command
            .args(["--exact", HELPER])
            .env(CONNECT_TO, port.to_string())
            .stdout(process::Stdio::null())
            .kill_on_drop(true);
        command
    }

    #[test]
    #[allow(clippy::zombie_processes)]
    fn connects_and_waits_when_asked() {
        let Some(port) = env::var(CONNECT_TO)
            .ok()
            .and_then(|port| port.parse::<u16>().ok())
        else {
            return;
        };

        if env::var_os(RESTART_FIRST).is_some() {
            process::Command::new(env::current_exe().unwrap())
                .args(["--exact", HELPER])
                .env_remove(RESTART_FIRST)
                .spawn()
                .unwrap();
            return;
        }

        let _connection = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();

        thread::sleep(Duration::from_secs(60));
    }

    #[test]
    fn a_role_comes_from_whole_resolved_path_components() {
        let layout = layout(r"\\?\C:\Users\a\AppData\Local\Discord\phoenix-2.0.1");
        let role = |path: &str| {
            layout.role(&Path::new(r"\\?\C:\Users\a\AppData\Local\Discord").join(path))
        };

        assert_eq!(role(r"phoenix-2.0.1\Discord.exe"), Role::Client);
        assert_eq!(role(r"phoenix-2.0.2\Discord.exe"), Role::Client);
        assert_eq!(role(r"phoenix-2.0.1\discord_media.exe"), Role::Helper);
        assert_eq!(role(r"phoenix-2.0.1-evil\Discord.exe"), Role::Updater);
        assert_eq!(role(r"phoenix-2.0.10x\Discord.exe"), Role::Updater);
        assert_eq!(role("Update.exe"), Role::Updater);
        assert_eq!(role(r"app-1.0.1\Discord.exe"), Role::Updater);
        assert_eq!(
            layout.role(Path::new(
                r"\\?\C:\Users\a\AppData\Local\Discord2\phoenix-2.0.1\Discord.exe"
            )),
            Role::Stranger
        );
        assert_eq!(
            layout.role(Path::new(
                r"\\?\D:\Users\a\AppData\Local\Discord\phoenix-2.0.1\Discord.exe"
            )),
            Role::Stranger
        );
        assert!(!Role::Updater.belongs_to_phoenix());
    }

    #[test]
    fn an_install_without_a_version_has_no_updater_or_siblings() {
        let layout = layout(r"\\?\C:\Discord\nightly");

        assert_eq!(
            layout.role(Path::new(r"\\?\C:\Discord\nightly\Discord.exe")),
            Role::Client
        );
        assert_eq!(
            layout.role(Path::new(r"\\?\C:\Discord\phoenix-2.0.1\Discord.exe")),
            Role::Stranger
        );
    }

    #[test]
    fn a_client_is_proxied_only_with_this_launchs_argument() {
        let line = r#""C:\D\Discord.exe" --proxy-server=http://127.0.0.1:1234 --x"#;
        let quoted = r#"C:\D\Discord.exe "--proxy-server=http://127.0.0.1:1234""#;

        assert_eq!(route(Some(line), 1234), Route::Proxied);
        assert_eq!(route(Some(quoted), 1234), Route::Proxied);
        assert_eq!(route(Some(line), 123), Route::Direct);
        assert_eq!(route(Some("Discord.exe"), 1234), Route::Direct);
        assert_eq!(route(None, 1234), Route::Unknown);
    }

    #[tokio::test]
    async fn only_processes_started_here_are_admitted_and_stopped() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();

        let clients = Clients::of(&this_test_binary(), port).unwrap();

        let mut ours = clients.start(&mut helper(port)).unwrap();
        let (_ours, address) = listener.accept().unwrap();

        assert!(clients.admits(address).unwrap());
        assert!(
            clients
                .sightings()
                .iter()
                .any(|seen| Some(seen.pid) == ours.id()
                    && seen.role == Role::Client
                    && seen.route != Route::Proxied)
        );

        let mut foreign = helper(port).spawn().unwrap();
        let (_foreign, address) = listener.accept().unwrap();

        assert!(!clients.admits(address).unwrap());

        let _own = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        let (_accepted, address) = listener.accept().unwrap();

        assert!(!clients.admits(address).unwrap());

        clients.stop();

        assert!(clients.sightings().is_empty());
        assert!(!ours.wait().await.unwrap().success());
        assert!(foreign.try_wait().unwrap().is_none());

        foreign.kill().await.unwrap();
    }

    #[tokio::test]
    async fn dropping_the_clients_stops_them() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let clients = Clients::of(&this_test_binary(), port).unwrap();

        let mut child = clients.start(&mut helper(port)).unwrap();
        let _connection = listener.accept().unwrap();

        assert!(child.try_wait().unwrap().is_none());

        drop(clients);

        assert!(!child.wait().await.unwrap().success());
    }

    #[tokio::test]
    async fn a_client_that_restarts_itself_is_followed_until_the_new_one_exits() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let clients = Clients::of(&this_test_binary(), port).unwrap();
        let phoenix = PhoenixConfig::default();

        let following = Following {
            clients: &clients,
            phoenix: &phoenix,
            port,
            front: watch::channel(None).0,
            native: None,
        };

        let mut child = clients.start(helper(port).env(RESTART_FIRST, "1")).unwrap();

        let first = child.id();
        let run = following.until_the_last_exits(&mut child);

        tokio::pin!(run);

        let still_running = tokio::time::timeout(Duration::from_secs(4), &mut run).await;
        let (_connection, address) = listener.accept().unwrap();
        let successor = peer::owner(address, port).unwrap();

        assert!(still_running.is_err());
        assert_ne!(successor, first);
        assert!(clients.admits(address).unwrap());

        clients.stop();

        let ended = tokio::time::timeout(Duration::from_secs(10), run).await;

        assert!(ended.unwrap().unwrap().success());
    }

    #[tokio::test]
    async fn a_process_in_the_job_from_elsewhere_is_neither_admitted_nor_stopped() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let elsewhere = env::temp_dir().join(format!("vibecord-elsewhere-{port}"));

        fs::create_dir_all(&elsewhere).unwrap();

        let install = Install {
            root: elsewhere.clone(),
            version: Vec::new(),
            launcher: env::current_exe().unwrap(),
        };
        let clients = Clients::of(&install, port).unwrap();

        let mut child = clients.start(&mut helper(port)).unwrap();
        let (_connection, address) = listener.accept().unwrap();

        assert!(!clients.admits(address).unwrap());

        clients.stop();

        assert!(child.try_wait().unwrap().is_none());

        child.kill().await.unwrap();
        fs::remove_dir(elsewhere).unwrap();
    }
}
