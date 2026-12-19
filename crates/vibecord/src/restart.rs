use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use vibecord_surface::SHIM_PROXY_PORT_ENV;

use crate::phoenix::{self, Process};

const SUCCESSOR_GRACE: Duration = Duration::from_secs(1);
const SUCCESSOR_POLL: Duration = Duration::from_millis(100);

#[derive(Clone, Debug)]
pub struct Lineage {
    root: PathBuf,
    client: PathBuf,
    port: String,
}

impl Lineage {
    pub fn new(root: &Path, client: &Path, port: u16) -> Self {
        Self {
            root: root.to_owned(),
            client: client.to_owned(),
            port: port.to_string(),
        }
    }

    pub fn running(&self) -> Vec<Process> {
        phoenix::running_clients(&self.root, &self.client)
            .unwrap_or_default()
            .into_iter()
            .filter(|process| process.was_given(SHIM_PROXY_PORT_ENV, &self.port))
            .collect()
    }

    pub async fn successors(&self) -> Vec<Process> {
        let mut waited = Duration::ZERO;

        loop {
            let running = self.running();

            if !running.is_empty() || waited >= SUCCESSOR_GRACE {
                return running;
            }

            tokio::time::sleep(SUCCESSOR_POLL).await;
            waited += SUCCESSOR_POLL;
        }
    }
}

pub fn newly_started<'a>(running: &'a [Process], known: Option<&Process>) -> Option<&'a Process> {
    if known.is_some_and(|known| running.contains(known)) {
        return None;
    }

    running.iter().find(|process| !process.is_helper())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client(pid: u32) -> Process {
        Process {
            pid,
            executable: "/d/phoenix-2.0.2/bin/discord-phoenix".into(),
            first_argument: None,
        }
    }

    #[test]
    fn a_restart_is_the_first_client_seen_once_the_known_one_is_gone() {
        let helper = Process {
            first_argument: Some("--phoenix-linux-relaunch".into()),
            ..client(10)
        };
        let before = [client(7), client(8)];
        let between = [helper.clone()];
        let after = [helper, client(11)];

        assert_eq!(newly_started(&before, Some(&client(7))), None);
        assert_eq!(newly_started(&between, Some(&client(7))), None);
        assert_eq!(newly_started(&after, Some(&client(7))), Some(&client(11)));
        assert_eq!(newly_started(&[], None), None);
    }
}
