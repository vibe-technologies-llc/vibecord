use std::collections::HashMap;

use tracing::warn;
use vibecord_plugin_api::Notice;
use zbus::{Connection, Variant};

const APP_NAME: &str = "vibecord";
const NOTIFICATIONS_SERVICE: &str = "org.freedesktop.Notifications";
const NOTIFICATIONS_PATH: &str = "/org/freedesktop/Notifications";
const NOTIFY_METHOD: &str = "Notify";
const NO_REPLACED_NOTIFICATION: u32 = 0;
const SERVER_DEFAULT_TIMEOUT: i32 = -1;

#[derive(Default)]
pub(super) struct Notifier {
    connection: Option<Connection>,
    unavailable: bool,
}

impl Notifier {
    async fn connection(&mut self) -> Option<&Connection> {
        if self.connection.is_none() && !self.unavailable {
            match Connection::session().await {
                Ok(connection) => self.connection = Some(connection),

                Err(error) => {
                    warn!(%error, "no session bus to show desktop notifications on; plugin notifications are dropped");
                    self.unavailable = true;
                }
            }
        }

        self.connection.as_ref()
    }

    pub(super) async fn show(&mut self, plugin: &str, notice: &Notice) {
        let Some(connection) = self.connection().await else {
            return;
        };

        let hints: HashMap<&str, Variant<'_>> = HashMap::new();
        let body = (
            APP_NAME,
            NO_REPLACED_NOTIFICATION,
            "",
            notice.title.as_str(),
            notice.body.as_str(),
            Vec::<&str>::new(),
            hints,
            SERVER_DEFAULT_TIMEOUT,
        );

        if let Err(error) = connection
            .call_method(
                Some(NOTIFICATIONS_SERVICE),
                NOTIFICATIONS_PATH,
                Some(NOTIFICATIONS_SERVICE),
                NOTIFY_METHOD,
                &body,
            )
            .await
        {
            warn!(plugin, %error, "showing a desktop notification failed");
        }
    }
}
