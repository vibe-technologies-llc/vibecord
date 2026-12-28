use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use parking_lot::Mutex;
use tracing::warn;
use vibecord_control::{AboutView, Request, Response, Saved};

use super::control_feed::{Feed, Pace, fire, redraw};

const PACE: Pace = Pace {
    fresh_for: Duration::from_secs(2),
    retry_after: Duration::from_secs(2),
};
const WATCH_EVERY: Duration = Duration::from_millis(500);
const LINGER_AFTER_A_CLICK: Duration = Duration::from_secs(10);

static ABOUT: Feed<AboutView> =
    Feed::new("about", PACE, || Request::About, told).coming_back(watch_pause);
static LINGER_UNTIL: Mutex<Option<Instant>> = Mutex::new(None);

fn told(response: Response) -> Option<AboutView> {
    match response {
        Response::About { about } => Some(about),
        _ => None,
    }
}

fn is_watched(about: &AboutView, lingering: bool) -> bool {
    about
        .update
        .as_ref()
        .is_some_and(|update| lingering || update.stage.is_busy())
}

fn watch_pause(about: &AboutView, now: Instant) -> Option<Duration> {
    let lingering = LINGER_UNTIL.lock().is_some_and(|until| now < until);

    is_watched(about, lingering).then_some(WATCH_EVERY)
}

fn linger() {
    *LINGER_UNTIL.lock() = Some(Instant::now() + LINGER_AFTER_A_CLICK);
}

fn publish(about: AboutView) {
    if ABOUT.set(about) {
        redraw();
    }
}

pub fn about() -> Option<Arc<AboutView>> {
    ABOUT.latest()
}

pub fn refresh_in_background() {
    ABOUT.refresh();
}

pub fn request_update() {
    linger();

    fire(
        "asking for an update",
        Request::Update,
        |response| match response.and_then(told) {
            Some(about) => publish(about),
            None => ABOUT.expire(),
        },
    );
}

pub fn set_automatic(enabled: bool) {
    ABOUT.edit(|about| {
        if let Some(update) = &mut about.update {
            update.automatic = enabled;
        }
    });

    linger();

    fire(
        "changing automatic updates",
        Request::SetAutomaticUpdates { enabled },
        |response| match response {
            Some(Response::UpdatesSet { about, saved }) => {
                if let Saved::SessionOnly { detail } = saved {
                    warn!(detail, "the automatic updates switch could not be saved");
                }

                publish(about);
            }

            _ => ABOUT.expire(),
        },
    );
}

pub fn set_inject(enabled: bool) {
    ABOUT.edit(|about| about.inject = enabled);

    fire(
        "changing the in-client switch",
        Request::SetInject { enabled },
        |response| match response {
            Some(Response::Injected { about, saved }) => {
                if let Saved::SessionOnly { detail } = saved {
                    warn!(detail, "the in-client switch could not be saved");
                }

                publish(about);
            }

            _ => ABOUT.expire(),
        },
    );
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

        assert!(is_watched(&checking, false));
        assert!(is_watched(&current, true));
        assert!(!is_watched(&current, false));
        assert!(!is_watched(&without, true));
    }
}
