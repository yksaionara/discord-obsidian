//! Built-in Rencord plugins. To add one: implement [`crate::Plugin`] in a new
//! module and register it in [`builtin`].

mod always_trust;
mod anonymise_file_names;
pub mod better_folders;
pub mod better_gif_picker;
pub mod better_sessions;
mod better_nsfw_tag;
mod clear_urls;
mod compress_to_fit;
pub mod do_not_track;
pub mod fake_nitro;
pub mod fake_message;
mod game_activity_toggle;
mod member_count;
mod image_zoom;
pub mod message_filter;
pub mod message_logger;
pub mod message_select;
pub mod mic_soundboard;
pub mod quest_helper;
pub mod voice_effects;
pub mod new_guild_settings;
mod no_blocked_messages;
pub mod no_pending_count;
mod no_reply_mention;
pub mod open_in_app;
pub mod pin_dms;
mod platform_indicators;
mod reverse_image_search;
mod send_timestamps;
pub mod server_details;
mod show_hidden_channels;
pub mod silent_message_toggle;
pub mod silent_typing;
pub mod spotify_controls;
pub mod staff_tag;
mod text_replace;
pub mod translate;
pub mod ui_plugins;
pub mod user_history;
mod unindent;
pub mod usrbg;
pub mod view_profile_picture;
pub mod vencord_ui;
pub mod voice_chat_double_click;
pub mod voice_messages;

pub use always_trust::AlwaysTrust;
pub use anonymise_file_names::AnonymiseFileNames;
pub use better_folders::BetterFolders;
pub use better_gif_picker::BetterGifPicker;
pub use better_sessions::BetterSessions;
pub use better_nsfw_tag::BetterNsfwTag;
pub use clear_urls::ClearUrls;
pub use compress_to_fit::CompressToFit;
pub use do_not_track::DoNotTrack;
pub use fake_nitro::FakeNitro;
pub use fake_message::FakeMessage;
pub use game_activity_toggle::GameActivityToggle;
pub use member_count::MemberCount;
pub use message_logger::MessageLogger;
pub use message_select::MessageSelect;
pub use mic_soundboard::MicSoundboard;
pub use no_blocked_messages::NoBlockedMessages;
pub use no_pending_count::NoPendingCount;
pub use no_reply_mention::NoReplyMention;
pub use open_in_app::OpenInApp;
pub use platform_indicators::PlatformIndicators;
pub use reverse_image_search::ReverseImageSearch;
pub use send_timestamps::SendTimestamps;
pub use server_details::ServerDetails;
pub use show_hidden_channels::ShowHiddenChannels;
pub use silent_message_toggle::SilentMessageToggle;
pub use silent_typing::SilentTyping;
pub use spotify_controls::SpotifyControls;
pub use staff_tag::StaffTag;
pub use text_replace::TextReplace;
pub use translate::Translate;
pub use ui_plugins::{CallTimer, Dock, ReadAllNotificationsButton, ShowMeYourName, TypingIndicator, TypingTweaks, VolumeBooster, WhosWatching};
pub use unindent::Unindent;
pub use usrbg::Usrbg;
pub use view_profile_picture::ViewProfilePicture;
pub use vencord_ui::{
    CharacterCounter, CopyFileContents, FriendsSince, ImageFilename, RelationshipNotifier, ReplyTimestamp, ServerListIndicators, ShowTimeoutDuration,
};
pub use voice_chat_double_click::VoiceChatDoubleClick;
pub use voice_messages::VoiceMessages;

pub mod copy_user_urls;
pub mod custom_rpc;
pub mod copy_emoji_markdown;
pub mod voice_download;
pub mod always_expand_roles;
pub mod force_owner_crown;
pub mod better_role_dot;
pub mod plain_folder_icon;
pub mod no_server_emojis;
pub mod preview_message;
pub mod quick_mention;
pub mod no_typing_animation;
pub mod image_link;
pub mod no_mosaic;
pub mod show_all_message_buttons;
pub mod view_raw;
pub mod message_latency;
pub mod copy_message_timestamp;
pub mod copy_message_quote;
pub mod copy_attachment_links;
pub mod auto_dnd_while_playing;
pub mod music_rich_presence;
pub mod one_ping_per_dm;
pub mod streamer_mode_on_stream;
pub mod more_vencord;

use crate::Plugin;

pub fn builtin() -> Vec<Box<dyn Plugin>> {
    vec![
        Box::new(image_zoom::ImageZoom),
        Box::new(MessageLogger::default()),
        Box::new(message_filter::MessageFilter::default()),
        Box::new(ClearUrls),
        Box::new(MessageSelect),
        Box::new(SilentTyping),
        Box::new(NoReplyMention),
        Box::new(TextReplace),
        Box::new(SendTimestamps),
        Box::new(MemberCount),
        Box::new(PlatformIndicators),
        Box::new(AnonymiseFileNames),
        Box::new(Unindent),
        Box::new(ReverseImageSearch),
        Box::new(Translate),
        Box::new(SilentMessageToggle),
        Box::new(ReadAllNotificationsButton),
        Box::new(ShowMeYourName),
        Box::new(TypingIndicator),
        Box::new(TypingTweaks),
        Box::new(CallTimer),
        Box::new(WhosWatching),
        Box::new(VolumeBooster),
        Box::new(Dock),
        Box::new(AlwaysTrust),
        Box::new(NoBlockedMessages),
        Box::new(BetterNsfwTag),
        Box::new(GameActivityToggle),
        Box::new(BetterFolders),
        Box::new(pin_dms::PinDms),
        Box::new(NoPendingCount),
        Box::new(BetterGifPicker),
        Box::new(ShowHiddenChannels),
        Box::new(FakeNitro),
        Box::new(FakeMessage::new()),
        Box::new(SpotifyControls),
        Box::new(CompressToFit),
        Box::new(MicSoundboard),
        Box::new(voice_effects::VoiceEffects),
        Box::new(VoiceMessages),
        Box::new(OpenInApp),
        Box::new(StaffTag),
        Box::new(ServerDetails),
        Box::new(ViewProfilePicture),
        Box::new(Usrbg),
        Box::new(CharacterCounter),
        Box::new(CopyFileContents),
        Box::new(FriendsSince),
        Box::new(ImageFilename),
        Box::new(RelationshipNotifier),
        Box::new(ReplyTimestamp),
        Box::new(ServerListIndicators),
        Box::new(ShowTimeoutDuration),
        Box::new(VoiceChatDoubleClick),
        Box::new(copy_user_urls::CopyUserURLs),
        Box::new(copy_emoji_markdown::CopyEmojiMarkdown),
        Box::new(voice_download::VoiceDownload),
        Box::new(always_expand_roles::AlwaysExpandRoles),
        Box::new(force_owner_crown::ForceOwnerCrown),
        Box::new(better_role_dot::BetterRoleDot),
        Box::new(plain_folder_icon::PlainFolderIcon),
        Box::new(no_server_emojis::NoServerEmojis),
        Box::new(quick_mention::QuickMention),
        Box::new(no_typing_animation::NoTypingAnimation),
        Box::new(image_link::ImageLink),
        Box::new(no_mosaic::NoMosaic),
        Box::new(show_all_message_buttons::ShowAllMessageButtons),
        Box::new(view_raw::ViewRaw),
        Box::new(preview_message::PreviewMessage),
        Box::new(message_latency::MessageLatency),
        Box::new(copy_message_timestamp::CopyMessageTimestamp),
        Box::new(copy_message_quote::CopyMessageQuote),
        Box::new(copy_attachment_links::CopyAttachmentLinks),
        Box::new(auto_dnd_while_playing::AutoDNDWhilePlaying),
        Box::new(music_rich_presence::MusicRichPresence),
        Box::new(one_ping_per_dm::OnePingPerDM),
        Box::new(streamer_mode_on_stream::StreamerModeOnStream),
        Box::new(more_vencord::IrcColors),
        Box::new(more_vencord::RoleColorEverywhere),
        Box::new(more_vencord::MessageClickActions),
        Box::new(more_vencord::QuickReply),
        Box::new(more_vencord::RevealAllSpoilers),
        Box::new(more_vencord::GifPaste),
        Box::new(more_vencord::FavoriteEmojiFirst),
        Box::new(more_vencord::BlurNsfw),
        Box::new(more_vencord::UserVoiceShow),
        Box::new(more_vencord::VcNarrator),
        Box::new(more_vencord::CustomIdle),
        Box::new(more_vencord::SortFriendRequests),
        Box::new(custom_rpc::CustomRpc),
        Box::new(user_history::UserHistory::default()),
        Box::new(new_guild_settings::NewGuildSettings::default()),
        Box::new(DoNotTrack),
        Box::new(BetterSessions),
        Box::new(quest_helper::QuestHelper),
    ]
}

#[cfg(test)]
mod port_tests {
    use super::*;

    #[test]
    fn new_ports_are_registered_once_and_off_by_default() {
        let entries = builtin();
        for id in ["CopyUserURLs", "CopyEmojiMarkdown", "VoiceDownload", "AlwaysExpandRoles", "ForceOwnerCrown", "BetterRoleDot", "PlainFolderIcon", "NoServerEmojis", "QuickMention", "NoTypingAnimation", "BetterSessions", "CustomRPC", "MusicRichPresence", "USRBG", "FakeMessage", "IrcColors", "RoleColorEverywhere", "MessageClickActions", "QuickReply", "RevealAllSpoilers", "GifPaste", "FavoriteEmojiFirst", "BlurNSFW", "UserVoiceShow", "VcNarrator", "CustomIdle", "SortFriendRequests"] {
            let mut matches = entries.iter().map(|p| p.meta()).filter(|meta| meta.id == id);
            let meta = matches.next().expect("registered");
            assert!(matches.next().is_none());
            assert_eq!(meta.vencord_equivalent, Some(id));
            assert!(!meta.default_enabled);
        }
    }
}
