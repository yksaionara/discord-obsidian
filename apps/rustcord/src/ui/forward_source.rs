//! The line under a forwarded message that says where it came from, as on
//! Discord: the server's icon and name (from another server) or the
//! "#channel" (from this one), when it was sent, and a chevron. A click goes
//! to the original.
//!
//! A message from somewhere you can't look into shows only its time.

use discord::model::{Channel, Id, IncomingReference};
use eframe::egui::{self, pos2, vec2, Color32, Rect, Sense, Ui};

use crate::store::Store;
use crate::style::{icon, overlay, Theme};

const HEIGHT: f32 = 24.0;
const ICON: f32 = 16.0;
const CHEVRON: f32 = 12.0;

/// Where a forward came from, as far as you may know it.
struct Source<'a> {
    channel: &'a Channel,
    message: Id,
}

impl<'a> Source<'a> {
    fn of(store: &'a Store, reference: Option<&IncomingReference>) -> Option<Source<'a>> {
        let r = reference?;
        let (channel, message) = (r.channel_id?, r.message_id?);
        if !store.can_open_unasked(channel) {
            return None;
        }
        Some(Source { channel: store.channels.get(&channel)?, message })
    }

    fn link(&self) -> String {
        let place = self.channel.guild_id.map_or_else(|| "@me".to_owned(), |g| g.to_string());
        format!("https://discord.com/channels/{place}/{}/{}", self.channel.id, self.message)
    }
}

/// Draw the source of a forward shown in `shown_in` (that chat's server);
/// `when` is the original's time.
pub fn show(ui: &mut Ui, t: &Theme, store: &Store, reference: Option<&IncomingReference>, shown_in: Option<Id>, when: &str) {
    let Some(source) = Source::of(store, reference) else {
        ui.label(egui::RichText::new(when).size(12.0).color(t.text_muted));
        return;
    };
    // From another server: that server. From this one, or a DM: the channel.
    let guild = source.channel.guild_id.filter(|g| Some(*g) != shown_in).and_then(|g| store.guilds.get(&g));
    let name = match guild {
        Some(g) => g.guild.name.clone(),
        None if source.channel.guild_id.is_some() => format!("#{}", Store::channel_label(source.channel)),
        None => store.label(source.channel),
    };

    let font = crate::style::medium(12.0);
    let time = ui.painter().layout_no_wrap(format!("•  {when}"), font.clone(), Color32::PLACEHOLDER);
    let icon_w = if guild.is_some() { ICON + 6.0 } else { 0.0 };
    let fixed = 6.0 + icon_w + 6.0 + time.size().x + 4.0 + CHEVRON + 6.0;
    let mut job = egui::text::LayoutJob::simple_singleline(name.clone(), font, Color32::PLACEHOLDER);
    job.wrap = egui::text::TextWrapping { max_width: (ui.available_width() - fixed).max(24.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
    let label = ui.fonts(|f| f.layout_job(job));

    ui.add_space(4.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(fixed + label.size().x, HEIGHT), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("{}: {name}", crate::i18n::tr("Jump to Message"))));
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(crate::i18n::tr("Jump to Message"));
    if ui.is_rect_visible(rect) {
        let lit = resp.hovered() || resp.has_focus();
        let ink = if lit { t.interactive_hover } else { t.text_muted };
        ui.painter().rect_filled(rect, 8.0, overlay(if lit { 0.08 } else { 0.04 }));
        let mut x = rect.left() + 6.0;
        if let Some(g) = guild {
            let tile = Rect::from_min_size(pos2(x, rect.center().y - ICON / 2.0), vec2(ICON, ICON));
            super::invite_card::guild_icon(ui, t, tile, g.guild.id, g.guild.icon.as_deref(), &g.guild.name, 4.0);
            x += icon_w;
        }
        let y = |h: f32| (rect.center().y - h / 2.0).round();
        let label_w = label.size().x;
        ui.painter().galley(pos2(x, y(label.size().y)), label, ink);
        x += label_w + 6.0;
        ui.painter().galley(pos2(x, y(time.size().y)), time, ink);
        let chevron = Rect::from_center_size(pos2(rect.right() - 6.0 - CHEVRON / 2.0, rect.center().y), vec2(CHEVRON, CHEVRON));
        super::paint_icon(ui.painter(), chevron, icon::CHEVRON_SMALL_RIGHT, ink);
    }
    if resp.clicked() {
        super::leaving::open_link(ui.ctx(), &source.link());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_forward_links_to_its_original_unless_you_cant_open_it() {
        let mut store = Store::default();
        let dm = Channel { id: Id(5), kind: 1, ..Default::default() };
        store.channels.insert(dm.id, dm);
        let from = |channel: u64| IncomingReference { kind: 1, channel_id: Some(Id(channel)), message_id: Some(Id(9)), guild_id: None };
        assert_eq!(Source::of(&store, Some(&from(5))).map(|s| s.link()).as_deref(), Some("https://discord.com/channels/@me/5/9"));
        assert!(Source::of(&store, Some(&from(6))).is_none(), "a channel RustCord doesn't know");
        assert!(Source::of(&store, None).is_none());
    }
}
