mod download_trust;
mod flex_style;
mod link_trust;
mod loading_quotes;
mod open_link;
mod page_links;
mod page_model;
mod plugin_switches;
mod primary_paste;
mod settings_icon;
mod settings_page;
mod settings_view;
mod system_badge;

use crate::registry::Hook;

pub fn builtin() -> Vec<Box<dyn Hook>> {
    vec![
        Box::new(settings_page::SettingsTitle),
        Box::new(settings_page::SettingsBody::<0>),
        Box::new(settings_page::SettingsBody::<1>),
        Box::new(settings_page::SettingsSidebarEntry),
        Box::new(settings_icon::SettingsIcon),
        Box::new(settings_page::SettingsSearch),
        Box::new(open_link::OpenLink),
        Box::new(page_links::PageLinks),
        Box::new(link_trust::LinkTrust),
        Box::new(download_trust::DownloadTrust),
        Box::new(system_badge::SystemBadge),
        Box::new(loading_quotes::LoadingQuotes),
        Box::new(primary_paste::PrimaryPaste),
    ]
}
