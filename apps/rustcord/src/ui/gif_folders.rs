//! BetterGifPicker's folders and words for your favourite GIFs, kept on this
//! PC by the GIF's address: Discord's own list knows nothing of them.

use super::button::{Button, Size};
use super::compose_tools::form_input;
use super::forum::pill;
use crate::i18n::tr;
use crate::style::Theme;
use discord::settings_proto::FavoriteGif;
use eframe::egui::{self, vec2, Ui};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const MOST_FOLDERS: usize = 64;
const MOST_GIFS: usize = 2500;

#[derive(Default, Serialize, Deserialize)]
struct Index {
    folders: Vec<String>,
    items: BTreeMap<String, Item>,
}

#[derive(Default, Serialize, Deserialize)]
struct Item {
    folder: Option<String>,
    tags: String,
}

#[derive(Default)]
pub(crate) struct Library {
    index: Index,
    selected: Option<String>,
    edit: Option<Edit>,
    dirty: bool,
}

enum Edit {
    Folder(Option<String>, String),
    Gif(String, Item),
}

struct Drag(String);

impl Library {
    pub fn load(json: &str) -> Self {
        let index = serde_json::from_str::<Index>(json).ok()
            .filter(|i| i.folders.len() <= MOST_FOLDERS && i.items.len() <= MOST_GIFS).unwrap_or_default();
        Self { index, ..Default::default() }
    }

    /// The folder that is open; none for "All".
    pub fn open_folder(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    fn rename(&mut self, old: Option<&str>, new: Option<String>) {
        if let Some(old) = old {
            self.index.folders.retain(|name| name != old);
            for item in self.index.items.values_mut().filter(|i| i.folder.as_deref() == Some(old)) {
                item.folder.clone_from(&new);
            }
        }
        if let Some(name) = &new {
            self.index.folders.push(name.clone());
        }
        self.selected = new;
        self.dirty = true;
    }

    pub fn matches(&self, url: &str, src: &str, q: &str) -> bool {
        let item = self.index.items.get(url);
        (self.selected.is_none() || item.and_then(|i| i.folder.as_ref()) == self.selected.as_ref())
            && (q.is_empty() || url.to_lowercase().contains(q) || src.to_lowercase().contains(q)
                || item.is_some_and(|i| i.tags.to_lowercase().contains(q)))
    }

    pub fn tile(&mut self, resp: &egui::Response, url: &str) {
        if resp.drag_started() {
            resp.dnd_set_drag_payload(Drag(url.to_owned()));
        }
        if resp.secondary_clicked() {
            let mut item = Item::default();
            if let Some(saved) = self.index.items.get(url) {
                item.folder.clone_from(&saved.folder);
                item.tags.clone_from(&saved.tags);
            }
            self.edit = Some(Edit::Gif(url.to_owned(), item));
        }
    }

    /// The folders over the favourites. What makes or changes one is written
    /// here too: a dialog of its own would close the picker.
    pub fn bar(&mut self, ui: &mut Ui, t: &Theme) {
        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
        let mut edit = self.edit.take();
        let mut done = false;
        match &mut edit {
            Some(Edit::Folder(old, name)) => {
                ui.horizontal(|ui| {
                    ui.set_height(40.0);
                    let r = ui.allocate_ui(vec2(ui.available_width() - if old.is_some() { 240.0 } else { 152.0 }, 40.0), |ui| form_input(ui, t, name, tr("Folder name"), 40, egui::Id::new("gif_folder_name"))).inner;
                    let named = name.trim().to_owned();
                    let valid = !named.is_empty() && !self.index.folders.contains(&named);
                    let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if Button::primary("Save").size(Size::Sm).enabled(valid).show(ui, t).clicked() || (valid && enter) {
                        self.rename(old.as_deref(), Some(named));
                        done = true;
                    }
                    if old.is_some() && Button::critical("Delete").size(Size::Sm).show(ui, t).on_hover_text(tr("The GIFs in it stay in your favourites.")).clicked() {
                        self.rename(old.as_deref(), None);
                        done = true;
                    }
                    done |= Button::secondary("Cancel").size(Size::Sm).show(ui, t).clicked();
                });
            }
            Some(Edit::Gif(url, item)) => {
                self.pills(ui, t, &mut item.folder, "No folder", true);
                ui.horizontal(|ui| {
                    ui.set_height(40.0);
                    ui.allocate_ui(vec2(ui.available_width() - 152.0, 40.0), |ui| form_input(ui, t, &mut item.tags, tr("Words to find it by"), 256, egui::Id::new("gif_tags")));
                    if Button::primary("Save").size(Size::Sm).show(ui, t).clicked() {
                        self.index.items.insert(url.clone(), std::mem::take(item));
                        self.dirty = true;
                        done = true;
                    }
                    done |= Button::secondary("Cancel").size(Size::Sm).show(ui, t).clicked();
                });
            }
            None => {
                let mut selected = self.selected.take();
                self.pills(ui, t, &mut selected, "All", false);
                self.selected = selected;
            }
        }
        if !done && edit.is_some() {
            self.edit = edit;
        }
        ui.add_space(4.0);
    }

    /// A row of folders, one of them picked; while `editing` a GIF, just to
    /// pick from. Otherwise GIFs are dropped on them, a right-click changes
    /// one, and the last button makes a new one.
    fn pills(&mut self, ui: &mut Ui, t: &Theme, picked: &mut Option<String>, none: &str, editing: bool) {
        crate::ui::scroll::horizontal().id_salt(("gif_folders", editing)).max_height(34.0).show(ui, |ui| {
            ui.horizontal(|ui| {
                let mut dropped = None;
                for folder in std::iter::once(None).chain(self.index.folders.iter().map(Some)) {
                    let name = folder.map_or_else(|| tr(none), String::as_str);
                    let r = pill(ui, t, name, None, picked.as_ref() == folder, 30.0, egui::Sense::click());
                    if r.clicked() {
                        *picked = folder.cloned();
                    }
                    if editing {
                        continue;
                    }
                    if let Some(name) = folder.filter(|_| r.secondary_clicked()) {
                        self.edit = Some(Edit::Folder(Some(name.clone()), name.clone()));
                    }
                    if r.dnd_hover_payload::<Drag>().is_some() {
                        ui.painter().rect_stroke(r.rect, 15.0, egui::Stroke::new(2.0_f32, t.accent));
                    }
                    if let Some(drag) = r.dnd_release_payload::<Drag>() {
                        dropped = Some((drag.0.clone(), folder.cloned()));
                    }
                }
                if let Some((url, folder)) = dropped {
                    self.index.items.entry(url).or_default().folder = folder;
                    self.dirty = true;
                }
                if !editing && self.index.folders.len() < MOST_FOLDERS {
                    let tip = tr("Drag a GIF onto a folder, or right-click it to pick a folder and words to find it by.");
                    if pill(ui, t, tr("New Folder"), None, false, 30.0, egui::Sense::click()).on_hover_text(tip).clicked() {
                        self.edit = Some(Edit::Folder(None, String::new()));
                    }
                }
            });
        });
    }

    pub fn save(&mut self, favourites: &[FavoriteGif]) -> Option<String> {
        if !std::mem::take(&mut self.dirty) { return None; }
        let urls: std::collections::HashSet<_> = favourites.iter().map(|g| g.url.as_str()).collect();
        self.index.items.retain(|url, i| urls.contains(url.as_str()) && url.len() <= 4096 && (i.folder.is_some() || !i.tags.is_empty()));
        while self.index.items.len() > MOST_GIFS { self.index.items.pop_first(); }
        serde_json::to_string(&self.index).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renaming_and_deleting_preserve_tags() {
        let mut lib = Library::default();
        lib.rename(None, Some("Cats".into()));
        lib.index.items.insert("a".into(), Item { folder: lib.selected.clone(), tags: "Funny pet".into() });
        lib.rename(Some("Cats"), Some("Animals".into()));
        assert!(lib.matches("a", "", "funny"));
        assert!(!lib.matches("b", "", ""));
        lib.rename(Some("Animals"), None);
        assert!(lib.matches("a", "", "pet"));
        assert!(lib.matches("b", "", ""));
    }
}
