//! Soundboard, as Discord's server settings have it: the server's sounds in
//! its boost level's slots, each with its emoji, name and who added it,
//! Upload Sound and a sound's edit, which open a dialog of its file, name,
//! related emoji and volume, and Delete, which asks first.

use std::path::PathBuf;

use super::*;
use crate::chat::{ServerSound, SoundsAction};

/// Sound slots by boost level, as Discord's client counts them.
pub const SOUND_SLOTS: [usize; 4] = [8, 24, 36, 48];
/// The shortest and longest name Discord takes.
pub const SOUND_NAME_MIN: usize = 2;
pub const SOUND_NAME_LIMIT: usize = 32;

/// Something done on Soundboard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SoundInput {
    /// Upload Sound, or a sound's edit, by its id.
    Upload,
    Edit(String),
    Name(String),
    /// The related emoji, as typed: a Unicode emoji, or nothing.
    Emoji(String),
    /// From 0 to 100.
    Volume(u8),
    File(PathBuf),
    Save,
    Cancel,
    Delete(String),
    ConfirmDelete,
    CancelDelete,
}

/// The upload or edit dialog, as filled in so far.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SoundDraft {
    /// The sound changed; none for a new one, which takes a file.
    pub editing: Option<String>,
    pub name: String,
    pub emoji: String,
    pub volume: u8,
    pub file: Option<PathBuf>,
    pub saving: bool,
    pub error: Option<String>,
}

impl SoundDraft {
    /// The file's name, as the dialog shows it.
    pub fn file_name(&self) -> String {
        self.file
            .as_ref()
            .and_then(|file| file.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    pub fn ready(&self) -> bool {
        let name = self.name.trim().chars().count();
        !self.saving
            && (SOUND_NAME_MIN..=SOUND_NAME_LIMIT).contains(&name)
            && (self.editing.is_some() || self.file.is_some())
    }
}

/// The server's sounds, as Discord sent them.
#[derive(Clone, Debug, Default)]
pub struct SoundsPage {
    pub sounds: Vec<ServerSound>,
    pub premium_tier: u8,
    pub draft: Option<SoundDraft>,
    /// The sound Delete asks about, by its id.
    pub deleting: Option<String>,
    pub busy: bool,
    pub error: Option<String>,
}

impl SoundsPage {
    pub fn new(sounds: Vec<ServerSound>, premium_tier: u8) -> Self {
        Self {
            sounds,
            premium_tier,
            ..Self::default()
        }
    }

    pub fn slots(&self) -> usize {
        SOUND_SLOTS[usize::from(self.premium_tier.min(3))]
    }

    pub(super) fn input(&mut self, input: SoundInput) -> Option<SoundsAction> {
        match input {
            SoundInput::Upload => {
                if self.sounds.len() < self.slots() {
                    self.draft = Some(SoundDraft {
                        volume: 100,
                        ..SoundDraft::default()
                    });
                }
                None
            }
            SoundInput::Edit(id) => {
                let sound = self.sounds.iter().find(|sound| sound.id == id)?;
                self.draft = Some(SoundDraft {
                    editing: Some(id),
                    name: sound.name.clone(),
                    emoji: sound.emoji.clone(),
                    volume: sound.volume,
                    ..SoundDraft::default()
                });
                None
            }
            SoundInput::Name(name) => {
                self.draft.as_mut()?.name = name;
                None
            }
            SoundInput::Emoji(emoji) => {
                self.draft.as_mut()?.emoji = emoji;
                None
            }
            SoundInput::Volume(volume) => {
                self.draft.as_mut()?.volume = volume.min(100);
                None
            }
            SoundInput::File(file) => {
                let draft = self
                    .draft
                    .as_mut()
                    .filter(|draft| draft.editing.is_none())?;
                // Named after the file, as Discord's dialog fills it in.
                if draft.name.trim().is_empty() {
                    draft.name = file
                        .file_stem()
                        .map(|stem| {
                            stem.to_string_lossy()
                                .chars()
                                .take(SOUND_NAME_LIMIT)
                                .collect()
                        })
                        .unwrap_or_default();
                }
                draft.file = Some(file);
                draft.error = None;
                None
            }
            SoundInput::Cancel => {
                self.draft = None;
                None
            }
            SoundInput::Save => {
                let draft = self.draft.as_mut().filter(|draft| draft.ready())?;
                draft.saving = true;
                draft.error = None;
                let (name, emoji, volume) = (
                    draft.name.trim().to_owned(),
                    draft.emoji.trim().to_owned(),
                    draft.volume,
                );
                Some(match (&draft.editing, &draft.file) {
                    (Some(id), _) => SoundsAction::Change {
                        id: id.clone(),
                        name,
                        emoji,
                        volume,
                    },
                    (None, Some(file)) => SoundsAction::Create {
                        name,
                        emoji,
                        volume,
                        file: file.clone(),
                    },
                    (None, None) => return None,
                })
            }
            SoundInput::Delete(id) => {
                self.sounds.iter().any(|sound| sound.id == id).then(|| {
                    self.deleting = Some(id);
                })?;
                None
            }
            SoundInput::CancelDelete => {
                self.deleting = None;
                None
            }
            SoundInput::ConfirmDelete => {
                if self.busy {
                    return None;
                }
                let id = self.deleting.clone()?;
                self.busy = true;
                self.error = None;
                Some(SoundsAction::Delete(id))
            }
        }
    }

    /// Discord answered with the sounds as they are now, or why the change
    /// didn't go: in the dialog for its change, on the page for a delete.
    pub(super) fn changed(&mut self, result: Result<Vec<ServerSound>, String>) {
        let deleting = self.deleting.take().is_some();
        self.busy = false;
        match result {
            Ok(sounds) => {
                self.sounds = sounds;
                if !deleting {
                    self.draft = None;
                }
            }
            Err(error) => match self.draft.as_mut().filter(|_| !deleting) {
                Some(draft) => {
                    draft.saving = false;
                    draft.error = Some(error);
                }
                None => self.error = Some(error),
            },
        }
    }
}

impl Application {
    fn sounds_page(&mut self, server: Option<&str>) -> Option<(String, &mut SoundsPage)> {
        let settings = self
            .state
            .server_settings
            .as_mut()
            .filter(|settings| server.is_none_or(|server| settings.server == server))?;
        match settings.page.as_mut()? {
            Page::Sounds(page) => Some((settings.server.clone(), page)),
            _ => None,
        }
    }

    pub(in crate::application) fn sound_input(&mut self, input: SoundInput) -> Vec<Effect> {
        let Some((server, page)) = self.sounds_page(None) else {
            return vec![];
        };
        match page.input(input) {
            Some(action) => vec![Effect::Backend(Command::Discord(DiscordCommand::Sounds {
                server,
                action: Box::new(action),
            }))],
            None => vec![],
        }
    }

    pub(in crate::application) fn sounds_changed(
        &mut self,
        server: String,
        result: Result<Vec<ServerSound>, String>,
    ) {
        if let Some((_, page)) = self.sounds_page(Some(&server)) {
            page.changed(result);
        }
    }
}
