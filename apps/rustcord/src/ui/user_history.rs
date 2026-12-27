//! UserHistory's part of the app: who it watches (friends and people with a
//! DM), what the gateway says of them, and the earlier names on profiles.

use crate::app::RustCord;
use discord::model::{Id, User};
use eframe::egui::{self, Ui};
use rencord::plugins::user_history::UserHistory;

impl RustCord {
    pub(crate) fn history_contacts(&mut self, initial: bool) {
        let Some(history) = self.rencord.plugin_mut::<UserHistory>("UserHistory") else { return };
        let Some(account) = self.store.me_id() else { return };
        let mut ids: std::collections::HashSet<_> = self.store.relationships.values().filter(|r| r.kind == 1).map(|r| r.id).take(1500).collect();
        for channel in self.store.dm_list().iter().filter_map(|id| self.store.channels.get(id)) {
            for user in &channel.recipients {
                if ids.len() >= 1500 { break; }
                ids.insert(user.id);
            }
        }
        let before = std::mem::replace(&mut history.contacts, ids);
        let added: Vec<_> = history.contacts.iter().filter(|id| initial || !before.contains(*id)).copied().collect();
        for id in added {
            if let Some(user) = self.store.users.get(&id) { history.observe(account, user); }
        }
    }

    pub(crate) fn history_event(&mut self, user: &serde_json::Value) {
        let Some(id) = Id::from_value(&user["id"]) else { return };
        let Some(history) = self.rencord.plugin_mut::<UserHistory>("UserHistory") else { return };
        if !history.contacts.contains(&id) || user.get("username").is_none() { return; }
        let Some(account) = self.store.me_id() else { return };
        if let Ok(mut next) = <User as serde::Deserialize>::deserialize(user) {
            if let Some(old) = self.store.users.get(&id) {
                if user.get("avatar").is_none() { next.avatar.clone_from(&old.avatar); }
                if user.get("global_name").is_none() { next.global_name.clone_from(&old.global_name); }
            }
            history.observe(account, &next);
        }
    }

    pub(super) fn earlier_names(&self, ui: &mut Ui, user: Id) {
        let Some(entry) = self.rencord.enabled("UserHistory") else { return };
        let Some(me) = self.store.me_id() else { return };
        let plugin: &dyn std::any::Any = &*entry.plugin;
        let Some(history) = plugin.downcast_ref::<UserHistory>() else { return };
        if !history.contacts.contains(&user) { return; }
        let mut rows = history.earlier(me, user).peekable();
        if rows.peek().is_none() { return; }
        let t = &self.theme;
        ui.add_space(16.0);
        ui.label(egui::RichText::new(crate::i18n::tr("Earlier Names")).font(crate::style::medium(14.0)).color(t.header_primary));
        ui.add_space(4.0);
        crate::ui::scroll::vertical().id_salt(("earlier_names", user)).max_height(132.0).show(ui, |ui| {
            for row in rows {
                ui.horizontal(|ui| {
                    ui.set_height(28.0);
                    if let Some(hash) = &row.avatar {
                        let key = egui::Id::new(("past_avatar", user, hash));
                        let picture = ui.data_mut(|d| d.get_temp_mut_or_insert_with::<Option<std::sync::Arc<[u8]>>>(key, || {
                            [64, 128, 32, 256].into_iter().find_map(|size| {
                                let url = format!("https://cdn.discordapp.com/avatars/{user}/{hash}.png?size={size}");
                                crate::net_images::cached_avatar(&url)
                            })
                        }).clone());
                        if let Some(bytes) = picture {
                            let uri = format!("bytes://history/{user}/{hash}.png");
                            ui.add(egui::Image::from_bytes(uri, egui::load::Bytes::Shared(bytes)).fit_to_exact_size(egui::vec2(24.0, 24.0)).rounding(12.0));
                        }
                    }
                    let text = row.display.as_ref().map_or_else(|| format!("@{}", row.username), |n| format!("{n} · @{}", row.username));
                    ui.add(egui::Label::new(egui::RichText::new(&text).size(14.0).color(t.text_normal)).truncate()).on_hover_text(text);
                });
            }
        });
    }
}
