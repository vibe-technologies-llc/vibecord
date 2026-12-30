#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KnownPlugin {
    pub id: &'static str,
    pub settings: &'static [&'static str],
    pub requests: &'static [&'static str],
}

macro_rules! known {
    ($($plugin:ident = $id:literal {
        settings: { $($setting:ident = $key:literal),* },
        requests: { $($request:ident = $name:literal),* },
    })*) => {
        $(pub mod $plugin {
            pub const ID: &str = $id;
            $(pub const $setting: &str = $key;)*
            $(pub const $request: &str = $name;)*
        })*

        pub const PLUGINS: &[KnownPlugin] = &[$(KnownPlugin {
            id: $id,
            settings: &[$($key),*],
            requests: &[$($name),*],
        }),*];
    };
}

known! {
    always_trust = "always-trust" {
        settings: { DOMAIN = "domain", FILE = "file" },
        requests: {},
    }
    anonymise_file_names = "anonymise-file-names" {
        settings: { BY_DEFAULT = "anonymise_by_default" },
        requests: { MARKS = "marks", FILE = "file" },
    }
    better_gif_picker = "better-gif-picker" {
        settings: { KEEP_OPEN = "keep_open" },
        requests: {},
    }
    bypass_pin_prompt = "bypass-pin-prompt" {
        settings: {},
        requests: {},
    }
    call_timer = "call-timer" {
        settings: {},
        requests: { CALL = "call" },
    }
    channel_typing = "channel-typing" {
        settings: {},
        requests: { TYPING = "typing" },
    }
    code_block_button = "code-block-button" {
        settings: { DETECT_LANGUAGE = "detect_language" },
        requests: {},
    }
    fix_discord = "fix-discord" {
        settings: {
            HIDE_OPEN_DM_BUBBLE = "hide_open_dm_bubble",
            HIDE_PENDING_COUNT = "hide_pending_count"
        },
        requests: {},
    }
    loading_quotes = "loading-quotes" {
        settings: {
            PRESET_QUOTES = "preset_quotes",
            DISCORD_QUOTES = "discord_quotes",
            CUSTOM_QUOTES = "custom_quotes"
        },
        requests: {},
    }
    member_counts = "member-counts" {
        settings: {},
        requests: { COUNTS = "counts" },
    }
    message_latency = "message-latency" {
        settings: {},
        requests: { LATENCY = "latency" },
    }
    message_logger = "message-logger" {
        settings: {},
        requests: { DELETED = "deleted" },
    }
    no_call_disconnect = "no-call-disconnect" {
        settings: {},
        requests: {},
    }
    no_middle_click_paste = "no-middle-click-paste" {
        settings: {},
        requests: {},
    }
    no_system_badge = "no-system-badge" {
        settings: {},
        requests: {},
    }
    platform_indicators = "platform-indicators" {
        settings: {},
        requests: { PLATFORMS = "platforms", RECENT_DEVICES = "recent-devices" },
    }
    read_all = "read-all" {
        settings: {},
        requests: { READ_ALL = "read_all" },
    }
    silent_typing = "silent-typing" {
        settings: {},
        requests: {},
    }
    who_reacted = "who-reacted" {
        settings: {},
        requests: { REACTORS = "reactors" },
    }
}
