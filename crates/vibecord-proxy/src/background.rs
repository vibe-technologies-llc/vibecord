use std::{sync::Arc, time::Duration};

use tokio::{
    sync::{Semaphore, mpsc},
    time::sleep,
};
use tracing::{debug, warn};
use vibecord_plugin_api::{Fetch, MAX_FETCHES_PER_ROUND};

use crate::{Shared, fetch::Fetcher, host::BackgroundWork};

pub(crate) const QUEUE_DEPTH: usize = 64;
const CONCURRENT_REQUESTS: usize = 4;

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
    let slots = Arc::new(Semaphore::new(CONCURRENT_REQUESTS));

    while let Some(work) = requests.recv().await {
        match work {
            BackgroundWork::Fetch {
                plugin,
                generation,
                fetches,
            } => {
                let Ok(slot) = Arc::clone(&slots).acquire_owned().await else {
                    break;
                };
                let shared = Arc::clone(&shared);

                tokio::spawn(async move {
                    fetch(shared, plugin, generation, fetches).await;
                    drop(slot);
                });
            }

            BackgroundWork::Gateway { plugin, command } => {
                debug!(
                    plugin,
                    op = command.op.0,
                    "sending a plugin's gateway command"
                );
                shared.app.send_upstream(command);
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
        }
    }
}
