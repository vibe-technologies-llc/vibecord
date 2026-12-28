use std::{
    thread,
    time::{Duration, Instant},
};

use parking_lot::Mutex;
use tracing::warn;
use vibecord_control::{AboutView, Client, ClientError, Saved};

use super::{
    main_thread::{self, Job},
    settings_view,
};

const WATCH_THREAD: &str = "vibecord-update-watch";
const REQUEST_THREAD: &str = "vibecord-update-request";
const POLL_EVERY: Duration = Duration::from_millis(500);
const LINGER_AFTER_A_CLICK: Duration = Duration::from_secs(10);
const CONTROL_TIMEOUT: Duration = Duration::from_secs(5);

struct Watch {
    running: bool,
    linger_until: Option<Instant>,
}

static WATCH: Mutex<Watch> = Mutex::new(Watch {
    running: false,
    linger_until: None,
});

fn keeps_watching(about: &AboutView, lingering: bool) -> bool {
    about
        .update
        .as_ref()
        .is_some_and(|update| lingering || update.stage.is_busy())
}

fn client() -> Result<Client, ClientError> {
    Client::from_env(CONTROL_TIMEOUT)
}

fn redraw_page() {
    main_thread::run_on_main_thread(Job::RefreshMainWindow);
}

fn publish(about: AboutView) {
    if settings_view::learn_about(about) {
        redraw_page();
    }
}

fn goes_on(about: Option<&AboutView>) -> bool {
    let mut watch = WATCH.lock();

    let lingering = watch
        .linger_until
        .is_some_and(|until| Instant::now() < until);

    watch.running = about.is_some_and(|about| keeps_watching(about, lingering));

    watch.running
}

fn poll() {
    loop {
        thread::sleep(POLL_EVERY);

        let about = client()
            .and_then(|mut client| client.about())
            .inspect_err(|error| warn!(%error, "watching the vibecord update failed"))
            .ok();

        if let Some(about) = &about {
            publish(about.clone());
        }

        if !goes_on(about.as_ref()) {
            return;
        }
    }
}

pub fn watch() {
    let mut watch = WATCH.lock();

    if watch.running {
        return;
    }

    match thread::Builder::new().name(WATCH_THREAD.into()).spawn(poll) {
        Ok(_) => watch.running = true,
        Err(error) => warn!(%error, "starting the vibecord update watch failed"),
    }
}

fn after_a_click(send: impl FnOnce() + Send + 'static) {
    WATCH.lock().linger_until = Some(Instant::now() + LINGER_AFTER_A_CLICK);

    let spawned = thread::Builder::new()
        .name(REQUEST_THREAD.into())
        .spawn(move || {
            send();
            watch();
        });

    if let Err(error) = spawned {
        warn!(%error, "starting a vibecord update request failed");
    }
}

pub fn request_update() {
    after_a_click(|| match client().and_then(|mut client| client.update()) {
        Ok(about) => publish(about),
        Err(error) => warn!(%error, "asking for an update from the vibecord page failed"),
    });
}

pub fn set_automatic(enabled: bool) {
    settings_view::show_automatic_updates(enabled);

    after_a_click(move || {
        match client().and_then(|mut client| client.set_automatic_updates(enabled)) {
            Ok((about, saved)) => {
                if let Saved::SessionOnly { detail } = saved {
                    warn!(detail, "the automatic updates switch could not be saved");
                }

                publish(about);
            }

            Err(error) => {
                warn!(%error, "changing automatic updates from the vibecord page failed");
                settings_view::show_automatic_updates(!enabled);
                redraw_page();
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use vibecord_control::{UpdateStage, UpdateView};

    use super::*;

    #[test]
    fn the_watch_lasts_while_the_update_is_busy_or_just_after_a_click() {
        let about = |stage: Option<UpdateStage>| AboutView {
            version: "0.3.0".into(),
            inject: true,
            config_file: PathBuf::from("config.toml"),
            data_dir: PathBuf::from("data"),
            update: stage.map(|stage| UpdateView {
                automatic: true,
                stage,
            }),
            sync: None,
        };

        let checking = about(Some(UpdateStage::Checking));
        let current = about(Some(UpdateStage::Current));
        let without = about(None);

        assert!(keeps_watching(&checking, false));
        assert!(keeps_watching(&current, true));
        assert!(!keeps_watching(&current, false));
        assert!(!keeps_watching(&without, true));
    }
}
