mod activity_editor;
mod activity_types;
mod always_trust;
mod anonymise_file_names;
mod ask_ai;
mod auto_dnd_while_playing;
mod auto_translate;
mod automod_context;
mod avatar;
mod background;
mod base64_decoder;
mod better_forwards;
mod better_gif_picker;
mod better_sessions;
mod block_keywords;
mod blur_nsfw;
mod borrowed_images;
mod bounded;
mod bypass_dnd;
mod bypass_pin_prompt;
mod call_timer;
mod carriers;
mod channel_typing;
mod clean_channel_names;
mod clear_urls;
mod client_side_block;
mod code_block_button;
mod content_warning;
mod copy_emoji_markdown;
mod copy_profile_colors;
mod copy_status_urls;
mod copy_user_urls;
mod custom_idle;
mod custom_rpc;
mod dearrow;
mod decor;
mod disable_cameras;
mod duplicate_category;
mod edit_users;
mod emoji;
mod encoding;
mod exit_sounds;
mod experiments;
mod export_messages;
mod exported_file;
mod expression_cloner;
mod fake_nitro;
mod fake_profile_themes;
mod favorite_gifs;
mod file_names;
mod file_upload;
mod find_reply;
mod fix_discord;
mod fix_file_extensions;
mod friend_invites;
mod friends_since;
mod gif_provider_switcher;
mod github;
mod github_repos;
mod global_badges;
mod google_that;
mod greet_sticker_picker;
mod hide_attachments;
mod hide_client_mods;
mod hide_messages;
mod hide_profile_cosmetics;
mod hide_quests;
mod i_love_spam;
mod ignore_activities;
mod ignore_calls;
mod in_role;
mod invite_defaults;
mod jump_to_top;
mod keyword_notify;
mod last_active;
mod links;
mod loading_quotes;
mod local_hide;
mod local_time;
mod logged_images;
mod markdown;
mod markdown_tables;
mod media_links;
mod media_presence;
mod member_counts;
mod message_burst;
mod message_latency;
mod message_link_embeds;
mod message_logger;
mod message_notice;
mod message_notifier;
mod message_search;
mod message_tags;
mod more_kaomoji;
mod multipart;
mod music_rich_presence;
mod mutes;
mod mutual_group_dms;
mod new_guild_settings;
mod no_blocked_messages;
mod no_call_disconnect;
mod no_middle_click_paste;
mod no_profile_themes;
mod no_reply_mention;
mod no_rpc;
mod no_screenshare_preview;
mod no_system_badge;
mod no_track;
mod normalize_message_links;
mod nsfw_gate_bypass;
mod one_ping_per_dm;
mod open_in_app;
mod orbolay_bridge;
mod original_images;
mod override_forum_defaults;
mod own_status;
mod pause_invites_forever;
mod permissions;
mod permissions_viewer;
mod petpet;
mod ping_notifications;
mod pings;
mod platform_indicators;
mod plus_reacts;
mod polish_wording;
mod presence;
mod profile_sets;
mod prose;
mod protobuf;
mod qr_login;
mod questify;
mod raster;
mod read_all;
mod refusal;
mod relationship_notifier;
mod repeat_messages;
mod replace_google_search;
mod reply_ping_control;
mod reverse_image_search;
mod review_db;
mod rich_presence;
mod routes;
mod scheduled_messages;
mod search_engines;
mod sed_edit;
mod send_timestamps;
mod server_info;
mod show_connections;
mod show_me_your_name;
mod show_message_embeds;
mod show_song_name;
mod signature;
mod silence_users;
mod silent_messages;
mod silent_typing;
mod song_link;
mod split_large_messages;
mod spotify_share_commands;
mod status_presets;
mod status_while_in_voice;
mod steam_status_sync;
mod sticker_blocker;
mod summaries;
mod target;
mod terms;
mod text_replace;
mod tone_indicators;
mod translate;
mod typed_send;
mod unindent;
mod unit_converter;
mod unsuppress_embeds;
mod user_messages_pronouns;
mod user_voice;
mod userpfp;
mod usrbg;
mod valid_reply;
mod valid_user;
mod view_icons;
mod view_raw;
mod voice_channel_log;
mod voice_chat_utilities;
mod voice_join_messages;
mod voice_rooms;
mod voice_stats;
mod voice_transcriber;
mod wait_for_slot;
mod who_reacted;
mod write_upper_case;
mod youtube;
mod zip_preview;

#[cfg(test)]
mod testing;

use vibecord_plugin_api::Plugin;
use vibecord_surface::Surface;

pub use self::{
    activity_editor::ActivityEditor, always_trust::AlwaysTrust,
    anonymise_file_names::AnonymiseFileNames, ask_ai::AskAi,
    auto_dnd_while_playing::AutoDndWhilePlaying, auto_translate::AutoTranslate,
    automod_context::AutomodContext, base64_decoder::Base64Decoder,
    better_forwards::BetterForwards, better_gif_picker::BetterGifPicker,
    better_sessions::BetterSessions, block_keywords::BlockKeywords, blur_nsfw::BlurNsfw,
    bypass_dnd::BypassDnd, bypass_pin_prompt::BypassPinPrompt, call_timer::CallTimer,
    channel_typing::ChannelTyping, clean_channel_names::CleanChannelNames, clear_urls::ClearUrls,
    client_side_block::ClientSideBlock, code_block_button::CodeBlockButton,
    content_warning::ContentWarning, copy_emoji_markdown::CopyEmojiMarkdown,
    copy_profile_colors::CopyProfileColors, copy_status_urls::CopyStatusUrls,
    copy_user_urls::CopyUserUrls, custom_idle::CustomIdle, custom_rpc::CustomRpc, dearrow::Dearrow,
    decor::Decor, disable_cameras::DisableCameras, duplicate_category::DuplicateCategory,
    edit_users::EditUsers, exit_sounds::ExitSounds, experiments::Experiments,
    export_messages::ExportMessages, expression_cloner::ExpressionCloner, fake_nitro::FakeNitro,
    fake_profile_themes::FakeProfileThemes, favorite_gifs::SaveFavoriteGifs,
    file_upload::FileUpload, find_reply::FindReply, fix_discord::FixDiscord,
    fix_file_extensions::FixFileExtensions, friend_invites::FriendInvites,
    friends_since::FriendsSince, gif_provider_switcher::GifProviderSwitcher,
    github_repos::GithubRepos, global_badges::GlobalBadges, google_that::GoogleThat,
    greet_sticker_picker::GreetStickerPicker, hide_attachments::HideAttachments,
    hide_client_mods::HideClientMods, hide_messages::HideMessages,
    hide_profile_cosmetics::HideProfileCosmetics, hide_quests::HideQuests, i_love_spam::ILoveSpam,
    ignore_activities::IgnoreActivities, ignore_calls::IgnoreCalls, in_role::InRole,
    invite_defaults::InviteDefaults, jump_to_top::JumpToTop, keyword_notify::KeywordNotify,
    last_active::LastActive, loading_quotes::LoadingQuotes, local_time::LocalTime,
    markdown_tables::MarkdownTables, media_links::MediaLinks, media_presence::MediaRichPresence,
    member_counts::MemberCounts, message_burst::MessageBurst, message_latency::MessageLatency,
    message_link_embeds::MessageLinkEmbeds, message_logger::MessageLogger,
    message_notifier::MessageNotifier, message_tags::MessageTags, more_kaomoji::MoreKaomoji,
    music_rich_presence::MusicRichPresence, mutual_group_dms::MutualGroupDms,
    new_guild_settings::NewGuildSettings, no_blocked_messages::NoBlockedMessages,
    no_call_disconnect::NoCallDisconnect, no_middle_click_paste::NoMiddleClickPaste,
    no_profile_themes::NoProfileThemes, no_reply_mention::NoReplyMention, no_rpc::NoRpc,
    no_screenshare_preview::NoScreensharePreview, no_system_badge::NoSystemBadge,
    no_track::NoTrack, normalize_message_links::NormalizeMessageLinks,
    nsfw_gate_bypass::NsfwGateBypass, one_ping_per_dm::OnePingPerDm, open_in_app::OpenInApp,
    orbolay_bridge::OrbolayBridge, original_images::OriginalImages,
    override_forum_defaults::OverrideForumDefaults, pause_invites_forever::PauseInvitesForever,
    permissions_viewer::PermissionsViewer, petpet::Petpet, ping_notifications::PingNotifications,
    platform_indicators::PlatformIndicators, plus_reacts::PlusReacts,
    polish_wording::PolishWording, profile_sets::ProfileSets, qr_login::LoginWithQr,
    questify::Questify, read_all::ReadAll, relationship_notifier::RelationshipNotifier,
    repeat_messages::RepeatMessages, replace_google_search::ReplaceGoogleSearch,
    reply_ping_control::ReplyPingControl, reverse_image_search::ReverseImageSearch,
    review_db::ReviewDb, scheduled_messages::ScheduledMessages, sed_edit::SedEdit,
    send_timestamps::SendTimestamps, server_info::ServerInfo, show_connections::ShowConnections,
    show_me_your_name::ShowMeYourName, show_message_embeds::ShowMessageEmbeds,
    show_song_name::ShowSongName, signature::Signature, silence_users::SilenceUsers,
    silent_messages::SilentMessages, silent_typing::SilentTyping, song_link::SongLink,
    split_large_messages::SplitLargeMessages, spotify_share_commands::SpotifyShareCommands,
    status_presets::StatusPresets, status_while_in_voice::StatusWhileInVoice,
    steam_status_sync::SteamStatusSync, sticker_blocker::StickerBlocker, summaries::Summaries,
    text_replace::TextReplace, tone_indicators::ToneIndicators, translate::Translate,
    unindent::Unindent, unit_converter::UnitConverter, unsuppress_embeds::UnsuppressEmbeds,
    user_messages_pronouns::UserMessagesPronouns, user_voice::UserVoice, userpfp::UserPfp,
    usrbg::Usrbg, valid_reply::ValidReply, valid_user::ValidUser, view_icons::ViewIcons,
    view_raw::ViewRaw, voice_channel_log::VoiceChannelLog,
    voice_chat_utilities::VoiceChatUtilities, voice_join_messages::VoiceJoinMessages,
    voice_stats::VoiceStats, voice_transcriber::VoiceMessageTranscriber,
    wait_for_slot::WaitForSlot, who_reacted::WhoReacted, write_upper_case::WriteUpperCase,
    zip_preview::ZipPreview,
};

pub fn builtin(surface: &Surface) -> Vec<Box<dyn Plugin>> {
    vec![
        Box::new(NoTrack::new(surface)),
        Box::new(HideQuests),
        Box::new(Questify::default()),
        Box::new(HideClientMods::default()),
        Box::new(SedEdit::default()),
        Box::new(PlusReacts::default()),
        Box::new(SilentTyping::default()),
        Box::new(MessageLogger::new(surface)),
        Box::new(NoBlockedMessages::default()),
        Box::new(BlockKeywords::default()),
        Box::new(ClientSideBlock::default()),
        Box::new(ContentWarning::default()),
        Box::new(StickerBlocker::default()),
        Box::new(Decor::new(surface)),
        Box::new(HideProfileCosmetics::default()),
        Box::new(CleanChannelNames::default()),
        Box::new(IgnoreCalls::default()),
        Box::new(DisableCameras),
        Box::new(ReplyPingControl::default()),
        Box::new(SilenceUsers::default()),
        Box::new(NoReplyMention::default()),
        Box::new(ClearUrls::default()),
        Box::new(FakeNitro::new(surface)),
        Box::new(AnonymiseFileNames::default()),
        Box::new(Experiments),
        Box::new(ViewRaw::default()),
        Box::new(UnitConverter::default()),
        Box::new(Translate::default()),
        Box::new(AutoTranslate::default()),
        Box::new(MarkdownTables),
        Box::new(MediaLinks::new(surface)),
        Box::new(OriginalImages::new(surface)),
        Box::new(RelationshipNotifier::default()),
        Box::new(ReadAll::default()),
        Box::new(OpenInApp::default()),
        Box::new(NoProfileThemes::default()),
        Box::new(FakeProfileThemes::default()),
        Box::new(Unindent),
        Box::new(NormalizeMessageLinks::new(surface)),
        Box::new(SilentMessages::default()),
        Box::new(ReverseImageSearch::default()),
        Box::new(ViewIcons::new(surface)),
        Box::new(FriendInvites::new(surface)),
        Box::new(TextReplace::default()),
        Box::new(PolishWording::default()),
        Box::new(WriteUpperCase),
        Box::new(SendTimestamps::new()),
        Box::new(Signature::default()),
        Box::new(GoogleThat::default()),
        Box::new(MessageTags::default()),
        Box::new(ILoveSpam),
        Box::new(IgnoreActivities::default()),
        Box::new(ActivityEditor::default()),
        Box::new(CustomRpc::default()),
        Box::new(SpotifyShareCommands::default()),
        Box::new(ServerInfo),
        Box::new(PauseInvitesForever),
        Box::new(CustomIdle::default()),
        Box::new(ShowMeYourName::default()),
        Box::new(UnsuppressEmbeds),
        Box::new(CopyEmojiMarkdown::new(surface)),
        Box::new(HideAttachments::default()),
        Box::new(FriendsSince::default()),
        Box::new(ReviewDb::default()),
        Box::new(WhoReacted::default()),
        Box::new(MoreKaomoji),
        Box::new(OverrideForumDefaults::default()),
        Box::new(ExpressionCloner::new(surface)),
        Box::new(MessageLinkEmbeds::new(surface)),
        Box::new(Dearrow::default()),
        Box::new(NewGuildSettings::default()),
        Box::new(OnePingPerDm::default()),
        Box::new(PermissionsViewer),
        Box::new(BlurNsfw::default()),
        Box::new(BetterSessions::default()),
        Box::new(MutualGroupDms::new(surface)),
        Box::new(MusicRichPresence::default()),
        Box::new(MediaRichPresence::default()),
        Box::new(ShowConnections::default()),
        Box::new(CopyUserUrls::new(surface)),
        Box::new(AutomodContext::new(surface)),
        Box::new(GreetStickerPicker::default()),
        Box::new(StatusWhileInVoice::default()),
        Box::new(AutoDndWhilePlaying::default()),
        Box::new(EditUsers::default()),
        Box::new(Petpet::new(surface)),
        Box::new(NoScreensharePreview),
        Box::new(NsfwGateBypass),
        Box::new(GifProviderSwitcher::default()),
        Box::new(ValidReply::default()),
        Box::new(ValidUser::default()),
        Box::new(Usrbg::new(surface)),
        Box::new(UserPfp::new(surface)),
        Box::new(GlobalBadges::new(surface)),
        Box::new(AlwaysTrust),
        Box::new(BypassPinPrompt),
        Box::new(ReplaceGoogleSearch::default()),
        Box::new(JumpToTop::new(surface)),
        Box::new(UserMessagesPronouns::default()),
        Box::new(NoSystemBadge),
        Box::new(FixDiscord),
        Box::new(LoadingQuotes),
        Box::new(NoMiddleClickPaste),
        Box::new(BetterGifPicker),
        Box::new(CallTimer::default()),
        Box::new(NoCallDisconnect),
        Box::new(CodeBlockButton),
        Box::new(ChannelTyping::default()),
        Box::new(PlatformIndicators::default()),
        Box::new(MessageLatency::default()),
        Box::new(MemberCounts::default()),
        Box::new(Base64Decoder),
        Box::new(CopyProfileColors),
        Box::new(CopyStatusUrls::default()),
        Box::new(FindReply::new(surface)),
        Box::new(LastActive::new(surface)),
        Box::new(GithubRepos),
        Box::new(SongLink),
        Box::new(InRole),
        Box::new(HideMessages::default()),
        Box::new(RepeatMessages::default()),
        Box::new(VoiceChannelLog::default()),
        Box::new(VoiceStats::default()),
        Box::new(VoiceChatUtilities::default()),
        Box::new(ExitSounds::default()),
        Box::new(OrbolayBridge::default()),
        Box::new(BetterForwards::default()),
        Box::new(MessageBurst::default()),
        Box::new(SplitLargeMessages::default()),
        Box::new(FixFileExtensions),
        Box::new(FileUpload::default()),
        Box::new(MessageNotifier::default()),
        Box::new(KeywordNotify::new(surface)),
        Box::new(BypassDnd::default()),
        Box::new(PingNotifications::default()),
        Box::new(ScheduledMessages::new()),
        Box::new(VoiceJoinMessages::default()),
        Box::new(DuplicateCategory::default()),
        Box::new(LoginWithQr::new(surface)),
        Box::new(ProfileSets::default()),
        Box::new(ShowMessageEmbeds::default()),
        Box::new(ShowSongName),
        Box::new(LocalTime::default()),
        Box::new(AskAi::default()),
        Box::new(ZipPreview::new(surface)),
        Box::new(SaveFavoriteGifs::default()),
        Box::new(ExportMessages::default()),
        Box::new(VoiceMessageTranscriber::new(surface)),
        Box::new(SteamStatusSync::default()),
        Box::new(InviteDefaults::default()),
        Box::new(StatusPresets::default()),
        Box::new(WaitForSlot::new(surface)),
        Box::new(UserVoice::default()),
        Box::new(Summaries::new(surface)),
        Box::new(ToneIndicators),
        Box::new(NoRpc),
    ]
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use serde_json::Value;
    use vibecord_control::known;
    use vibecord_plugin_api::{ControlRefusal, HookContext, PluginSettings, Session};

    use super::*;

    #[test]
    fn plugin_ids_are_unique_kebab_case() {
        let plugins = builtin(&Surface::default());
        let ids: HashSet<_> = plugins.iter().map(|plugin| plugin.meta().id).collect();

        assert_eq!(ids.len(), plugins.len());
        assert!(ids.iter().all(|id| {
            id.bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte == b'-')
        }));
    }

    #[test]
    fn chat_commands_have_discord_names_and_do_not_collide() {
        let plugins = builtin(&Surface::default());
        let mut names = HashSet::from(["vibecord"]);

        for command in plugins
            .iter()
            .flat_map(|plugin| plugin.meta().chat_commands)
        {
            assert!((1..=32).contains(&command.name.len()), "{}", command.name);
            assert!(
                command.name.bytes().all(|byte| byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || byte == b'-'
                    || byte == b'_'),
                "{}",
                command.name
            );
            assert!((1..=100).contains(&command.description.len()));
            assert!(
                names.insert(command.name),
                "{} is declared twice",
                command.name
            );

            for option in command.options {
                assert!((1..=32).contains(&option.name.len()), "{}", option.name);
                assert!((1..=100).contains(&option.description.len()));
            }
        }
    }

    #[test]
    fn local_voice_lines_reach_no_message_reading_plugin() {
        let ids: Vec<_> = builtin(&Surface::default())
            .iter()
            .map(|plugin| plugin.meta().id)
            .collect();
        let position = |wanted: &str| ids.iter().position(|id| *id == wanted).unwrap();

        for earlier in [
            "message-logger",
            "message-notifier",
            "keyword-notify",
            "bypass-dnd",
            "ping-notifications",
        ] {
            assert!(position(earlier) < position("voice-join-messages"));
        }
    }

    #[test]
    fn decorations_from_decor_can_still_be_hidden() {
        let ids: Vec<_> = builtin(&Surface::default())
            .iter()
            .map(|plugin| plugin.meta().id)
            .collect();
        let position = |wanted: &str| ids.iter().position(|id| *id == wanted).unwrap();

        assert!(position("decor") < position("hide-profile-cosmetics"));
    }

    #[test]
    fn every_plugin_accepts_its_default_settings() {
        for mut plugin in builtin(&Surface::default()) {
            let settings = vibecord_plugin_api::PluginSettings::defaults(plugin.meta().settings);

            plugin.configure(&settings);
        }
    }

    #[test]
    fn settings_specs_are_consistent() {
        use vibecord_plugin_api::{Condition, PluginSettings, SettingKind};

        for plugin in builtin(&Surface::default()) {
            let meta = plugin.meta();
            let specs = meta.settings;
            let keys: HashSet<_> = specs.iter().map(|spec| spec.key).collect();

            assert_eq!(keys.len(), specs.len(), "{} repeats a key", meta.id);
            assert!(PluginSettings::resolve(specs, &serde_json::Map::new()).is_ok());

            for (position, spec) in specs.iter().enumerate() {
                let options = spec.kind.options();
                let values: HashSet<_> = options.iter().map(|(value, _)| *value).collect();

                assert_eq!(values.len(), options.len(), "{}.{}", meta.id, spec.key);

                for condition in spec.requires {
                    let target = specs[..position]
                        .iter()
                        .find(|earlier| earlier.key == condition.key())
                        .unwrap_or_else(|| {
                            panic!(
                                "{}.{} needs {}, which is not declared before it",
                                meta.id,
                                spec.key,
                                condition.key()
                            )
                        });

                    match (condition, target.kind) {
                        (Condition::On(_) | Condition::Off(_), SettingKind::Bool { .. }) => {}
                        (
                            Condition::Is(_, value) | Condition::IsNot(_, value),
                            SettingKind::Choice { options, .. },
                        ) => assert!(
                            options.iter().any(|(option, _)| option == value),
                            "{}.{} names {value}",
                            meta.id,
                            spec.key
                        ),
                        _ => panic!("{}.{} has a condition of the wrong kind", meta.id, spec.key),
                    }
                }
            }

            for command in meta.message_commands {
                assert!(
                    (1..=32).contains(&command.name.chars().count()),
                    "{}",
                    command.name
                );
            }
        }
    }

    #[test]
    fn what_both_sides_of_the_control_socket_name_is_declared_by_its_plugin() {
        let session = Session::default();
        let mut plugins = builtin(&Surface::default());

        for known in known::PLUGINS {
            let plugin = plugins
                .iter_mut()
                .find(|plugin| plugin.meta().id == known.id)
                .unwrap_or_else(|| panic!("no plugin `{}`", known.id));

            for key in known.settings {
                let declared = plugin.meta().settings.iter().any(|spec| spec.key == *key);

                assert!(declared, "`{}` declares no setting `{key}`", known.id);
            }

            plugin.configure(&PluginSettings::defaults(plugin.meta().settings));

            for name in known.requests {
                let answer = plugin.on_control(HookContext::new(&session), name, &Value::Null);

                assert_ne!(
                    answer,
                    Err(ControlRefusal::UnknownControl),
                    "`{}` does not take `{name}`",
                    known.id
                );
            }
        }
    }
}
