//! A conversation's pictures, videos, files and links, in the panel of the
//! search results: one search (`has:image` and so on) and the pager's pages.

use super::button::{icon_button, Size};
use super::chat::UiAction;
use super::members::{jump_pill, pager, SEARCH_MAX_RESULTS};
use super::search::SearchSent;
use crate::app::RustCord;
use crate::i18n::tr;
use crate::style::{bold, icon, Theme};
use discord::http::{SearchQuery, SEARCH_PAGE};
use discord::model::{Attachment, Embed, Id, Message};
use eframe::egui::{self, vec2, Align, Align2, Color32, CursorIcon, FontId, Frame, Layout, Margin, Rect, RichText, Sense, Ui};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Tab {
    Images,
    Videos,
    Files,
    Links,
}

const TABS: [(Tab, &str); 4] = [(Tab::Images, "Images"), (Tab::Videos, "Videos"), (Tab::Files, "Files"), (Tab::Links, "Links")];

impl Tab {
    fn has(self) -> &'static str {
        match self {
            Self::Images => "image",
            Self::Videos => "video",
            Self::Files => "file",
            Self::Links => "link",
        }
    }

    fn matches(self, a: &Attachment) -> bool {
        match self {
            Self::Images => a.is_image(),
            Self::Videos => crate::video_player::is_video(&a.filename, a.content_type.as_deref()),
            Self::Files | Self::Links => false,
        }
    }

    fn shows(self, e: &Embed) -> bool {
        match self {
            Self::Images => e.video.is_none() && (e.image.is_some() || e.kind.as_deref() == Some("image")),
            Self::Videos => e.video.is_some(),
            Self::Files | Self::Links => false,
        }
    }

    fn query(self, guild: Option<Id>, channel: Id, offset: u32) -> SearchQuery {
        SearchQuery {
            has: vec![self.has().into()],
            // A DM search is already scoped by its endpoint.
            channel_id: guild.map(|_| channel).into_iter().collect(),
            offset,
            ..Default::default()
        }
    }
}

/// One tile: a message's attachment or the picture of one of its embeds.
enum Media<'a> {
    File(&'a Attachment),
    Embed(&'a Embed),
}

impl RustCord {
    pub(super) fn open_gallery(&mut self, channel: Id, tab: Tab, offset: u32) {
        let Some(c) = self.store.channels.get(&channel) else { return };
        let guild = c.guild_id;
        let filters = tab.query(guild, channel, offset);
        let query = format!("has:{}", tab.has());
        let total = self.search_sent.as_ref().filter(|s| s.gallery == Some(tab) && s.channel == channel).and_then(|s| s.total);
        self.search_filters = None;
        self.send_search(SearchSent { guild, channel, dms: false, filters, total, gallery: Some(tab) }, query);
    }

    /// From a channel's or DM's menu: goes there, its pictures beside it.
    pub(super) fn show_gallery(&mut self, channel: Id) {
        if self.current_channel != Some(channel) {
            self.current_guild = self.store.channels.get(&channel).and_then(|c| c.guild_id);
            self.select_channel(Some(channel));
        }
        self.open_gallery(channel, Tab::Images, 0);
    }

    pub(super) fn close_gallery(&mut self) {
        self.stop_search_players();
        self.search = None;
        self.search_sent = None;
    }

    pub(super) fn gallery_panel(&mut self, ui: &mut Ui, sent: SearchSent, tab: Tab) {
        let ch = sent.channel;
        if self.current_channel != Some(ch) {
            self.close_gallery();
            return;
        }
        let t = &self.theme;
        let (mut switch, mut jump, mut go) = (None, None, None);
        let mut close = false;
        let mut actions = Vec::new();
        let offset = sent.filters.offset;
        let result = self.search.as_ref().and_then(|(_, result)| result.as_ref());
        let total = match result {
            Some(Ok((total, _))) => Some(*total),
            _ => sent.total,
        };
        let pages = total.map_or(0, |n| n.min(SEARCH_MAX_RESULTS).div_ceil(u64::from(SEARCH_PAGE)) as u32);
        Frame::none().inner_margin(Margin { left: 16.0, right: 16.0, top: 10.0, bottom: 0.0 }).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(bold(tr("Media, Files and Links")).size(16.0).color(t.header_primary));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    close = icon_button(ui, t, icon::CLOSE, Size::Sm, "Close").clicked();
                });
            });
            ui.add_space(4.0);
            let at = TABS.iter().position(|(kind, _)| *kind == tab).unwrap_or(0);
            switch = super::server_settings::tabs(ui, t, &TABS.map(|(_, name)| name), at).map(|i| TABS[i].0);
        });
        let list_h = (ui.available_height() - if pages > 1 { 60.0 } else { 0.0 }).max(0.0);
        super::scroll::vertical().id_salt(("gallery", ch, tab, offset)).max_height(list_h).auto_shrink([false, false]).show(ui, |ui| {
            Frame::none().inner_margin(12.0).show(ui, |ui| {
                ui.set_width(ui.available_width());
                match result {
                    None => {
                        let h = ui.available_height().max(240.0);
                        super::chat_placeholder::message_block(ui, u64::from(offset) + 1, h, t.text_normal);
                    }
                    Some(Err(e)) => {
                        ui.colored_label(t.danger, e);
                    }
                    Some(Ok((_, hits))) if hits.is_empty() => {
                        ui.label(RichText::new(tr("Nothing here yet.")).color(t.text_muted));
                    }
                    Some(Ok((_, hits))) if matches!(tab, Tab::Files | Tab::Links) => {
                        for m in hits {
                            let r = self.message_card(ui, m, &mut actions);
                            if jump_pill(ui, t, r.rect, ("gallery_card", m.id.0)) {
                                jump = Some(m.id);
                            }
                            ui.add_space(10.0);
                        }
                    }
                    Some(Ok((_, hits))) => self.gallery_tiles(ui, hits, tab, &mut actions, &mut jump),
                }
            });
        });
        if pages > 1 {
            ui.add_space(12.0);
            go = pager(ui, t, offset / SEARCH_PAGE + 1, pages, total.is_some_and(|n| n > SEARCH_MAX_RESULTS));
        }
        for action in actions {
            self.apply_action(action);
        }
        if close {
            self.close_gallery();
        } else if let Some(tab) = switch {
            self.open_gallery(ch, tab, 0);
        } else if let Some(page) = go {
            self.open_gallery(ch, tab, (page - 1) * SEARCH_PAGE);
        }
        if let Some(id) = jump {
            self.jump_to(ch, id);
        }
    }

    /// Pictures and videos, two to a row.
    fn gallery_tiles(&self, ui: &mut Ui, hits: &[Message], tab: Tab, actions: &mut Vec<UiAction>, jump: &mut Option<Id>) {
        const GAP: f32 = 8.0;
        let media: Vec<(&Message, Media)> = hits
            .iter()
            .flat_map(|m| {
                let files = m.attachments.iter().filter(move |a| tab.matches(a)).map(move |a| (m, Media::File(a)));
                files.chain(m.embeds.iter().filter(move |e| tab.shows(e)).map(move |e| (m, Media::Embed(e))))
            })
            .collect();
        let side = ((ui.available_width() - GAP) / 2.0).floor();
        ui.spacing_mut().item_spacing = vec2(GAP, GAP);
        for (row, pair) in media.chunks(2).enumerate() {
            ui.horizontal(|ui| {
                for (col, (m, media)) in pair.iter().enumerate() {
                    let (rect, resp) = ui.allocate_exact_size(vec2(side, side), Sense::click());
                    if !ui.is_rect_visible(rect) {
                        continue;
                    }
                    ui.painter().rect_filled(rect, 8.0, self.theme.bg_secondary);
                    let action = self.gallery_tile(ui, rect, m, media);
                    if jump_pill(ui, &self.theme, rect, ("gallery_tile", row, col)) {
                        *jump = Some(m.id);
                    } else if resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(who_and_when(m)).clicked() {
                        // (What is hidden, and players of other sites, open
                        // with their message.)
                        match action {
                            Some(list) => actions.extend(list),
                            None => *jump = Some(m.id),
                        }
                    }
                }
            });
        }
    }

    /// Paints one tile; what a click on it does, or None to go to the message.
    fn gallery_tile(&self, ui: &Ui, rect: Rect, m: &Message, media: &Media) -> Option<Vec<UiAction>> {
        let mask = self.sensitive_mask(m);
        let hidden = match media {
            Media::File(a) => self.attachment_cover(a, mask).hides() || (a.filename.starts_with("SPOILER_") && !self.spoiler_shown((a.id, 0))),
            Media::Embed(e) => {
                let i = m.embeds.iter().position(|other| std::ptr::eq(other, *e)).unwrap_or(0);
                self.embed_cover(m, i, e, mask).hides() || super::embeds::spoilered(m, e)
            }
        };
        if hidden {
            caption(ui, &self.theme, rect, tr("Spoiler"));
            return None;
        }
        let video = |ui: &Ui| {
            ui.painter().circle_filled(rect.center(), 21.0, Color32::from_black_alpha(155));
            super::embeds::play_triangle(ui.painter(), rect.center(), 20.0, Color32::WHITE);
        };
        match media {
            Media::File(a) if Tab::Videos.matches(a) => {
                let base = if a.proxy_url.is_empty() { &a.url } else { &a.proxy_url };
                let poster = format!("{base}{}format=webp&width=320", if base.contains('?') { '&' } else { '?' });
                super::paint_cover(ui, rect, &poster, 8.0.into());
                video(ui);
                Some(vec![UiAction::VideoToggle(a.url.clone()), UiAction::VideoFullscreen])
            }
            Media::File(a) => {
                let thumb = super::chat::picture_url(a, 320.0, 320.0);
                super::paint_cover(ui, rect, &super::chat_anim(ui, rect, &thumb), 8.0.into());
                Some(vec![UiAction::View(super::chat::attachment_view(a))])
            }
            Media::Embed(e) => {
                let Some(pic) = e.image.as_ref().or(e.thumbnail.as_ref()) else {
                    caption(ui, &self.theme, rect, e.title.as_deref().unwrap_or(&m.content));
                    return None;
                };
                let thumb = super::embeds::media_sized(ui, pic, 320.0, 320.0);
                super::paint_cover(ui, rect, &super::chat_anim(ui, rect, &thumb), 8.0.into());
                if e.video.is_some() {
                    video(ui);
                    return None;
                }
                let image = super::embeds::media_sized(ui, pic, 1600.0, 1000.0);
                Some(vec![UiAction::View(crate::features::MediaView { image, link: pic.url.clone(), video: None, size: None, file: None })])
            }
        }
    }
}

fn who_and_when(m: &Message) -> String {
    format!("{} · {}", m.display_name(), super::format_timestamp(&m.timestamp))
}

fn caption(ui: &Ui, t: &Theme, rect: Rect, text: &str) {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), FontId::proportional(14.0), t.text_muted, rect.width() - 24.0);
    job.wrap.max_rows = 4;
    job.halign = Align::Center;
    let galley = ui.fonts(|f| f.layout_job(job));
    let at = Align2::CENTER_CENTER.anchor_size(rect.center(), vec2(0.0, galley.size().y)).min;
    ui.painter().galley(at, galley, t.text_muted);
}

#[test]
fn gallery_search_is_scoped_to_one_conversation() {
    let q = Tab::Images.query(Some(Id(2)), Id(7), SEARCH_PAGE);
    assert_eq!(q.channel_id, [Id(7)]);
    assert_eq!(q.has, ["image"]);
    assert_eq!(q.offset, 25);
    assert!(Tab::Links.query(None, Id(7), 0).channel_id.is_empty());
}
