use std::sync::Arc;

use tokio::sync::mpsc;
use tracing::{debug, warn};

use crate::{Shared, fetch::Fetcher, host::BackgroundFetch};

pub(crate) const QUEUE_DEPTH: usize = 64;
const MAX_FETCHES_PER_REQUEST: usize = 8;

pub(crate) async fn run(shared: Arc<Shared>, mut requests: mpsc::Receiver<BackgroundFetch>) {
    while let Some((plugin, mut fetches)) = requests.recv().await {
        if fetches.len() > MAX_FETCHES_PER_REQUEST {
            warn!(
                plugin,
                asked = fetches.len(),
                "a plugin asked for too many background fetches; the rest are dropped"
            );
            fetches.truncate(MAX_FETCHES_PER_REQUEST);
        }

        let session = shared.latest_session.lock().clone();
        let fetched = Fetcher::new(Arc::clone(&shared), session)
            .run_all(fetches)
            .await;
        let dispatches = shared.plugins.background_fetched(plugin, &fetched);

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
}
