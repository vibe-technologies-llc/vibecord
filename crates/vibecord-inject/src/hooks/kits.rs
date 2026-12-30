use std::{
    cell::LazyCell,
    fmt,
    panic::{AssertUnwindSafe, catch_unwind},
};

use tracing::error;

use super::{
    channel_typing, code_block, deleted_tint, file_name_toggle, frames, gif_favourites,
    gif_host_favourites, gif_keep_open, member_counts, message_menu, page_links, pin_prompt,
    platform_badges, platform_icons, reaction_avatars, settings_page, settings_view,
    silent_typing_button, theme_colours,
};
use crate::{
    image::{Located, MainImage},
    parts::{self, Part},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KitId {
    SettingsPages,
    View,
    ComposerButton,
    Frames,
    Markup,
    MessageMenu,
    GifKeepOpen,
    GifPicker,
    GifHostPicker,
    PinPrompt,
    FileName,
    WindowRefresh,
    LinkOpener,
    PlatformIcons,
    PlatformBadges,
    Reactions,
    DeletedTint,
    MemberCounts,
    ChannelTyping,
}

impl fmt::Display for KitId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::SettingsPages => "the settings pages",
            Self::View => "the settings page view",
            Self::ComposerButton => "the composer button",
            Self::Frames => "the frame queue",
            Self::Markup => "the text toolbar's markup",
            Self::MessageMenu => "the message menu",
            Self::GifKeepOpen => "the GIF picker's open and send",
            Self::GifPicker => "the GIF picker",
            Self::GifHostPicker => "the newer GIF picker",
            Self::PinPrompt => "the pin dialog",
            Self::FileName => "the attachment tile",
            Self::WindowRefresh => "Window::refresh",
            Self::LinkOpener => "the link opener",
            Self::PlatformIcons => "the platform icon rows",
            Self::PlatformBadges => "the platform badge places",
            Self::Reactions => "the reaction bar",
            Self::DeletedTint => "the message content",
            Self::MemberCounts => "the member list header",
            Self::ChannelTyping => "the channel list row",
        })
    }
}

#[derive(Default)]
pub struct Kits {
    pub settings_pages: Option<settings_page::SettingsPages>,
    pub view: Option<settings_view::ViewKit>,
    pub composer_button: Option<silent_typing_button::ComposerButton>,
    pub frames: Option<frames::Frames>,
    pub markup: Option<code_block::Markup>,
    pub message_menu: Option<message_menu::MenuKit>,
    pub gif_keep_open: Option<gif_keep_open::KeepOpenKit>,
    pub gif_picker: Option<gif_favourites::PickerKit>,
    pub gif_host_picker: Option<gif_host_favourites::HostKit>,
    pub pin_prompt: Option<pin_prompt::PinKit>,
    pub file_name: Option<file_name_toggle::Kit>,
    pub window_refresh: Option<usize>,
    pub link_opener: Option<page_links::UrlOpener>,
    pub platform_icons: Option<platform_icons::Kit>,
    pub platform_badges: Option<platform_badges::Kit>,
    pub dm_list: Option<platform_badges::ChildSite>,
    pub friends_page: Option<platform_badges::FriendSite>,
    pub profile_name: Option<platform_badges::ProfileSite>,
    pub active_now: Option<platform_badges::CardNameSite>,
    pub reactions: Option<reaction_avatars::Kit>,
    pub deleted_tint: Option<deleted_tint::Kit>,
    pub member_counts: Option<member_counts::Kit>,
    pub channel_typing: Option<channel_typing::Kit>,
    log: Log,
}

#[derive(Default)]
struct Log {
    lost: Vec<(KitId, Vec<String>)>,
    panicked: Vec<KitId>,
}

impl Log {
    fn search<T>(&mut self, id: KitId, resolve: impl FnOnce() -> Option<T>) -> Option<T> {
        parts::take_lost();

        let found = catch_unwind(AssertUnwindSafe(resolve)).unwrap_or_else(|_| {
            error!(kit = %id, "the search for a kit panicked");
            self.panicked.push(id);

            None
        });
        let lost = parts::take_lost();

        if !lost.is_empty() {
            self.lost.push((id, lost));
        }

        found
    }

    fn place<T>(&mut self, resolve: impl FnOnce() -> Option<T>) -> Option<T> {
        parts::take_lost();

        let found = catch_unwind(AssertUnwindSafe(resolve)).unwrap_or(None);

        parts::take_lost();

        found
    }
}

impl Kits {
    pub fn resolve(image: &MainImage) -> Self {
        let mut log = Log::default();
        let theme_names = LazyCell::new(|| theme_colours::theme_names(image));

        let settings_pages = log.search(KitId::SettingsPages, || settings_page::resolve(image));
        let view = settings_pages.and_then(|pages| pages.view);
        let composer_button = view.and_then(|_| {
            log.search(KitId::ComposerButton, || {
                silent_typing_button::resolve(image, theme_names.as_ref())
            })
        });
        let frames = log.search(KitId::Frames, || {
            frames::Frames::resolve(image).part("frame queue")
        });
        let markup = log.search(KitId::Markup, || code_block::resolve(image));
        let message_menu = log.search(KitId::MessageMenu, || message_menu::resolve(image));
        let gif_keep_open = log.search(KitId::GifKeepOpen, || gif_keep_open::resolve(image));
        let gif_picker = log.search(KitId::GifPicker, || gif_favourites::resolve(image));
        let gif_host_picker =
            log.search(KitId::GifHostPicker, || gif_host_favourites::resolve(image));
        let pin_prompt = log.search(KitId::PinPrompt, || pin_prompt::resolve(image));
        let file_name = log.search(KitId::FileName, || file_name_toggle::resolve(image));
        let window_refresh =
            log.search(KitId::WindowRefresh, || {
                match page_links::window_refresh(image) {
                    Located::At(refresh) => Some(refresh),
                    _ => None.part("Window::refresh"),
                }
            });
        let link_opener = window_refresh.and_then(|_| {
            log.search(KitId::LinkOpener, || {
                page_links::url_opener(image).ok().part("the link opener")
            })
        });

        let button = composer_button.map(|button| button.kit);
        let platform_icons = log.search(KitId::PlatformIcons, || {
            platform_icons::resolve(image, button, theme_names.as_ref())
        });

        let platform_badges = view.and_then(|view| {
            log.search(KitId::PlatformBadges, || {
                let scale = platform_icons.as_ref().and_then(platform_icons::ui_scale);

                platform_badges::resolve(image, view, button, scale)
            })
        });
        let dm_list = view.and_then(|view| log.place(|| platform_badges::resolve_dm(image, view)));
        let friends_page = log.place(|| {
            platform_badges::resolve_friends(
                image,
                view,
                platform_badges.is_some(),
                platform_icons.as_ref(),
            )
        });
        let profile_name = log.place(|| platform_badges::resolve_profile(image));
        let active_now = log.place(|| platform_badges::resolve_active_now(image));

        let places = Some(platform_badges::places_from(
            dm_list,
            friends_page,
            profile_name,
            active_now,
        ));
        let reactions = view.and_then(|view| {
            let centre = platform_badges.and_then(|kit| kit.centre);

            log.search(KitId::Reactions, || {
                reaction_avatars::resolve(image, view, places, centre)
            })
        });

        let deleted_tint = log.search(KitId::DeletedTint, || {
            deleted_tint::resolve(image, theme_names.as_ref())
        });
        let member_counts = view.and_then(|view| {
            log.search(KitId::MemberCounts, || {
                member_counts::resolve(image, view, theme_names.as_ref())
            })
        });
        let channel_typing = log.search(KitId::ChannelTyping, || {
            channel_typing::resolve(image, theme_names.as_ref())
        });

        Self {
            settings_pages,
            view,
            composer_button,
            frames,
            markup,
            message_menu,
            gif_keep_open,
            gif_picker,
            gif_host_picker,
            pin_prompt,
            file_name,
            window_refresh,
            link_opener,
            platform_icons,
            platform_badges,
            dm_list,
            friends_page,
            profile_name,
            active_now,
            reactions,
            deleted_tint,
            member_counts,
            channel_typing,
            log,
        }
    }

    pub fn publish(&self) {
        if let Some(pages) = self.settings_pages {
            settings_page::publish(pages);
        }

        if let Some(view) = self.view {
            settings_view::install_kit(view);
        }

        if let Some(refresh) = self.window_refresh {
            settings_view::install_refresh(refresh);
        }

        if let Some(button) = self.composer_button {
            silent_typing_button::publish(button);
        }

        if let Some(frames) = self.frames {
            frames::publish(frames);
        }

        if let Some(kit) = self.message_menu {
            message_menu::publish(kit);
        }

        if let Some(kit) = self.gif_picker {
            gif_favourites::publish(kit);
        }

        if let Some(kit) = self.gif_host_picker {
            gif_host_favourites::publish(kit);
        }

        if let Some(kit) = self.pin_prompt {
            pin_prompt::publish(kit);
        }

        if let Some(kit) = &self.file_name {
            file_name_toggle::publish(kit.clone());
        }

        if let Some(opener) = self.link_opener {
            page_links::publish(opener);
        }

        if let Some(kit) = self.platform_icons {
            platform_icons::publish(kit);
        }

        if let Some(kit) = self.platform_badges {
            platform_badges::publish(kit);
        }

        platform_badges::publish_places(platform_badges::places_from(
            self.dm_list,
            self.friends_page,
            self.profile_name,
            self.active_now,
        ));

        if let Some(kit) = self.reactions {
            reaction_avatars::publish(kit);
        }

        if let Some(kit) = self.deleted_tint {
            deleted_tint::publish(kit);
        }

        if let Some(kit) = self.member_counts {
            member_counts::publish(kit);
        }

        if let Some(kit) = self.channel_typing {
            channel_typing::publish(kit);
        }
    }

    pub fn has(&self, id: KitId) -> bool {
        match id {
            KitId::SettingsPages => self.settings_pages.is_some(),
            KitId::View => self.view.is_some(),
            KitId::ComposerButton => self.composer_button.is_some(),
            KitId::DeletedTint => self.deleted_tint.is_some(),
            KitId::Frames => self.frames.is_some(),
            KitId::Markup => self.markup.is_some(),
            KitId::MessageMenu => self.message_menu.is_some(),
            KitId::GifKeepOpen => self.gif_keep_open.is_some(),
            KitId::GifPicker => self.gif_picker.is_some(),
            KitId::GifHostPicker => self.gif_host_picker.is_some(),
            KitId::PinPrompt => self.pin_prompt.is_some(),
            KitId::FileName => self.file_name.is_some(),
            KitId::WindowRefresh => self.window_refresh.is_some(),
            KitId::LinkOpener => self.link_opener.is_some(),
            KitId::PlatformIcons => self.platform_icons.is_some(),
            KitId::PlatformBadges => self.platform_badges.is_some(),
            KitId::Reactions => self.reactions.is_some(),
            KitId::MemberCounts => self.member_counts.is_some(),
            KitId::ChannelTyping => self.channel_typing.is_some(),
        }
    }

    pub fn lost(&self, id: KitId) -> impl Iterator<Item = &String> {
        let source = match id {
            KitId::View => KitId::SettingsPages,
            other => other,
        };

        self.log
            .lost
            .iter()
            .filter(move |(kit, _)| *kit == source)
            .flat_map(|(_, lost)| lost)
    }

    pub fn panicked(&self, id: KitId) -> bool {
        self.log.panicked.contains(&id)
    }

    #[cfg(test)]
    pub fn with_a_panicked_search(id: KitId) -> Self {
        let mut log = Log::default();

        let _ = log.search::<()>(id, || panic!("a test search"));

        Self {
            log,
            ..Self::default()
        }
    }
}
