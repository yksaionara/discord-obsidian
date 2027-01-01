//! Home → Nitro Home and Shop, drawn natively from Discord's own endpoints
//! (see `discord::commerce`), and what these pages share with Quests
//! (`quests.rs`). Buying still happens on discord.com, everything else is
//! in-app.

use super::button::{Button, Size};
use super::nitro::{self, Gate};
use super::paint_avatar;
use crate::app::RustCord;
use crate::features::StorePage;
use crate::style::{bold_font, icon, icon_font, overlay, Theme};
use discord::commerce::ShopProduct;
use eframe::egui::{
    self, pos2, vec2, Align2, CentralPanel, Color32, FontId, Frame, Margin, Rect, Response, RichText, Sense, Stroke,
    TopBottomPanel, Ui,
};

pub(super) const NITRO_PINK: Color32 = Color32::from_rgb(0xff, 0x73, 0xfa);

pub(super) fn parse_time(s: &str) -> Option<chrono::DateTime<chrono::Local>> {
    chrono::DateTime::parse_from_rfc3339(s).ok().map(|d| d.with_timezone(&chrono::Local))
}

/// A rounded rect filled with a left → right gradient.
pub(super) fn hgradient_rrect(painter: &egui::Painter, rect: Rect, r: f32, left: Color32, right: Color32) {
    super::gradient::rounded_rect(painter, rect, r, 90.0, &[(0.0, left), (1.0, right)]);
}

/// The white button on Discord's Nitro and Orbs banners, painted at `rect`.
pub(super) fn button_at(ui: &mut Ui, rect: Rect, id: egui::Id, label: &str, fill: Color32, hover: Color32, fg: Color32) -> Response {
    let resp = ui.interact(rect, id, Sense::click());
    ui.painter().rect_filled(rect, 8.0, if resp.hovered() { hover } else { fill });
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, crate::i18n::tr(label), bold_font(14.0), fg);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Discord's Orb: a little faceted gem.
pub(super) fn paint_orb(ui: &Ui, center: egui::Pos2, r: f32) {
    let p = ui.painter();
    p.circle_filled(center, r, Color32::from_rgb(0x8f, 0x96, 0xff));
    p.circle_filled(center - vec2(r * 0.15, r * 0.15), r * 0.72, Color32::from_rgb(0xb7, 0xbc, 0xff));
    let s = r * 0.42;
    let star = vec![center + vec2(0.0, -s), center + vec2(s * 0.3, -s * 0.3), center + vec2(s, 0.0), center + vec2(s * 0.3, s * 0.3), center + vec2(0.0, s), center + vec2(-s * 0.3, s * 0.3), center + vec2(-s, 0.0), center + vec2(-s * 0.3, -s * 0.3)];
    p.add(egui::Shape::convex_polygon(star, Color32::WHITE, Stroke::NONE));
}

/// The 48px page header: icon, title, bottom border. `right` draws on the right.
pub(super) fn page_header(ui: &mut Ui, t: &Theme, id: &str, glyph: &str, title: &str, add: impl FnOnce(&mut Ui)) {
    TopBottomPanel::top(egui::Id::new(id))
        .exact_height(48.0)
        .frame(Frame::none().fill(t.bg_primary).inner_margin(Margin::symmetric(16.0, 0.0)))
        .show_inside(ui, |ui| {
            let full = ui.max_rect().expand2(vec2(16.0, 0.0));
            ui.painter().hline(full.x_range(), full.bottom() - 0.5, Stroke::new(1.0_f32, t.border_subtle));
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.label(RichText::new(glyph).font(icon_font(20.0)).color(t.text_muted));
                ui.label(RichText::new(crate::i18n::tr(title)).font(bold_font(16.0)).color(t.header_primary));
                add(ui);
            });
        });
}

/// "◎ 320" chip (right-aligned in a header).
pub(super) fn orbs_chip(ui: &mut Ui, t: &Theme, orbs: Option<u64>) {
    let Some(n) = orbs else { return };
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| orbs_pill(ui, t, n));
}

pub(super) fn loading_or_error<T>(ui: &mut Ui, t: &Theme, state: &Option<Result<T, String>>, what: &str) -> bool {
    match state {
        None => {
            ui.add_space(16.0);
            super::chat_placeholder::text_rows(ui, 1, t.text_normal, 6);
            true
        }
        Some(Err(e)) => {
            ui.add_space(80.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new(crate::i18n::trf("Couldn't load {what}.", &[("what", &crate::i18n::tr(what))])).font(bold_font(16.0)).color(t.header_primary));
                ui.add_space(4.0);
                ui.label(RichText::new(e).size(13.0).color(t.text_muted));
            });
            true
        }
        Some(Ok(_)) => false,
    }
}

enum StoreAction {
    Open(String),
    Page(StorePage),
    Retry(StorePage),
}

impl RustCord {
    fn apply_store_action(&mut self, action: Option<StoreAction>) {
        match action {
            Some(StoreAction::Open(url)) => self.ctx.open_url(egui::OpenUrl::new_tab(url)),
            Some(StoreAction::Page(p)) => self.open_store_page(p),
            Some(StoreAction::Retry(StorePage::Nitro)) => self.retry_nitro(),
            Some(StoreAction::Retry(p)) => {
                match p {
                    StorePage::Shop => self.shop = None,
                    StorePage::Quests | StorePage::Nitro => {}
                }
                self.open_store_page(p);
            }
            None => {}
        }
    }

    pub(crate) fn has_nitro(&self) -> bool {
        self.store.me.as_ref().and_then(|u| u.premium_type).is_some_and(|p| p > 0)
            || matches!(&self.nitro, Some(Ok(subs)) if subs.iter().any(|s| s.kind == 1 && s.status == 1))
    }

    // ---- Shop -----------------------------------------------------------------

    /// The Shop as Discord's: its bar (Featured, Browse, Orbs Shop, the
    /// current collection; Search the Shop; your Orbs) over a centred column
    /// of cards, four to a row at most. Featured: each collection's banner, a
    /// row of it and "Shop All …"; Browse: everything, with Discord's Item
    /// Type and Orbs Eligible filters; Orbs Shop: what Orbs buy. (Discord's
    /// Game Shops and Game Servers aren't here.)
    pub fn shop_ui(&mut self, ui: &mut Ui) {
        let t = self.theme.clone();
        let mut action = None;
        let view_id = egui::Id::new("shop_view");
        let mut view: ShopView = ui.data(|d| d.get_temp(view_id)).unwrap_or_default();
        let event = match &self.shop {
            Some(Ok(s)) => s.categories.first().map(|c| c.name.clone()),
            _ => None,
        };
        let orbs = self.orbs;
        page_header(ui, &t, "shop_header", icon::SHOP, "Shop", |ui| {
            ui.add_space(12.0);
            let tabs = [(0u8, crate::i18n::tr("Featured")), (1, crate::i18n::tr("Browse")), (2, crate::i18n::tr("Orbs Shop"))];
            let current = event.as_deref().map(|e| (3u8, e));
            for (tab, label) in tabs.into_iter().chain(current) {
                let on = view.search.trim().is_empty() && view.tab == tab;
                let g = ui.painter().layout_no_wrap(label.to_string(), crate::style::medium(15.0), Color32::PLACEHOLDER);
                let (r, resp) = ui.allocate_exact_size(vec2(g.size().x + 8.0, 48.0), Sense::click());
                let fg = if on || resp.hovered() { t.header_primary } else { t.interactive_normal };
                ui.painter().galley(pos2(r.left() + 4.0, r.center().y - g.size().y / 2.0), g, fg);
                if on {
                    ui.painter().rect_filled(Rect::from_min_max(pos2(r.left(), r.bottom() - 2.0), r.right_bottom()), 1.0, t.header_primary);
                }
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    (view.tab, view.collection) = (tab, 0);
                    view.search.clear();
                }
                ui.add_space(16.0);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(n) = orbs {
                    orbs_pill(ui, &t, n);
                }
                ui.add_space(8.0);
                let (field, _) = ui.allocate_exact_size(vec2(256.0, 32.0), Sense::hover());
                ui.painter().rect(field, 8.0, t.input_bg, Stroke::new(1.0_f32, t.border_subtle));
                ui.painter().text(pos2(field.left() + 16.0, field.center().y), Align2::CENTER_CENTER, icon::SEARCH, icon_font(14.0), t.interactive_normal);
                let edit = egui::TextEdit::singleline(&mut view.search)
                    .frame(false)
                    .margin(Margin::symmetric(0.0, 0.0))
                    .hint_text(RichText::new(crate::i18n::tr("Search the Shop")).color(t.text_muted))
                    .font(FontId::proportional(14.0))
                    .text_color(t.text_normal)
                    .vertical_align(egui::Align::Center);
                ui.put(Rect::from_min_max(pos2(field.left() + 32.0, field.top() + 1.0), pos2(field.right() - 8.0, field.bottom() - 1.0)), edit);
            });
        });

        let me = self.store.me.clone().unwrap_or_default();
        let nitro = self.has_nitro();
        // Discord's column: four 252 px cards and their gaps, centred.
        let side = ((ui.available_width() - 1080.0) / 2.0).max(24.0);
        CentralPanel::default().frame(Frame::none().fill(t.bg_primary).inner_margin(Margin::symmetric(side, 0.0))).show_inside(ui, |ui| {
            if loading_or_error(ui, &t, &self.shop, "the Shop") {
                if matches!(self.shop, Some(Err(_))) && Button::secondary("Try again").size(Size::Sm).show(ui, &t).clicked() {
                    action = Some(StoreAction::Retry(StorePage::Shop));
                }
                return;
            }
            let Some(Ok(shop)) = &self.shop else { return };
            // Every product once (collections share some), for the pages that list them all.
            let everything = || {
                let mut seen = std::collections::HashSet::new();
                shop.categories.iter().flat_map(|c| c.products.iter()).filter(move |p| seen.insert(p.sku_id))
            };
            let query = view.search.trim().to_lowercase();
            crate::ui::scroll::vertical().id_salt(("shop_page", view.tab, view.collection)).auto_shrink([false, false]).show(ui, |ui| {
                ui.add_space(24.0);
                let w = ui.available_width();
                if !query.is_empty() {
                    shop_heading(ui, &t, &crate::i18n::trf("Search results for \"{query}\"", &[("query", &view.search.trim())]));
                    let found: Vec<&ShopProduct> = everything().filter(|p| p.name.to_lowercase().contains(&query)).collect();
                    if found.is_empty() {
                        let none = crate::i18n::trf("No results for “{query}”", &[("query", &view.search.trim())]);
                        ui.label(RichText::new(none).size(15.0).color(t.text_muted));
                    }
                    action = product_grid(ui, &t, &found, w, &me, nitro).or(action.take());
                    return;
                }
                match view.tab {
                    // Featured: each collection's banner, a row of it, and Shop All.
                    0 => {
                        for (ci, cat) in shop.categories.iter().enumerate() {
                            if collection_banner(ui, &t, cat, w) {
                                (view.tab, view.collection) = (3, ci);
                            }
                            ui.add_space(24.0);
                            let (row, _) = ui.allocate_exact_size(vec2(w, 40.0), Sense::hover());
                            let label = crate::i18n::trf("Shop All {name}", &[("name", &cat.name)]);
                            let g = ui.painter().layout_no_wrap(label, crate::style::medium(14.0), t.header_primary);
                            let b = Rect::from_min_size(pos2(row.right() - g.size().x - 32.0, row.top()), vec2(g.size().x + 32.0, 40.0));
                            ui.painter().with_clip_rect(Rect::from_min_max(row.min, pos2(b.left() - 16.0, row.bottom()))).text(pos2(row.left(), row.center().y), Align2::LEFT_CENTER, &cat.name, bold_font(20.0), t.header_primary);
                            let br = ui.interact(b, egui::Id::new(("shop_all", ci)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
                            ui.painter().rect_filled(b, 8.0, if br.hovered() { overlay(0.16) } else { overlay(0.1) });
                            ui.painter().galley(pos2(b.left() + 16.0, b.center().y - g.size().y / 2.0), g, t.header_primary);
                            if br.clicked() {
                                (view.tab, view.collection) = (3, ci);
                            }
                            ui.add_space(16.0);
                            let (cols, _) = shop_cols(w);
                            let first: Vec<&ShopProduct> = cat.products.iter().take(cols).collect();
                            action = product_grid(ui, &t, &first, w, &me, nitro).or(action.take());
                            ui.add_space(32.0);
                        }
                        ui.vertical_centered(|ui| {
                            ui.label(RichText::new(crate::i18n::tr("There's so much more")).font(bold_font(16.0)).color(t.header_primary));
                            ui.add_space(16.0);
                            let (b, _) = ui.allocate_exact_size(vec2(320.0, 40.0), Sense::hover());
                            if Button::primary("Shop All").show_at(ui, &t, b, egui::Id::new("shop_all_browse")).clicked() {
                                view.tab = 1;
                            }
                        });
                    }
                    // Browse: everything, with Discord's Item Type and Orbs Eligible filters on the right.
                    1 => {
                        let filters_w = 220.0;
                        let grid_w = (w - filters_w - 24.0).max(200.0);
                        let any_kind = view.kinds.iter().any(|k| *k);
                        let shown: Vec<&ShopProduct> = everything()
                            .filter(|p| !any_kind || ITEM_TYPES.iter().zip(view.kinds).any(|((k, _), on)| on && p.kind == *k))
                            .filter(|p| !view.orbs_only || orb_price(p).is_some())
                            .collect();
                        ui.horizontal_top(|ui| {
                            ui.vertical(|ui| {
                                ui.set_width(grid_w);
                                action = product_grid(ui, &t, &shown, grid_w, &me, nitro).or(action.take());
                            });
                            ui.add_space(24.0);
                            ui.vertical(|ui| {
                                ui.set_width(filters_w);
                                ui.label(RichText::new(crate::i18n::tr("Item Type")).font(bold_font(15.0)).color(t.header_primary));
                                ui.add_space(6.0);
                                for (i, (_, label)) in ITEM_TYPES.iter().enumerate() {
                                    ui.checkbox(&mut view.kinds[i], RichText::new(crate::i18n::tr(label)).size(15.0).color(t.text_normal));
                                }
                                ui.add_space(14.0);
                                ui.label(RichText::new(crate::i18n::tr("Show Only")).font(bold_font(15.0)).color(t.header_primary));
                                ui.add_space(6.0);
                                ui.checkbox(&mut view.orbs_only, RichText::new(crate::i18n::tr("Orbs Eligible")).size(15.0).color(t.text_normal));
                            });
                        });
                    }
                    // Orbs Shop: Discord's "Introducing Discord Orbs", and what Orbs buy.
                    2 => {
                        let (hero, _) = ui.allocate_exact_size(vec2(w, 260.0), Sense::hover());
                        let text_w = (hero.width() - 200.0).max(120.0);
                        let clip = ui.painter().with_clip_rect(Rect::from_min_size(hero.min, vec2(text_w, hero.height())));
                        clip.text(pos2(hero.left(), hero.top() + 70.0), Align2::LEFT_CENTER, crate::i18n::tr("Introducing Discord Orbs"), bold_font(36.0), t.header_primary);
                        clip.text(pos2(hero.left(), hero.top() + 114.0), Align2::LEFT_CENTER, crate::i18n::tr("Reward Your Play. Earn through Quests. Spend in the Shop."), FontId::proportional(16.0), t.text_normal);
                        let b = Rect::from_min_size(pos2(hero.left(), hero.top() + 150.0), vec2(160.0, 40.0));
                        if Button::primary("Go to Quest Home").show_at(ui, &t, b, egui::Id::new("shop_quest_home")).clicked() {
                            action = Some(StoreAction::Page(StorePage::Quests));
                        }
                        // (Days of Nitro aren't among the Shop's collections, which is all
                        // RustCord is given: Discord's own Orbs page has them.)
                        let b = Rect::from_min_size(pos2(b.right() + 8.0, b.top()), vec2(160.0, 40.0));
                        let nitro_page = Button::secondary("Nitro for Orbs").show_at(ui, &t, b, egui::Id::new("shop_orbs_nitro"));
                        if nitro_page.on_hover_text(crate::i18n::tr("Discord sells days of Nitro for Orbs on its own page. It opens in your browser.")).clicked() {
                            action = Some(StoreAction::Open("https://discord.com/shop?tab=orbs".into()));
                        }
                        paint_orb(ui, pos2(hero.right() - 110.0, hero.center().y), 86.0);
                        let for_orbs: Vec<&ShopProduct> = everything().filter(|p| orb_price(p).is_some()).collect();
                        if for_orbs.is_empty() {
                            ui.label(RichText::new(crate::i18n::tr("Nothing in the Shop takes Orbs right now.")).size(15.0).color(t.text_muted));
                        }
                        action = product_grid(ui, &t, &for_orbs, w, &me, nitro).or(action.take());
                    }
                    // A collection: "Shop All / name", its banner, all of it.
                    _ => {
                        let Some(cat) = shop.categories.get(view.collection) else { return };
                        ui.horizontal(|ui| {
                            if ui.link(RichText::new(crate::i18n::tr("Shop All")).size(15.0).color(t.text_muted)).clicked() {
                                view.tab = 1;
                            }
                            ui.label(RichText::new(format!("/  {}", cat.name)).size(15.0).color(t.header_primary));
                        });
                        ui.add_space(12.0);
                        collection_banner(ui, &t, cat, w);
                        ui.add_space(24.0);
                        let list: Vec<&ShopProduct> = cat.products.iter().collect();
                        action = product_grid(ui, &t, &list, w, &me, nitro).or(action.take());
                    }
                }
                ui.add_space(32.0);
            });
        });
        ui.data_mut(|d| d.insert_temp(view_id, view));
        self.apply_store_action(action);
    }

    // ---- Nitro Home -------------------------------------------------------------

    /// Home → Nitro Home, decided as Discord decides it (`ui::nitro`):
    /// Streamer Mode or paused purchases get their panel; Nitro subscribers
    /// get their home (`ui::nitro_subscriber`); everyone else gets the
    /// marketing page once what it's drawn from is in.
    pub fn nitro_ui(&mut self, ui: &mut Ui) {
        match (self.nitro_gate(true), self.has_tier2()) {
            (Gate::Ready, false) => self.nitro_marketing_ui(ui),
            (gate @ (Gate::StreamerMode | Gate::Paused), _) => self.nitro_gate_ui(ui, &gate),
            // (Its own wait: your profile and the Nitro program's rewards.)
            (_, true) => {
                if !self.nitro_subscriber_ui(ui) {
                    self.nitro_gate_ui(ui, &Gate::Loading);
                }
            }
            (gate, false) => self.nitro_gate_ui(ui, &gate),
        }
    }

    /// The NITRO bar over what stands before the page.
    fn nitro_gate_ui(&mut self, ui: &mut Ui, gate: &Gate) {
        let t = self.theme.clone();
        let page = ui.max_rect();
        ui.painter().rect_filled(page, 0.0, t.bg_primary);
        let action = nitro_bar(ui, &t);
        let rest = Rect::from_min_max(pos2(page.left(), page.top() + 48.0), page.max);
        if let Some(a) = nitro::gate_panel(ui, &t, rest, gate) {
            self.apply_gate_act(a);
        }
        self.apply_store_action(action);
    }
}

/// The 48 px bar: Discord's NITRO wordmark, and Gift Nitro.
fn nitro_bar(ui: &mut Ui, t: &Theme) -> Option<StoreAction> {
    let page = ui.max_rect();
    let (bar, _) = ui.allocate_exact_size(vec2(page.width(), 48.0), Sense::hover());
    ui.painter().hline(bar.x_range(), bar.bottom() - 0.5, Stroke::new(1.0_f32, t.border_subtle));
    ui.painter().text(pos2(bar.left() + 28.0, bar.center().y), Align2::CENTER_CENTER, icon::NITRO, icon_font(20.0), t.header_primary);
    ui.painter().text(pos2(bar.left() + 44.0, bar.center().y), Align2::LEFT_CENTER, "NITRO", ginto_black(16.0), t.header_primary);
    let gift = Rect::from_min_size(pos2(bar.right() - 16.0 - 120.0, bar.center().y - 16.0), vec2(120.0, 32.0));
    let clicked = gift_button(ui, t, gift, "nitro_gift_top").on_hover_text(crate::i18n::tr("Opens on discord.com")).clicked();
    clicked.then(|| StoreAction::Open("https://discord.com/nitro".into()))
}

/// Discord's display face for Nitro's headings: Ginto Nord Black Italic.
fn ginto_black(size: f32) -> FontId {
    FontId::new(size, egui::FontFamily::Name(crate::style::GINTO_BLACK_ITALIC.into()))
}

/// Gift Nitro's button: the gift and the words.
fn gift_button(ui: &mut Ui, t: &Theme, r: Rect, id: &str) -> egui::Response {
    let resp = ui.interact(r, egui::Id::new(id), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
    ui.painter().rect_filled(r, 8.0, if resp.hovered() { overlay(0.18) } else { overlay(0.12) });
    let g = ui.painter().layout_no_wrap(crate::i18n::tr("Gift Nitro").to_string(), crate::style::medium(14.0), t.header_primary);
    let x = r.center().x - (g.size().x + 20.0) / 2.0;
    ui.painter().text(pos2(x + 7.0, r.center().y), Align2::CENTER_CENTER, icon::GIFT, icon_font(14.0), t.header_primary);
    ui.painter().galley(pos2(x + 20.0, r.center().y - g.size().y / 2.0), g, t.header_primary);
    resp
}

/// Where the Shop is: its tab (0 Featured, 1 Browse, 2 Orbs Shop, 3 a
/// collection), the search, and Browse's filters (Item Type, as Discord
/// orders them, and Orbs Eligible).
#[derive(Clone, Default)]
struct ShopView {
    tab: u8,
    collection: usize,
    search: String,
    kinds: [bool; 5],
    orbs_only: bool,
}

/// A product's price in Orbs, if Orbs buy it.
fn orb_price(p: &ShopProduct) -> Option<&discord::commerce::Money> {
    p.prices.values().flat_map(|pr| pr.country_prices.prices.iter()).find(|m| m.currency == "discord_orb")
}

/// Browse's Item Type filter: the product kinds, as Discord orders them.
const ITEM_TYPES: [(u32, &str); 5] = [(0, "Avatar Decorations"), (2, "Nameplates"), (1, "Profile Effects"), (3, "Profile Frames"), (1000, "Bundles")];

/// Cards per row and their width: Discord's four at most, 24 px apart.
fn shop_cols(w: f32) -> (usize, f32) {
    let cols = (((w + 24.0) / (220.0 + 24.0)).floor() as usize).clamp(1, 4);
    (cols, ((w - 24.0 * (cols as f32 - 1.0)) / cols as f32).floor())
}

fn shop_heading(ui: &mut Ui, t: &Theme, text: &str) {
    ui.label(RichText::new(text).font(bold_font(20.0)).color(t.header_primary));
    ui.add_space(16.0);
}

/// The products as Discord's cards, a row at a time.
fn product_grid(ui: &mut Ui, t: &Theme, list: &[&ShopProduct], w: f32, me: &discord::model::User, nitro: bool) -> Option<StoreAction> {
    let (cols, card_w) = shop_cols(w);
    let mut out = None;
    for row in list.chunks(cols) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 24.0;
            for p in row {
                if let Some(a) = product_card(ui, t, p, card_w, me, nitro) {
                    out = Some(a);
                }
            }
        });
        ui.add_space(24.0);
    }
    out
}

/// A collection's banner with its logo; true when clicked.
fn collection_banner(ui: &mut Ui, t: &Theme, cat: &discord::commerce::ShopCategory, w: f32) -> bool {
    let banner_h = (w * 0.27).clamp(150.0, 300.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(w, banner_h), Sense::click());
    if ui.is_rect_visible(rect) {
        ui.painter().rect_filled(rect, 16.0, t.bg_secondary);
        if let Some(url) = cat.hero_banner_url.as_deref().or(cat.catalog_banner_url.as_deref()) {
            super::paint_cover(ui, rect, url, egui::Rounding::same(16.0));
        }
        if let Some(logo) = &cat.hero_logo_url {
            let lr = Rect::from_center_size(pos2(rect.left() + rect.width() * 0.25, rect.center().y), vec2(rect.width() * 0.36, banner_h * 0.6));
            egui::Image::new(logo.as_str()).maintain_aspect_ratio(true).fit_to_exact_size(lr.size()).paint_at(ui, lr);
        }
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// "◎ 320": your Orbs, as Discord's pill.
fn orbs_pill(ui: &mut Ui, t: &Theme, n: u64) {
    let g = ui.painter().layout_no_wrap(n.to_string(), bold_font(14.0), t.header_primary);
    let (r, resp) = ui.allocate_exact_size(vec2(g.size().x + 42.0, 30.0), Sense::hover());
    ui.painter().rect(r, 8.0, overlay(0.08), Stroke::new(1.0_f32, overlay(0.2)));
    paint_orb(ui, pos2(r.left() + 17.0, r.center().y), 8.0);
    ui.painter().galley(pos2(r.left() + 31.0, r.center().y - g.size().y / 2.0), g, t.header_primary);
    resp.on_hover_text(crate::i18n::tr("Your Orbs"));
}

/// What a shop item of `kind` with the picture `url` looks like on `who`: a
/// decoration on their avatar, a nameplate behind their name.
pub(super) fn item_art(ui: &Ui, art: Rect, kind: u8, url: &str, who: &discord::model::User) {
    match kind {
        0 => {
            let s = art.width().min(art.height()) * 0.78;
            let av = Rect::from_center_size(art.center(), vec2(s, s));
            paint_avatar(ui, av, Some(who.avatar_or_default(128)), who.display_name());
            egui::Image::new(url).paint_at(ui, av.expand(s * 0.1));
        }
        2 => {
            let row = Rect::from_center_size(art.center(), vec2(art.width(), 44.0));
            egui::Image::new(url).rounding(6.0).paint_at(ui, row);
            let av = Rect::from_center_size(pos2(row.left() + 24.0, row.center().y), vec2(28.0, 28.0));
            paint_avatar(ui, av, Some(who.avatar_or_default(64)), who.display_name());
            ui.painter().with_clip_rect(row.shrink(6.0)).text(pos2(av.right() + 8.0, row.center().y), Align2::LEFT_CENTER, crate::streamer::name(who), bold_font(14.0), Color32::WHITE);
        }
        _ => egui::Image::new(url).rounding(8.0).maintain_aspect_ratio(true).fit_to_exact_size(art.size()).paint_at(ui, art),
    }
}

/// One product as Discord's square card: the item on your avatar or name,
/// its name and price at the foot ("Buy for …" on hover), "ORBS EXCLUSIVE"
/// when only Orbs buy it. A click opens it on discord.com.
fn product_card(ui: &mut Ui, t: &Theme, p: &ShopProduct, w: f32, me: &discord::model::User, nitro: bool) -> Option<StoreAction> {
    let (rect, resp) = ui.allocate_exact_size(vec2(w, w), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if !ui.is_rect_visible(rect) {
        return None;
    }
    let hovered = resp.hovered();
    ui.painter().rect(rect, 8.0, if hovered { t.bg_secondary_alt } else { t.bg_secondary }, Stroke::new(1.0_f32, if hovered { overlay(0.24) } else { overlay(0.1) }));
    let art = Rect::from_min_max(rect.min + vec2(12.0, 12.0), pos2(rect.right() - 12.0, rect.bottom() - 72.0));
    match p.preview() {
        Some((kind, url)) => item_art(ui, art, kind, &url, me),
        None => {
            ui.painter().text(art.center(), Align2::CENTER_CENTER, icon::SHOP, icon_font(28.0), t.interactive_muted);
        }
    }
    let orbs = orb_price(p);
    let money = if nitro { p.nitro_price().or(p.regular_price()) } else { p.regular_price() }.filter(|m| m.currency != "discord_orb");
    if orbs.is_some() && money.is_none() {
        let g = ui.painter().layout_no_wrap(crate::i18n::tr("Orbs Exclusive").to_uppercase(), bold_font(11.0), t.bg_primary);
        let pill = Rect::from_min_size(rect.min + vec2(12.0, 12.0), g.size() + vec2(28.0, 6.0));
        ui.painter().rect_filled(pill, 10.0, t.header_primary);
        paint_orb(ui, pos2(pill.left() + 10.0, pill.center().y), 5.0);
        ui.painter().galley(pill.min + vec2(21.0, 3.0), g, t.bg_primary);
    }
    let x = rect.left() + 12.0;
    let clip = ui.painter().with_clip_rect(rect.shrink(4.0));
    // Price: Orbs with the orb, else money (the member price with the Nitro mark).
    let price_text = match (money, orbs) {
        (Some(m), _) => m.display(),
        (None, Some(o)) => o.amount.to_string(),
        _ => String::new(),
    };
    if hovered && money.is_some() {
        clip.text(pos2(x, rect.bottom() - 64.0), Align2::LEFT_CENTER, &p.name, bold_font(16.0), t.header_primary);
        let b = Rect::from_min_max(pos2(x, rect.bottom() - 48.0), pos2(rect.right() - 12.0, rect.bottom() - 12.0));
        ui.painter().rect_filled(b, 8.0, t.accent);
        clip.text(b.center(), Align2::CENTER_CENTER, crate::i18n::trf("Buy for {price}", &[("price", &price_text)]), crate::style::medium(15.0), Color32::WHITE);
    } else {
        clip.text(pos2(x, rect.bottom() - 50.0), Align2::LEFT_CENTER, &p.name, bold_font(16.0), t.header_primary);
        let y = rect.bottom() - 25.0;
        let tx = match (money, orbs) {
            (None, Some(_)) => {
                paint_orb(ui, pos2(x + 8.0, y), 7.0);
                x + 20.0
            }
            (Some(_), _) if nitro && p.nitro_price().is_some() => {
                clip.text(pos2(x, y), Align2::LEFT_CENTER, icon::NITRO, icon_font(15.0), t.header_primary);
                x + 20.0
            }
            _ => x,
        };
        clip.text(pos2(tx, y), Align2::LEFT_CENTER, &price_text, bold_font(15.0), t.header_primary);
    }
    let tip = p.summary.trim();
    let resp = if tip.is_empty() { resp } else { resp.on_hover_text(tip) };
    resp.clicked().then(|| StoreAction::Open(format!("https://discord.com/shop#itemSkuId={}", p.sku_id)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shop_lays_out_four_and_finds_orb_prices() {
        assert_eq!(shop_cols(1080.0), (4, 252.0));
        assert_eq!(shop_cols(500.0).0, 2);
        let p: ShopProduct = serde_json::from_value(serde_json::json!({ "prices": { "0": { "country_prices": { "prices": [{ "amount": 4100, "currency": "discord_orb", "exponent": 0 }] } } } })).unwrap();
        assert_eq!(orb_price(&p).map(|m| m.amount), Some(4100));
        assert!(orb_price(&ShopProduct::default()).is_none());
    }
}
