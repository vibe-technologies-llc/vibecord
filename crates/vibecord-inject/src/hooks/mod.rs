mod asm;
mod call_timer;
mod channel_typing;
mod code_block;
mod control_feed;
mod deleted_tint;
mod download_trust;
mod ffi;
mod file_name_toggle;
mod flex_style;
mod frames;
mod gif_favourites;
mod gif_host_favourites;
mod gif_keep_open;
mod home_badge;
pub mod kits;
mod link_trust;
mod loading_quotes;
mod main_thread;
mod masked_link_alert;
mod member_counts;
mod menu_entries;
mod message_latency;
mod message_menu;
mod no_call_disconnect;
mod open_dm_bubble;
mod open_link;
mod own_typing;
mod page_links;
mod page_model;
mod pin_prompt;
mod platform_badges;
mod platform_icons;
mod platforms;
mod plugin_switches;
mod primary_paste;
mod profile_popout;
mod rail_focus;
mod reaction_avatars;
mod read_all_button;
mod settings_icon;
mod settings_page;
mod settings_view;
mod silent_typing_button;
mod svg_assets;
mod system_badge;
mod task_layout;
mod text_field;
mod theme_colours;
mod update_watch;
mod widgets;

use crate::registry::Hook;

pub fn builtin() -> Vec<Box<dyn Hook>> {
    vec![
        Box::new(main_thread::MainThread),
        Box::new(svg_assets::SvgAssets),
        Box::new(settings_page::SettingsTitle),
        Box::new(settings_page::SettingsBody::<0>),
        Box::new(settings_page::SettingsBody::<1>),
        Box::new(settings_page::own_page::SettingsOwnPage),
        Box::new(settings_page::SettingsHostedPages),
        Box::new(settings_page::SettingsSectionArms),
        Box::new(settings_page::SettingsSection),
        Box::new(settings_page::SettingsSidebarEntry),
        Box::new(settings_icon::SettingsIcon),
        Box::new(settings_icon::SettingsBadge),
        Box::new(settings_page::SettingsSearch),
        Box::new(open_link::OpenLink),
        Box::new(message_menu::MessageMenu),
        Box::new(page_links::PageLinks),
        Box::new(link_trust::LinkTrust),
        Box::new(masked_link_alert::MaskedLinkAlert),
        Box::new(download_trust::DownloadTrust),
        Box::new(pin_prompt::PinPrompt),
        Box::new(system_badge::SystemBadge),
        Box::new(loading_quotes::LoadingQuotes),
        Box::new(primary_paste::PrimaryPaste),
        Box::new(code_block::CodeBlockToggle),
        Box::new(code_block::CodeBlockState),
        Box::new(gif_favourites::GifFavourites),
        Box::new(gif_host_favourites::GifHostFavourites),
        Box::new(gif_keep_open::GifPickerAnchor),
        Box::new(gif_keep_open::GifPickerKeepOpen),
        Box::new(call_timer::CallTimer),
        Box::new(call_timer::Redraw),
        Box::new(no_call_disconnect::NoCallDisconnect),
        Box::new(read_all_button::ReadAllButton),
        Box::new(open_dm_bubble::OpenPlace),
        Box::new(open_dm_bubble::RailDmBubble),
        Box::new(home_badge::HomeBadge),
        Box::new(silent_typing_button::SilentTypingButton),
        Box::new(own_typing::OwnTyping),
        Box::new(file_name_toggle::UploadTile),
        Box::new(file_name_toggle::FileNameToggle),
        Box::new(platform_icons::PlatformIcons::<0>),
        Box::new(platform_icons::PlatformIcons::<1>),
        Box::new(platform_icons::PlatformIcons::<2>),
        Box::new(platform_icons::PlatformIcons::<3>),
        Box::new(platform_icons::PlatformIcons::<4>),
        Box::new(platform_icons::PlatformIcons::<5>),
        Box::new(platform_icons::MessagePlatforms::<0>),
        Box::new(platform_icons::MessagePlatforms::<1>),
        Box::new(platform_icons::MessagePlatforms::<2>),
        Box::new(platform_icons::MessagePlatforms::<3>),
        Box::new(platform_badges::ListPlatforms::<0>),
        Box::new(platform_badges::ListPlatforms::<1>),
        Box::new(platform_badges::ProfilePlatforms),
        Box::new(platform_badges::ActiveNowPlatforms),
        Box::new(reaction_avatars::ReactionIds),
        Box::new(reaction_avatars::ReactionPills),
        Box::new(reaction_avatars::ReactionAvatars),
        Box::new(reaction_avatars::ReactionPillCount),
        Box::new(deleted_tint::DeletedTint),
        Box::new(member_counts::MemberCounts),
        Box::new(channel_typing::ChannelTyping),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::Need;

    #[test]
    fn a_hook_only_waits_on_hooks_listed_before_it() {
        let mut earlier = Vec::new();

        for hook in builtin() {
            for need in hook.requires() {
                let waited_on = match need {
                    Need::Kit(_) => &[][..],
                    Need::Hook(name) => std::slice::from_ref(name),
                    Need::AnyHook(names) => names,
                };

                for name in waited_on {
                    assert!(
                        earlier.contains(name),
                        "{} waits on {}, which does not come before it",
                        hook.id(),
                        name.id()
                    );
                }
            }

            if let Some(name) = hook.name() {
                assert_eq!(name.id(), hook.id());
                assert!(!earlier.contains(&name), "{} is listed twice", name.id());

                earlier.push(name);
            }
        }
    }
}
