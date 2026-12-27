//! Named CustomRPC presets. The active one lives in the ordinary settings
//! so an existing presence needs no migration and edits take effect at once.

use super::button::{icon_button, Button, Size};
use crate::i18n::tr;
use crate::style::{icon, Theme};
use eframe::egui::{self, Ui};
use rencord::{PluginSettings, SettingValue};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

type Fields = BTreeMap<String, SettingValue>;

#[derive(Default, Serialize, Deserialize)]
struct Profiles {
    active: String,
    others: BTreeMap<String, Fields>,
}

pub(super) enum Change {
    Copy(String),
    Rename(String),
    Switch(String),
    Delete,
}

const KEY: &str = "rpcProfiles";

fn load(s: &PluginSettings) -> Profiles {
    serde_json::from_str(&s.text(KEY)).unwrap_or_default()
}

fn label(name: &str) -> &str {
    if name.is_empty() { tr("Default") } else { name }
}

/// The profile in use, and the ways to add, rename or delete one.
pub(super) fn controls(ui: &mut Ui, t: &Theme, s: &PluginSettings) -> Option<Change> {
    let mut change = None;
    let active = s.text("rpcActive");
    let several = s.bool("rpcMultiple");
    ui.label(egui::RichText::new(tr("Profile")).size(14.0).color(t.header_primary));
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        let width = ui.available_width() - if several { 48.0 } else { 0.0 };
        super::select::Select::from_id_salt("rpc_picker").width(width).selected_text(label(&active)).show_ui(ui, |ui| {
            super::select::option(ui, true, label(&active));
            for name in load(s).others.keys() {
                if super::select::option(ui, false, label(name)).clicked() {
                    change = Some(Change::Switch(name.clone()));
                }
            }
        });
        if several && icon_button(ui, t, icon::DELETE, Size::Md, "Delete").on_hover_text(tr("Delete")).clicked() {
            change = Some(Change::Delete);
        }
    });
    ui.add_space(8.0);
    let id = ui.id().with("rpc_name");
    let mut name = ui.data(|d| d.get_temp::<String>(id)).unwrap_or_default();
    super::compose_tools::form_input(ui, t, &mut name, tr("A name for a new profile"), 40, id.with("text"));
    let next = name.trim().to_owned();
    if !next.is_empty() {
        let valid = next != label(&active) && next != tr("Default");
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if Button::primary("Save as New").size(Size::Sm).enabled(valid).show(ui, t).clicked() {
                change = Some(Change::Copy(next.clone()));
            }
            if Button::secondary("Rename").size(Size::Sm).enabled(valid).show(ui, t).clicked() {
                change = Some(Change::Rename(next.clone()));
            }
        });
    }
    ui.add_space(8.0);
    if change.is_some() {
        name.clear();
    }
    ui.data_mut(|d| d.insert_temp(id, name));
    change
}

fn apply(s: &PluginSettings, change: Change) -> Option<Fields> {
    let mut profiles = load(s);
    let mut fields: Fields = s.defs().iter().map(|d| (d.key.to_owned(), s.get(d.key))).collect();
    match change {
        Change::Rename(name) if !profiles.others.contains_key(&name) => profiles.active = name,
        Change::Copy(name) if profiles.others.len() < 19 && !profiles.others.contains_key(&name) => {
            profiles.others.insert(profiles.active, fields.clone());
            profiles.active = name;
        }
        Change::Switch(name) => {
            let saved = profiles.others.remove(&name)?;
            profiles.others.insert(profiles.active, fields);
            profiles.active = name;
            fields = saved;
        }
        Change::Delete => (profiles.active, fields) = profiles.others.pop_first()?,
        _ => return None,
    }
    fields.insert("rpcActive".into(), SettingValue::Text(profiles.active.clone()));
    fields.insert("rpcMultiple".into(), SettingValue::Bool(!profiles.others.is_empty()));
    fields.insert(KEY.into(), SettingValue::Text(serde_json::to_string(&profiles).ok()?));
    Some(fields)
}

impl crate::app::RustCord {
    pub(super) fn switch_rpc(&mut self, index: usize, change: Change) {
        let Some(entry) = self.rencord.entries().get(index) else { return };
        if let Some(values) = apply(&entry.settings, change) {
            self.rencord.set_settings(index, values);
            self.custom_rpc_refresh();
        } else {
            self.toast(tr("Choose a different name or remove a profile. You can keep up to 20."), true);
        }
    }
}

#[test]
fn edits_stay_with_their_profile() {
    use rencord::Plugin;
    let defs = rencord::plugins::custom_rpc::CustomRpc.settings();
    let mut settings = PluginSettings::new(defs.clone(), Fields::new());
    settings.set("details", SettingValue::Text("first".into()));
    let copy = apply(&settings, Change::Copy("Second".into())).unwrap();
    let mut second = PluginSettings::new(defs, copy);
    second.set("details", SettingValue::Text("second".into()));
    let first = apply(&second, Change::Switch(String::new())).unwrap();
    assert_eq!(first.get("details"), Some(&SettingValue::Text("first".into())));
}
