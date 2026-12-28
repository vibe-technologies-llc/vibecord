use std::{sync::Arc, time::Duration};

use tokio::{
    sync::{Semaphore, mpsc},
    time::sleep,
};
use tracing::{debug, warn};
use vibecord_plugin_api::{Fetch, MAX_FETCHES_PER_ROUND};

use crate::{Shared, fetch::Fetcher, host::BackgroundWork, socket};

pub(crate) const QUEUE_DEPTH: usize = 64;
const CONCURRENT_REQUESTS: usize = 4;

struct Limited {
    running: Arc<Semaphore>,
    admitted: Arc<Semaphore>,
}

impl Limited {
    fn new(concurrent: usize, waiting: usize) -> Self {
        Self {
            running: Arc::new(Semaphore::new(concurrent)),
            admitted: Arc::new(Semaphore::new(concurrent + waiting)),
        }
    }

    fn spawn(&self, job: impl Future<Output = ()> + Send + 'static) -> bool {
        let Ok(place) = Arc::clone(&self.admitted).try_acquire_owned() else {
            return false;
        };
        let running = Arc::clone(&self.running);

        tokio::spawn(async move {
            if let Ok(_slot) = running.acquire_owned().await {
                job.await;
            }

            drop(place);
        });

        true
    }
}

async fn fetch(
    shared: Arc<Shared>,
    plugin: &'static str,
    generation: u64,
    mut fetches: Vec<Fetch>,
) {
    if fetches.len() > MAX_FETCHES_PER_ROUND {
        warn!(
            plugin,
            asked = fetches.len(),
            "a plugin asked for too many background fetches; the rest are dropped"
        );
        fetches.truncate(MAX_FETCHES_PER_ROUND);
    }

    let session = shared.latest_session.lock().clone();
    let fetched = Fetcher::new(Arc::clone(&shared), plugin, session)
        .run_all(fetches)
        .await;
    let dispatches = shared
        .plugins
        .background_fetched(plugin, generation, &fetched);

    debug!(
        plugin,
        fetched = fetched.len(),
        pushed = dispatches.len(),
        "ran a plugin's background fetches"
    );

    if !dispatches.is_empty() {
        shared.app.publish(dispatches);
    }
}

pub(crate) async fn run(shared: Arc<Shared>, mut requests: mpsc::Receiver<BackgroundWork>) {
    let fetching = Limited::new(CONCURRENT_REQUESTS, QUEUE_DEPTH);

    while let Some(work) = requests.recv().await {
        match work {
            BackgroundWork::Fetch {
                plugin,
                generation,
                fetches,
            } => {
                let job = fetch(Arc::clone(&shared), plugin, generation, fetches);

                if !fetching.spawn(job) {
                    warn!(
                        plugin,
                        "too many background fetches are waiting; dropping these"
                    );
                }
            }

            BackgroundWork::Gateway { plugin, command } => {
                debug!(
                    plugin,
                    op = command.op.0,
                    "sending a plugin's gateway command"
                );
                shared.app.send_upstream(command);
            }

            BackgroundWork::Socket(connection) => {
                let shared = Arc::clone(&shared);
                let (plugin, serial) = (connection.plugin, connection.serial);

                tokio::spawn(socket::run(connection, move |event| {
                    shared.plugins.socket_event(plugin, serial, &event);
                }));
            }

            BackgroundWork::Timer {
                plugin,
                generation,
                after_millis,
            } => {
                let shared = Arc::clone(&shared);

                tokio::spawn(async move {
                    sleep(Duration::from_millis(after_millis)).await;
                    shared.plugins.timer_fired(plugin, generation);
                });
            }

            BackgroundWork::Switched { plugin } => {
                if let Ok(state) = shared.plugins.plugin(plugin) {
                    let _ = shared.app.save_enabled(state.meta.id, state.enabled);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::oneshot;

    use super::*;

    #[tokio::test]
    async fn busy_slots_hold_back_jobs_without_holding_back_the_caller() {
        let limited = Limited::new(1, 1);
        let (release, held) = oneshot::channel::<()>();
        let (done, mut finished) = mpsc::channel(2);

        let first = limited.spawn(async move {
            let _ = held.await;
        });
        let second = limited.spawn(async move {
            let _ = done.send(()).await;
        });
        let third = limited.spawn(async {});

        assert!(first && second && !third);
        assert!(finished.try_recv().is_err());

        let _ = release.send(());

        assert_eq!(finished.recv().await, Some(()));
    }
}
