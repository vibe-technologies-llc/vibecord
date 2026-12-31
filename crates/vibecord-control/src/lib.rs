#[cfg(any(unix, windows))]
mod client;
pub mod known;
mod protocol;
mod quotes;
mod update;

#[cfg(any(unix, windows))]
pub use self::client::{Client, ClientError};
pub use self::{
    protocol::{
        AboutView, ChoiceOption, FaultView, MAX_LINE, MAX_RESPONSE, MenuEntry, MenuIcon,
        PluginView, Refusal, Request, Response, SOCKET_ENV, Saved, SettingKindView, SettingView,
        SyncFailureView, SyncView, UpdateStage, UpdateView, setting_label,
    },
    quotes::{PRESET_QUOTES, quotes},
};
