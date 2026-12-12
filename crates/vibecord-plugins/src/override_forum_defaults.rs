use serde_json::Value;
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, HookContext, Plugin, PluginMeta, PluginSettings, SettingKind,
    SettingSpec,
};

const FORUM: u64 = 15;
const MEDIA: u64 = 16;
const LAYOUTS: &[(&str, u64)] = &[("list", 1), ("gallery", 2)];
const SORT_ORDERS: &[(&str, u64)] = &[("recent-activity", 0), ("date-posted", 1)];
const KEEP: &str = "keep";

static META: PluginMeta = PluginMeta {
    id: "override-forum-defaults",
    name: "Override Forum Defaults",
    description: "Opens every forum in the layout and sort order you choose instead of the one its server set. Applies to channels Discord sends after it is turned on.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec {
            key: "layout",
            description: "How forum posts are shown.",
            kind: SettingKind::Choice {
                default: "list",
                options: &["list", "gallery", KEEP],
            },
        },
        SettingSpec {
            key: "sort_order",
            description: "Which forum posts come first.",
            kind: SettingKind::Choice {
                default: "date-posted",
                options: &["recent-activity", "date-posted", KEEP],
            },
        },
    ],
};

#[derive(Default)]
pub struct OverrideForumDefaults {
    layout: Option<u64>,
    sort_order: Option<u64>,
}

fn code(table: &[(&str, u64)], choice: &str) -> Option<u64> {
    table
        .iter()
        .find(|(name, _)| *name == choice)
        .map(|(_, code)| *code)
}

impl OverrideForumDefaults {
    fn apply(&self, channel: &mut Value) {
        let is_forum = matches!(
            channel.get("type").and_then(Value::as_u64),
            Some(FORUM | MEDIA)
        );

        let Some(channel) = channel.as_object_mut().filter(|_| is_forum) else {
            return;
        };

        if let Some(layout) = self.layout {
            channel.insert("default_forum_layout".into(), layout.into());
        }

        if let Some(order) = self.sort_order {
            channel.insert("default_sort_order".into(), order.into());
        }
    }

    fn apply_all(&self, channels: Option<&mut Value>) {
        for channel in channels.and_then(Value::as_array_mut).into_iter().flatten() {
            self.apply(channel);
        }
    }
}

impl Plugin for OverrideForumDefaults {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.layout = code(LAYOUTS, settings.text("layout"));
        self.sort_order = code(SORT_ORDERS, settings.text("sort_order"));
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        (self.layout.is_some() || self.sort_order.is_some())
            && matches!(
                name,
                "READY" | "GUILD_CREATE" | "CHANNEL_CREATE" | "CHANNEL_UPDATE"
            )
    }

    fn on_dispatch(&mut self, _context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        match event.name.as_str() {
            "READY" => {
                for guild in event
                    .data
                    .get_mut("guilds")
                    .and_then(Value::as_array_mut)
                    .into_iter()
                    .flatten()
                {
                    self.apply_all(guild.get_mut("channels"));
                }
            }
            "GUILD_CREATE" => self.apply_all(event.data.get_mut("channels")),
            _ => self.apply(&mut event.data),
        }

        DispatchFlow::Forward
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{configured, context};

    fn forum() -> Value {
        json!({ "id": "1", "type": 15, "default_forum_layout": 2, "default_sort_order": 0 })
    }

    #[test]
    fn forums_everywhere_get_the_chosen_defaults() {
        let session = Session::default();
        let mut plugin = configured(OverrideForumDefaults::default(), json!({}));
        let text = json!({ "id": "2", "type": 0 });
        let mut ready = Dispatch::new(
            "READY",
            Some(1),
            json!({ "guilds": [{ "channels": [forum(), text.clone()] }] }),
        );
        let mut update = Dispatch::new("CHANNEL_UPDATE", Some(2), json!({ "id": "3", "type": 16 }));

        assert!(plugin.wants_dispatch("GUILD_CREATE"));

        plugin.on_dispatch(context(&session), &mut ready);
        plugin.on_dispatch(context(&session), &mut update);

        assert_eq!(
            ready.data["guilds"][0]["channels"],
            json!([
                { "id": "1", "type": 15, "default_forum_layout": 1, "default_sort_order": 1 },
                text,
            ])
        );
        assert_eq!(update.data["default_forum_layout"], json!(1));
    }

    #[test]
    fn keep_leaves_a_default_alone() {
        let session = Session::default();
        let mut plugin = configured(
            OverrideForumDefaults::default(),
            json!({ "layout": "gallery", "sort_order": "keep" }),
        );
        let mut created = Dispatch::new("GUILD_CREATE", Some(1), json!({ "channels": [forum()] }));

        plugin.on_dispatch(context(&session), &mut created);

        assert_eq!(
            created.data["channels"][0]["default_forum_layout"],
            json!(2)
        );
        assert_eq!(created.data["channels"][0]["default_sort_order"], json!(0));

        let idle = configured(
            OverrideForumDefaults::default(),
            json!({ "layout": "keep", "sort_order": "keep" }),
        );

        assert!(!idle.wants_dispatch("READY"));
    }
}
