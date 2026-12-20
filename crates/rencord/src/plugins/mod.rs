//! Built-in Rencord plugins. To add one: implement [`crate::Plugin`] in a new
//! module and register it in [`builtin`].

mod always_trust;
mod anonymise_file_names;
pub mod better_folders;
pub mod better_gif_picker;
mod better_nsfw_tag;
mod clear_urls;
mod compress_to_fit;
pub mod fake_nitro;
mod game_activity_toggle;
mod member_count;
mod message_logger;
pub mod message_select;
pub mod mic_soundboard;
mod no_blocked_messages;
pub mod no_pending_count;
mod no_reply_mention;
pub mod open_in_app;
mod platform_indicators;
mod reverse_image_search;
mod send_timestamps;
pub mod server_details;
mod show_hidden_channels;
mod silent_message_toggle;
mod silent_typing;
pub mod spotify_controls;
pub mod staff_tag;
mod text_replace;
pub mod translate;
pub mod ui_plugins;
mod unindent;
pub mod view_profile_picture;
pub mod vencord_ui;
pub mod voice_chat_double_click;
pub mod voice_messages;

pub use always_trust::AlwaysTrust;
pub use anonymise_file_names::AnonymiseFileNames;
pub use better_folders::BetterFolders;
pub use better_gif_picker::BetterGifPicker;
pub use better_nsfw_tag::BetterNsfwTag;
pub use clear_urls::ClearUrls;
pub use compress_to_fit::CompressToFit;
pub use fake_nitro::FakeNitro;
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
pub use view_profile_picture::ViewProfilePicture;
pub use vencord_ui::{
    CharacterCounter, CopyFileContents, FriendsSince, ImageFilename, RelationshipNotifier, ReplyTimestamp, ServerListIndicators, ShowTimeoutDuration,
};
pub use voice_chat_double_click::VoiceChatDoubleClick;
pub use voice_messages::VoiceMessages;

use crate::Plugin;

pub fn builtin() -> Vec<Box<dyn Plugin>> {
    vec![
        Box::new(MessageLogger),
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
        Box::new(NoPendingCount),
        Box::new(BetterGifPicker),
        Box::new(ShowHiddenChannels),
        Box::new(FakeNitro),
        Box::new(SpotifyControls),
        Box::new(CompressToFit),
        Box::new(MicSoundboard),
        Box::new(VoiceMessages),
        Box::new(OpenInApp),
        Box::new(StaffTag),
        Box::new(ServerDetails),
        Box::new(ViewProfilePicture),
        Box::new(CharacterCounter),
        Box::new(CopyFileContents),
        Box::new(FriendsSince),
        Box::new(ImageFilename),
        Box::new(RelationshipNotifier),
        Box::new(ReplyTimestamp),
        Box::new(ServerListIndicators),
        Box::new(ShowTimeoutDuration),
        Box::new(VoiceChatDoubleClick),
    ]
}
