mod open_link;
mod settings_page;
mod settings_view;

use crate::registry::Hook;

pub fn builtin() -> Vec<Box<dyn Hook>> {
    vec![
        Box::new(settings_page::SettingsTitle),
        Box::new(settings_page::SettingsBody::<0>),
        Box::new(settings_page::SettingsBody::<1>),
        Box::new(settings_page::SettingsSidebarEntry),
        Box::new(open_link::OpenLink),
    ]
}
