//! Server Profile sends one complete profile on save. Server Tag owns the
//! badge and tag fields, which have a separate rate limit.

use super::*;
use crate::i18n::{tr, trf};
use crate::style::rgb;
use crate::ui::game_mentions;
use discord::model::GuildProfile;

/// Discord's limits.
pub(super) const MAX_TRAITS: usize = 5;
pub(super) const MAX_GAMES: usize = 20;
const TRAIT_MAX: usize = 24;
pub(super) const DESCRIPTION_MAX: usize = 300;
/// The card beside the form, and the narrowest form it is shown beside.
const CARD_W: f32 = 300.0;
const FORM_MIN: f32 = 380.0;
const GAP: f32 = 8.0;

/// The banner presets: the colour Discord saves (the swatch's top) and the
/// swatch's bottom (as Discord's swatches fade lighter downwards).
const BANNERS: [(Option<&str>, u32); 10] = [
    (None, 0xfefefd),
    (Some("#ff1c90"), 0xff8de5),
    (Some("#e81d1e"), 0xff8569),
    (Some("#e86e1d"), 0xffc370),
    (Some("#e8c02f"), 0xfffe88),
    (Some("#71368a"), 0xc382dc),
    (Some("#029FFC"), 0x91f2ff),
    (Some("#4fe2ca"), 0xaefdfc),
    (Some("#406601"), 0x90b554),
    (Some("#272727"), 0x6d6d6d),
];

/// A trait: a word or two about the server, with a Unicode emoji.
#[derive(Clone, PartialEq, Debug, Default)]
pub(super) struct TraitDraft {
    /// Keep custom emoji from legacy traits until replaced.
    emoji_id: Option<Id>,
    pub emoji: Option<String>,
    animated: Option<bool>,
    pub label: String,
}

/// What `GET /guilds/{id}/profile` says that this page edits.
#[derive(Clone, PartialEq, Debug, Default)]
pub(super) struct ProfileDraft {
    name: String,
    has_name: bool,
    description: String,
    icon_hash: Option<String>,
    visibility: Option<Value>,
    // Keep the wire spelling, including Zephyr's uppercase hex digits.
    brand: Option<String>,
    custom_banner: Option<String>,
    has_custom_banner: bool,
    pub traits: [TraitDraft; MAX_TRAITS],
    pub games: Vec<Id>,
}

impl ProfileDraft {
    pub fn from_value(v: &Value) -> Self {
        let mut traits = <[TraitDraft; MAX_TRAITS]>::default();
        for (i, t) in v["traits"].as_array().into_iter().flatten().take(MAX_TRAITS).enumerate() {
            let pos = t["position"].as_u64().unwrap_or(i as u64);
            let Some(slot) = traits.get_mut(pos as usize) else { continue };
            *slot = TraitDraft {
                emoji_id: vid(t, "emoji_id"),
                emoji: t["emoji_name"].as_str().filter(|s| !s.is_empty() && s.len() <= 128).map(String::from),
                animated: t["emoji_animated"].as_bool(),
                label: vstr(t, "label").chars().take(TRAIT_MAX).collect(),
            };
        }
        Self {
            name: vstr(v, "name").chars().take(100).collect(),
            has_name: v["name"].is_string(),
            description: vstr(v, "description").chars().take(DESCRIPTION_MAX).collect(),
            icon_hash: v["icon_hash"].as_str().filter(|s| s.len() <= 128).map(String::from),
            visibility: v.get("visibility").filter(|v| v.is_number() || v.as_str().is_some_and(|s| s.len() <= 128)).cloned(),
            brand: v["brand_color_primary"].as_str().filter(|s| !s.is_empty() && s.len() <= 32).map(String::from),
            custom_banner: v["custom_banner_hash"].as_str().filter(|s| s.len() <= 128).map(String::from),
            has_custom_banner: v.get("custom_banner_hash").is_some(),
            traits,
            games: v["game_application_ids"].as_array().into_iter().flatten().filter_map(Id::from_value).take(MAX_GAMES).collect(),
        }
    }

    pub(super) fn validate(&self) -> Result<(), String> {
        if (self.has_name || !self.name.is_empty()) && !(2..=100).contains(&self.name.trim().chars().count()) {
            return Err(tr("Server names must be between 2 and 100 characters long.").into());
        }
        for (index, t) in self.traits.iter().enumerate() {
            if (t.emoji_id.is_some() || t.emoji.is_some()) && t.label.trim().is_empty() {
                let field = trf("Trait {index}", &[("index", &(index + 1))]);
                return Err(format!("{field}: {}", tr("This field is required.")));
            }
        }
        Ok(())
    }

    /// The profile serializer distinguishes an absent field from an explicit
    /// null (clear). Only fields owned by this page belong in this request.
    pub(super) fn body(&self, icon: &IconEdit) -> Value {
        let icon = match icon {
            IconEdit::Keep => self.icon_hash.as_deref(),
            IconEdit::New { data_uri } => Some(data_uri.as_ref()),
            IconEdit::Remove => None,
        };
        let traits: Vec<_> = self.traits.iter().enumerate().filter(|(_, t)| !t.label.is_empty()).map(|(i, t)| {
            let mut item = json!({ "label": t.label, "position": i });
            if let Some(id) = t.emoji_id {
                item["emoji_id"] = json!(id);
            }
            if let Some(name) = &t.emoji {
                item["emoji_name"] = json!(name);
            }
            if let Some(animated) = t.animated {
                item["emoji_animated"] = json!(animated);
            }
            item
        }).collect();
        let mut body = json!({
            "icon": icon,
            "brand_color_primary": self.brand,
            "traits": traits,
            "game_application_ids": self.games,
        });
        if self.has_name || !self.name.is_empty() {
            body["name"] = json!(self.name);
        }
        // Discord web reads a missing description as "" and always sends it.
        body["description"] = json!(self.description);
        if self.has_custom_banner {
            body["custom_banner"] = json!(self.custom_banner);
        }
        if let Some(visibility) = &self.visibility {
            body["visibility"] = visibility.clone();
        }
        body
    }

    fn select_banner(&mut self, colour: Option<&str>) {
        self.brand = colour.map(String::from);
        self.custom_banner = None;
    }

    fn toggle_game(&mut self, id: Id) {
        if let Some(i) = self.games.iter().position(|g| *g == id) {
            self.games.remove(i);
        } else if self.games.len() < MAX_GAMES {
            self.games.push(id);
        }
    }
}

/// The picker's primary names match Discord's names[0]. This reverse
/// lookup runs only on a pick, so it needs no second global lookup table.
fn trait_name(emoji: &str) -> Option<String> {
    let same = |a: &str, b: &str| a.chars().filter(|c| *c != '\u{fe0f}').eq(b.chars().filter(|c| *c != '\u{fe0f}'));
    let tone = crate::emoji_data::SKIN_TONES.iter().find_map(|(base, variants)| {
        variants.iter().position(|v| same(v, emoji)).map(|i| (*base, i + 1))
    });
    let base = tone.map_or(emoji, |(base, _)| base);
    let (_, name) = crate::emoji_data::CATEGORIES.iter().flat_map(|(_, items)| items.iter()).find(|(e, _)| same(e, base))?;
    Some(match tone {
        Some((_, n)) => format!("{name}::skin-tone-{n}"),
        None => (*name).to_owned(),
    })
}

pub(super) fn set_trait_emoji(d: &mut ProfileDraft, i: usize, emoji: &str) {
    if let (Some(t), Some(name)) = (d.traits.get_mut(i), trait_name(emoji)) {
        t.emoji = Some(name);
        t.emoji_id = None;
        t.animated = None;
    }
}

#[derive(Clone, Default)]
pub(super) struct ProfileUi {
    card: GuildProfile,
    applied: Option<ProfileDraft>,
    played: Vec<Id>,
    suggestions: Vec<Id>,
    raw: String,
    words: Option<String>,
    due: Option<std::time::Instant>,
}

impl Ss {
    pub(super) fn load_profile(&mut self, value: &Value) {
        let draft = ProfileDraft::from_value(value);
        self.profile_ui.card = GuildProfile::deserialize(value).unwrap_or_default();
        self.profile_ui.applied = None;
        // Retain enough candidates to fill two rows even after all 20
        // chosen games are filtered out. Never sort an unbounded response.
        let mut scores: Vec<_> = value["game_activity"].as_object().into_iter().flatten().take(512)
            .filter_map(|(id, a)| Some((a["activity_score"].as_f64().unwrap_or(0.0), Id(id.parse().ok()?))))
            .collect();
        scores.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        self.profile_ui.played = scores.into_iter().take(MAX_GAMES + 12).map(|(_, id)| id).collect();
        self.profile = Some(Edit::new(draft));
    }
}

impl ProfileUi {
    fn update(&mut self, g: Id, name: &str, draft: &ProfileDraft) {
        self.card.id = g;
        if self.card.name != name {
            name.clone_into(&mut self.card.name);
        }
        if self.applied.as_ref() == Some(draft) {
            return;
        }
        if self.applied.as_ref().is_none_or(|old| old.games != draft.games) {
            self.suggestions.clear();
            self.suggestions.extend(self.played.iter().copied().filter(|id| !draft.games.contains(id)).take(12));
            self.card.game_application_ids.clone_from(&draft.games);
        }
        self.card.custom_banner_hash.clone_from(&draft.custom_banner);
        self.card.description.clone_from(&draft.description);
        self.card.brand_color_primary.clone_from(&draft.brand);
        self.card.traits = draft.traits.iter().filter(|t| !t.label.trim().is_empty())
            .map(|t| discord::model::GuildTrait { emoji_id: t.emoji_id, emoji_name: t.emoji.clone(), emoji_animated: t.animated.unwrap_or(false), label: t.label.clone() })
            .collect();
        self.applied = Some(draft.clone());
    }

    // Settings waits for a pause even on the first key. Share the
    // composer's cache and outstanding requests without driving its timer.
    fn changed(&mut self, raw: &str, now: std::time::Instant) {
        if self.raw != raw {
            raw.clone_into(&mut self.raw);
            self.words = game_mentions::normalise(raw);
            self.due = self.words.as_ref().map(|_| now + game_mentions::PAUSE);
        }
    }

    pub(super) fn cancel_search(&mut self) {
        self.raw.clear();
        self.words = None;
        self.due = None;
    }

    pub(super) fn search(&mut self, raw: &str, ctx: &egui::Context, games: &mut game_mentions::GameSearch) -> Option<String> {
        let now = std::time::Instant::now();
        self.changed(raw, now);
        let due = self.due?;
        if due > now {
            ctx.request_repaint_after(due - now);
            return None;
        }
        self.due = None;
        games.ask(self.words.as_deref()?, now)
    }
}

/// A section's heading and the line under it, as Discord's page has them.
fn heading(ui: &mut Ui, t: &Theme, text: &str, sub: Option<&str>) {
    ui.label(bold(tr(text)).size(16.0).color(t.header_primary));
    if let Some(sub) = sub {
        ui.add_space(2.0);
        ui.label(RichText::new(tr(sub)).size(14.0).color(t.text_muted));
    }
    ui.add_space(10.0);
}

/// A swatch fading from `top` to `bottom`, with a ring when chosen.
fn banner_swatch(ui: &mut Ui, t: &Theme, size: Vec2, (top, bottom): (u32, u32), selected: bool) -> Response {
    let (r, resp) = ui.allocate_exact_size(size, Sense::click());
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    let mut mesh = egui::Mesh::default();
    for (y, c) in [(r.top(), rgb(top)), (r.bottom(), rgb(bottom))] {
        mesh.colored_vertex(pos2(r.left(), y), c);
        mesh.colored_vertex(pos2(r.right(), y), c);
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 2, 3);
    ui.painter().add(egui::Shape::mesh(mesh));
    if selected {
        ui.painter().rect_stroke(r.shrink(1.0), 2.0, Stroke::new(2.0_f32, t.header_primary));
        ui.painter().rect_stroke(r.shrink(3.0), 1.0, Stroke::new(1.0_f32, t.bg_primary));
    } else if resp.hovered() {
        ui.painter().rect_stroke(r.shrink(1.0), 2.0, Stroke::new(1.0_f32, overlay(0.5)));
    }
    resp
}

impl RustCord {
    /// Server → Server Profile.
    pub(super) fn ss_overview(&self, ui: &mut Ui, t: &Theme, st: &mut Ss, acts: &mut Vec<Act>, g: Id) {
        title(ui, t, "Server Profile");
        help(ui, t, "Customise how your server appears in invite links and, if enabled, in Server Discovery and Announcement Channel messages");
        ui.add_space(20.0);
        if st.guild.is_none() {
            self.ss_loaded(ui, t, &tag_guild(g), &format!("/guilds/{g}"), acts);
            return;
        }
        if st.profile.is_none() {
            self.ss_loaded(ui, t, &tag_profile(g), &format!("/guilds/{g}/profile"), acts);
            return;
        }
        let total = ui.available_width().max(1.0);
        let wide = total >= FORM_MIN + 32.0 + CARD_W;
        let form_w = if wide { total - 32.0 - CARD_W } else { total };
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(form_w);
                if let Some(profile) = &st.profile {
                    st.profile_ui.update(g, &profile.cur.name, &profile.cur);
                }
                ui.add_enabled_ui(!st.saving(), |ui| self.ss_profile_form(ui, t, st, acts, g, form_w));
            });
            if wide && st.profile.is_some() {
                ui.add_space(32.0 - ui.spacing().item_spacing.x);
                ui.vertical(|ui| {
                    ui.set_width(CARD_W);
                    self.ss_profile_card(ui, t, st, g);
                });
            }
        });
        if !wide && total >= CARD_W && st.profile.is_some() {
            ui.add_space(16.0);
            self.ss_profile_card(ui, t, st, g);
        }
    }

    fn ss_profile_form(&self, ui: &mut Ui, t: &Theme, st: &mut Ss, acts: &mut Vec<Act>, g: Id, w: f32) {
        let Ss { icon: icon_edit, profile, game_query, profile_ui, .. } = st;
        let Some(edit) = profile.as_mut() else { return };
        let p = &mut edit.cur;

        heading(ui, t, "Name", None);
        input(ui, t, egui::Id::new("ss_guild_name"), &mut p.name, "", 1, 100, w);
        divider(ui, t);

        heading(ui, t, "Icon", Some("We recommend an image of at least 512x512."));
        ui.horizontal(|ui| {
            if btn(ui, t, Btn::Primary, "Change Server Icon", true).clicked() {
                acts.push(Act::PickIcon);
            }
            let has_icon = match &*icon_edit {
                IconEdit::Keep => p.icon_hash.is_some(),
                IconEdit::New { .. } => true,
                IconEdit::Remove => false,
            };
            if has_icon && btn(ui, t, Btn::CriticalSecondary, "Remove Icon", true).clicked() {
                *icon_edit = IconEdit::Remove;
            }
        });

        divider(ui, t);

        heading(ui, t, "Banner", None);
        let sw = ((w - 4.0 * GAP) / 5.0).floor().max(8.0);
        let sh = (sw * 0.56).clamp(40.0, 64.0);
        for row in BANNERS.chunks(5) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = GAP;
                for &(colour, bottom) in row {
                    let top = colour.and_then(|c| u32::from_str_radix(c.trim_start_matches('#'), 16).ok()).unwrap_or(0xc8c3b3);
                    let selected = p.custom_banner.is_none() && match (colour, p.brand.as_deref()) {
                        (Some(x), Some(y)) => x.eq_ignore_ascii_case(y),
                        (None, None) => true,
                        _ => false,
                    };
                    if banner_swatch(ui, t, vec2(sw, sh), (top, bottom), selected).clicked() {
                        p.select_banner(colour);
                    }
                }
            });
            ui.add_space(GAP - ui.spacing().item_spacing.y);
        }
        divider(ui, t);

        heading(ui, t, "Traits", Some("Add up to 5 traits to show off your server’s interests and personality."));
        self.ss_traits(ui, t, p, acts, g, w);
        divider(ui, t);

        heading(ui, t, "Description", Some("How did your server get started? Why should people join?"));
        input(ui, t, egui::Id::new("ss_guild_description"), &mut p.description, "Tell the world a bit about this server.", 3, DESCRIPTION_MAX, w);
        divider(ui, t);

        heading(ui, t, "Games", Some("What games does your server play?"));
        self.ss_games(ui, t, p, game_query, profile_ui, g, w);
    }

    /// Five stable slots. Clearing a trait leaves later positions intact.
    fn ss_traits(&self, ui: &mut Ui, t: &Theme, p: &mut ProfileDraft, acts: &mut Vec<Act>, g: Id, w: f32) {
        let cols = ((w / 140.0).floor() as usize).clamp(1, 3);
        let cw = ((w + GAP) / cols as f32 - GAP).floor().max(90.0);
        let channel = self.store.guilds.get(&g).and_then(|gs| gs.channels.first().copied());
        for (row, traits) in p.traits.chunks_mut(cols).enumerate() {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = GAP;
                for (col, slot) in traits.iter_mut().enumerate() {
                    let i = row * cols + col;
                    let existing = !slot.label.is_empty() || slot.emoji.is_some() || slot.emoji_id.is_some();
                    Frame::none()
                        .fill(Color32::from_black_alpha(31))
                        .rounding(8.0)
                        .stroke(Stroke::new(1.0_f32, overlay(0.2)))
                        .inner_margin(Margin::symmetric(8.0, 6.0))
                        .show(ui, |ui| {
                            ui.set_width(cw - 16.0);
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                // The emoji: click for the picker.
                                let (er, eresp) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::click());
                                let eresp = eresp.on_hover_ui(|ui| { ui.label(trf("Add emoji for trait {index}", &[("index", &(i + 1))])); }).on_hover_cursor(CursorIcon::PointingHand);
                                eresp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), trf("Add emoji for trait {index}", &[("index", &(i + 1))])));
                                let emoji = super::super::popups::card_cache(ui, ("trait_image", slot.emoji_id, &slot.emoji, slot.animated));
                                match emoji.get_or_init(|| super::super::emoji_image(slot.emoji_id, slot.emoji.as_deref(), slot.animated.unwrap_or(false))) {
                                    Some(u) => super::super::paint_contained(ui, er.shrink(2.0), egui::Image::new(u.as_str())),
                                    None => {
                                        let c = if eresp.hovered() { t.interactive_hover } else { t.interactive_normal };
                                        ui.painter().text(er.center(), Align2::CENTER_CENTER, icon::EMOJI, icon_font(16.0), c);
                                    }
                                }
                                if eresp.clicked() {
                                    if let Some(channel) = channel {
                                        let at = er.left_bottom() + vec2(0.0, 4.0);
                                        let slot = crate::features::EmojiSlot::Trait(i);
                                        acts.push(Act::Run(Box::new(move |app: &mut RustCord| {
                                            app.open_emoji_picker(crate::features::PickerTarget::Settings { channel, slot }, at)
                                        })));
                                    }
                                }
                                let text_w = (ui.available_width() - if existing { 26.0 } else { 0.0 }).max(30.0);
                                ui.add(TextEdit::singleline(&mut slot.label)
                                    .id(egui::Id::new(("ss_trait", g.0, i)))
                                    .frame(false)
                                    .char_limit(TRAIT_MAX)
                                    .desired_width(text_w)
                                    .font(FontId::proportional(15.0))
                                    .text_color(t.text_normal))
                                    .on_hover_ui(|ui| { ui.label(trf("Trait {index}", &[("index", &(i + 1))])); });
                                if existing && icon_button(ui, t, icon::X_SMALL_BOLD, true).on_hover_text(tr("Remove")).clicked() {
                                    *slot = TraitDraft::default();
                                }
                            });
                        });
                }
            });
            ui.add_space(GAP - ui.spacing().item_spacing.y);
        }
    }

    /// The game search, the games chosen (click one to take it away), and
    /// the games the members play that aren't chosen (click one to add it).
    #[allow(clippy::too_many_arguments)]
    fn ss_games(&self, ui: &mut Ui, t: &Theme, p: &mut ProfileDraft, query: &mut String, cache: &ProfileUi, g: Id, w: f32) {
        // The search box, Discord's results under it while there are words.
        let r = Frame::none()
            .fill(Color32::from_black_alpha(31))
            .rounding(8.0)
            .stroke(Stroke::new(1.0_f32, overlay(0.2)))
            .inner_margin(Margin::symmetric(10.0, 8.0))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if p.games.len() >= MAX_GAMES {
                        ui.disable();
                    }
                    let edit = ui.add(
                        TextEdit::singleline(query)
                            .id(egui::Id::new(("ss_game_search", g.0)))
                            .frame(false)
                            .hint_text(tr("Search for a game..."))
                            .char_limit(100)
                            .desired_width(w - 50.0)
                            .font(FontId::proportional(15.0))
                            .text_color(t.text_normal),
                    );
                    let glyph = if query.is_empty() { icon::CHEVRON_DOWN } else { icon::X_SMALL_BOLD };
                    if icon_button(ui, t, glyph, true).clicked() {
                        if query.is_empty() {
                            edit.request_focus();
                        } else {
                            query.clear();
                        }
                    }
                    edit
                })
                .inner
            });
        if r.inner.has_focus() {
            ui.painter().rect_stroke(r.response.rect, 8.0, Stroke::new(1.0_f32, t.text_link));
        }
        if let Some(words) = cache.words.as_deref().filter(|_| ui.is_enabled() && query == &cache.raw && p.games.len() < MAX_GAMES) {
            let mut hits = self.compose.games.matches(words).peekable();
            let mut picked = None;
            egui::Area::new(egui::Id::new(("ss_game_results", g.0)))
                .order(Order::Tooltip)
                .fixed_pos(r.response.rect.left_bottom() + vec2(0.0, 4.0))
                .show(ui.ctx(), |ui| {
                    Frame::none().fill(t.bg_floating).rounding(8.0).stroke(Stroke::new(1.0_f32, t.border_subtle)).shadow(POPOUT_SHADOW).inner_margin(6.0).show(ui, |ui| {
                        ui.set_width(w - 12.0);
                        ui.spacing_mut().item_spacing.y = 0.0;
                        if hits.peek().is_none() {
                            ui.add_space(6.0);
                            let asked = cache.due.is_some() || self.api_pending.iter().any(|tag| tag.starts_with(game_mentions::TAG));
                            let text = if asked { tr("Searching…") } else { tr("No games found") };
                            ui.label(RichText::new(text).size(14.0).color(t.text_muted));
                            ui.add_space(6.0);
                        }
                        crate::ui::scroll::vertical().max_height(280.0).show(ui, |ui| {
                            for hit in hits.take(25) {
                                let chosen = p.games.contains(&hit.id);
                                let (row, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::click());
                                let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
                                if resp.hovered() {
                                    ui.painter().rect_filled(row, 6.0, overlay(0.16));
                                }
                                let ir = Rect::from_center_size(row.left_center() + vec2(20.0, 0.0), vec2(28.0, 28.0));
                                let name_w = (row.width() - 90.0).max(1.0);
                                let cached = super::super::popups::card_cache(ui, ("game_match", hit.id, &hit.icon, &hit.name, name_w.to_bits(), t.text_normal));
                                let (image, galley) = cached.get_or_init(|| (
                                    hit.icon_url(), ui.painter().layout(hit.name.clone(), medium(15.0), t.text_normal, name_w)
                                ));
                                match image {
                                    Some(u) => egui::Image::new(u.as_str()).rounding(6.0).paint_at(ui, ir),
                                    None => {
                                        ui.painter().rect_filled(ir, 6.0, overlay(0.16));
                                        ui.painter().text(ir.center(), Align2::CENTER_CENTER, icon::GAME_CONTROLLER, icon_font(14.0), t.interactive_normal);
                                    }
                                }
                                ui.painter().with_clip_rect(row).galley(pos2(ir.right() + 12.0, row.center().y - galley.size().y.min(20.0) / 2.0), galley.clone(), t.text_normal);
                                if chosen {
                                    ui.painter().text(row.right_center() - vec2(14.0, 0.0), Align2::CENTER_CENTER, icon::CHECK, icon_font(14.0), t.accent);
                                }
                                if resp.clicked() {
                                    picked = Some(hit.id);
                                }
                            }
                        });
                    });
                });
            if let Some(id) = picked {
                p.toggle_game(id);
                query.clear();
            }
        }
        ui.add_space(12.0);
        let cols = (((w + GAP) / (130.0 + GAP)).floor() as usize).clamp(1, 6);
        let tw = ((w - GAP * (cols - 1) as f32) / cols as f32).floor().max(1.0);
        let mut toggled = None;
        if self.game_grid(ui, t, &p.games, true, cols, tw, &mut toggled) {
            ui.add_space(4.0);
        }
        // "Your Members Play": what Discord saw the members play, busiest first.
        let played = &cache.suggestions[..cache.suggestions.len().min(cols * 2)];
        if !played.is_empty() && p.games.len() < MAX_GAMES {
            thin_rule(ui, t);
            ui.label(bold(tr("Your Members Play")).size(13.0).color(t.header_secondary));
            ui.add_space(8.0);
            self.game_grid(ui, t, played, false, cols, tw, &mut toggled);
        }
        if let Some(id) = toggled {
            p.toggle_game(id);
        }
        if p.games.len() >= MAX_GAMES {
            query.clear();
        }
    }

    /// Game covers in rows, each with its name; a chosen one has a check.
    /// Whether it drew any.
    #[allow(clippy::too_many_arguments)]
    fn game_grid(&self, ui: &mut Ui, t: &Theme, games: &[Id], chosen: bool, cols: usize, tw: f32, toggled: &mut Option<Id>) -> bool {
        let th = (tw * 4.0 / 3.0).round();
        for row in games.chunks(cols) {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = GAP;
                for id in row {
                    let (cell, resp) = ui.allocate_exact_size(vec2(tw, th + 26.0), Sense::click());
                    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
                    let cover = Rect::from_min_size(cell.min, vec2(tw, th));
                    let app = self.apps.get(id);
                    if app.is_none() {
                        self.apps_wanted.borrow_mut().insert(*id);
                    }
                    let learned = self.store.games.get(id);
                    ui.painter().rect_filled(cover, 6.0, overlay(0.08));
                    let key = ("profile_game", id, app.map(|a| (&a.cover_image, &a.game_cover, &a.icon)), learned.map(|(_, h)| h));
                    let cached = super::super::popups::card_cache(ui, key);
                    let art = cached.get_or_init(|| app.and_then(|a| a.cover_url()).or_else(|| {
                        learned.and_then(|(_, icon)| icon.as_ref()).map(|h| format!("https://cdn.discordapp.com/app-icons/{id}/{h}.png?size=256"))
                    }));
                    match art {
                        Some(u) => super::super::paint_cover(ui, cover, u, egui::Rounding::same(6.0)),
                        None => {
                            ui.painter().text(cover.center(), Align2::CENTER_CENTER, icon::GAME_CONTROLLER, icon_font(28.0), t.interactive_normal);
                        }
                    }
                    if resp.hovered() {
                        ui.painter().rect_filled(cover, 6.0, Color32::from_black_alpha(60));
                    }
                    if chosen {
                        let check = Rect::from_min_size(pos2(cover.right() - 24.0, cover.top() + 6.0), vec2(18.0, 18.0));
                        ui.painter().rect_filled(check, 4.0, t.accent);
                        ui.painter().text(check.center(), Align2::CENTER_CENTER, icon::CHECK, icon_font(11.0), Color32::WHITE);
                    } else if resp.hovered() {
                        ui.painter().text(cover.center(), Align2::CENTER_CENTER, icon::ADD, icon_font(22.0), Color32::WHITE);
                    }
                    let name = app.map(|a| a.name.as_str()).or(learned.map(|(n, _)| n.as_str())).unwrap_or_default();
                    let cached = super::super::popups::card_cache(ui, ("game_title", name, tw.to_bits(), t.text_normal));
                    let galley = cached.get_or_init(|| {
                        let mut job = LayoutJob::simple_singleline(name.to_owned(), medium(13.0), t.text_normal);
                        job.wrap = egui::text::TextWrapping::truncate_at_width(tw);
                        ui.painter().layout_job(job)
                    });
                    ui.painter().galley(pos2(cover.left(), cover.bottom() + 6.0), galley.clone(), t.text_normal);
                    let resp = if name.is_empty() { resp } else { resp.on_hover_text(name) };
                    if resp.clicked() {
                        *toggled = Some(*id);
                    }
                }
            });
            ui.add_space(GAP - ui.spacing().item_spacing.y);
        }
        !games.is_empty()
    }

    /// The card as it will look with the changes made here.
    fn ss_profile_card(&self, ui: &mut Ui, t: &Theme, st: &mut Ss, g: Id) {
        let Some(profile) = &st.profile else { return };
        st.profile_ui.update(g, &profile.cur.name, &profile.cur);
        let p = &st.profile_ui.card;
        let cached = super::super::popups::card_cache(ui, ("preview_icon", g, &p.icon_hash));
        let icon = match &st.icon {
            IconEdit::New { .. } => Some(egui::ImageSource::from(ICON_PREVIEW)),
            IconEdit::Remove => None,
            IconEdit::Keep => cached
                .get_or_init(|| p.icon_url())
                .as_deref()
                .map(|url| egui::ImageSource::from(super::super::anim(url))),
        };
        Frame::none().fill(t.bg_floating).rounding(12.0).stroke(Stroke::new(1.0_f32, t.border_subtle)).show(ui, |ui| {
            ui.set_width(CARD_W);
            self.guild_card(ui, t, p, CARD_W, icon, MAX_TRAITS, |_| {});
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> Value {
        json!({
            "id": "1", "name": "Arcade", "icon_hash": "old-icon", "custom_banner_hash": "banner",
            "tag": "SOL", "badge": 6, "badge_color_primary": "#0077ff", "visibility": 2,
            "description": "  Hello  ", "brand_color_primary": "#aBcDeF",
            "traits": [
                { "emoji_name": "penguin", "label": "linux", "position": 1 },
                { "emoji_id": "42", "emoji_name": "wave", "emoji_animated": false, "label": "friends", "position": 0 }
            ],
            "game_application_ids": ["356942674672091136"],
        })
    }

    fn expected() -> Value {
        json!({
            "name": "Arcade", "icon": "old-icon", "custom_banner": "banner", "visibility": 2,
            "description": "  Hello  ", "brand_color_primary": "#aBcDeF",
            "traits": [
                { "emoji_id": "42", "emoji_name": "wave", "emoji_animated": false, "label": "friends", "position": 0 },
                { "emoji_name": "penguin", "label": "linux", "position": 1 }
            ],
            "game_application_ids": ["356942674672091136"],
        })
    }

    #[test]
    fn whole_profile_preserves_original_values_and_excludes_tag_and_badge() {
        let draft = ProfileDraft::from_value(&profile());
        assert_eq!(draft.body(&IconEdit::Keep), expected());
        let mut guild = GuildDraft::from_value(&profile());
        let original = guild.clone();
        assert!(guild.body(&original).is_empty());
        guild.afk_timeout = 600;
        assert_eq!(Value::Object(guild.body(&original)), json!({"afk_timeout":600}));
    }

    #[test]
    fn name_and_icons_go_to_the_profile() {
        let mut draft = ProfileDraft::from_value(&profile());
        let mut body = expected();
        draft.name = "New name".into();
        body["name"] = json!("New name");
        assert_eq!(draft.body(&IconEdit::Keep), body);
        let data = "data:image/png;base64,YQ==";
        body["icon"] = json!(data);
        assert_eq!(draft.body(&IconEdit::New { data_uri: data.into() }), body);
        body["icon"] = Value::Null;
        assert_eq!(draft.body(&IconEdit::Remove), body);
    }

    #[test]
    fn presets_and_default_clear_a_custom_banner() {
        let mut draft = ProfileDraft::from_value(&profile());
        let mut body = expected();
        body["custom_banner"] = Value::Null;
        let colours = ["#ff1c90", "#e81d1e", "#e86e1d", "#e8c02f", "#71368a", "#029FFC", "#4fe2ca", "#406601", "#272727"];
        for ((colour, _), expected) in BANNERS.iter().skip(1).zip(colours) {
            draft.select_banner(*colour);
            body["brand_color_primary"] = json!(expected);
            assert_eq!(draft.body(&IconEdit::Keep), body);
        }
        let mut draft = ProfileDraft::from_value(&profile());
        draft.select_banner(BANNERS[0].0);
        body["brand_color_primary"] = Value::Null;
        assert_eq!(draft.body(&IconEdit::Keep), body);
    }

    #[test]
    fn missing_fields_and_explicit_nulls_are_distinct() {
        let mut draft = ProfileDraft::from_value(&json!({"name":null,"description":null,"visibility":null}));
        // Discord web reads a missing description as "" and sends it anyway.
        let mut body = json!({"icon":null,"brand_color_primary":null,"description":"","traits":[],"game_application_ids":[]});
        assert_eq!(draft.body(&IconEdit::Keep), body);
        draft = ProfileDraft::from_value(&json!({"description":"text","custom_banner_hash":null}));
        draft.description.clear();
        body["custom_banner"] = Value::Null;
        assert_eq!(draft.body(&IconEdit::Keep), body);
    }

    #[test]
    fn new_traits_keep_positions_and_use_primary_names() {
        let mut draft = ProfileDraft::from_value(&profile());
        set_trait_emoji(&mut draft, 4, "🎮");
        assert!(draft.validate().is_err());
        draft.traits[4].label = "  gaming ".into();
        assert!(draft.validate().is_ok());
        let mut body = expected();
        if let Some(traits) = body["traits"].as_array_mut() {
            traits.push(json!({"position":4,"label":"  gaming ","emoji_name":"video_game"}));
        }
        assert_eq!(draft.body(&IconEdit::Keep), body);
        set_trait_emoji(&mut draft, 0, "👍🏽");
        body["traits"][0] = json!({"position":0,"label":"friends","emoji_name":"thumbsup::skin-tone-3"});
        assert_eq!(draft.body(&IconEdit::Keep), body);
        draft.traits[1] = TraitDraft { label: "text".into(), ..Default::default() };
        body["traits"][1] = json!({"position":1,"label":"text"});
        assert_eq!(draft.body(&IconEdit::Keep), body);
    }

    #[test]
    fn named_and_legacy_emoji_render_and_round_trip() {
        let image = |name| crate::ui::emoji_image(None, Some(name), false);
        assert_eq!(trait_name("🐧").as_deref(), Some("penguin"));
        assert_eq!(image("penguin"), image("🐧"));
        assert_eq!(image("thumbsup::skin-tone-3"), image("👍🏽"));
        assert!(image("thumbsup::skin-tone-3").is_some());
        let mut value = profile();
        value["traits"][0]["emoji_name"] = json!("🐧");
        let mut body = expected();
        body["traits"][1]["emoji_name"] = json!("🐧");
        assert_eq!(ProfileDraft::from_value(&value).body(&IconEdit::Keep), body);
    }

    #[test]
    fn malformed_and_oversized_profile_fields_are_bounded() {
        let draft = ProfileDraft::from_value(&json!({
            "description": "🎮".repeat(350),
            "traits": [{"position":9999,"label":"ignored"}, {"position":2,"label":"a".repeat(50)}],
            "game_application_ids": vec!["123"; 100],
        }));
        assert_eq!(draft.traits[2].label.len(), TRAIT_MAX);
        assert_eq!(draft.description.chars().count(), DESCRIPTION_MAX);
        assert_eq!(draft.games.len(), MAX_GAMES);
    }

    #[test]
    fn preview_tracks_draft_and_reuses_unchanged_game_data() {
        let mut state = Ss::new(Target::Server(Id(1)), Page::Overview);
        let mut value = profile();
        value["game_activity"] = json!({"2":{"activity_score":0.3},"3":{"activity_score":0.7}});
        state.load_profile(&value);
        let mut draft = ProfileDraft::from_value(&value);
        let cache = &mut state.profile_ui;
        cache.update(Id(1), "Test", &draft);
        assert_eq!(cache.suggestions, [Id(3), Id(2)]);
        let label = cache.card.traits[0].label.as_ptr();
        cache.update(Id(1), "Renamed", &draft);
        assert_eq!(cache.card.name, "Renamed");
        assert_eq!(cache.card.traits[0].label.as_ptr(), label);
        draft.toggle_game(Id(3));
        cache.update(Id(1), "Renamed", &draft);
        assert_eq!(cache.suggestions, [Id(2)]);
        assert_eq!(cache.card.game_application_ids, draft.games);
    }

    #[test]
    fn game_search_waits_for_a_pause_and_cancels_on_clear() {
        let mut ui = ProfileUi::default();
        let now = std::time::Instant::now();
        let later = now + game_mentions::PAUSE / 2;
        ui.changed("a", now);
        ui.changed("ab", later);
        ui.changed("ab", later + game_mentions::PAUSE);
        assert_eq!(ui.due, Some(later + game_mentions::PAUSE));
        ui.changed("", later);
        assert!(ui.due.is_none());
        assert!(ui.words.is_none());
        let ctx = egui::Context::default();
        let mut games = game_mentions::GameSearch::default();
        assert_eq!(ui.search("test", &ctx, &mut games), None);
        ui.due = Some(now);
        assert_eq!(ui.search("test", &ctx, &mut games).as_deref(), Some("test"));
        assert_eq!(ui.search("test", &ctx, &mut games), None);
        ui.cancel_search();
        assert_eq!(ui.search("test", &ctx, &mut games), None);
        ui.due = Some(now);
        assert_eq!(ui.search("test", &ctx, &mut games), None);
    }

    #[test]
    fn saves_keep_the_profile_dirty_until_its_own_response() {
        let mut state = Ss::new(Target::Server(Id(1)), Page::Overview);
        state.load_profile(&profile());
        if let Some(edit) = state.profile.as_mut() {
            edit.cur.description = "Changed".into();
        }
        state.pending.push(("guild".into(), Pending::SaveGuild(Some(json!({"description":"Changed"})))));
        assert!(state.saving());
        assert!(!state.can_leave(1.0));
        state.pending.clear();
        assert!(state.dirty());
        state.pending.push(("profile".into(), Pending::SaveProfile));
        assert!(state.saving());
        state.pending.clear();
        assert!(state.dirty());
        state.load_profile(&json!({"description":"Changed"}));
        assert!(!state.dirty());
        assert!(state.can_leave(2.0));
    }

    #[test]
    fn at_most_five_traits_and_twenty_games() {
        let mut d = ProfileDraft::default();
        for i in 0..7 {
            set_trait_emoji(&mut d, i, "⭐");
        }
        assert_eq!(d.traits.len(), MAX_TRAITS);
        for i in 0..30 {
            d.toggle_game(Id(i + 1));
        }
        assert_eq!(d.games.len(), MAX_GAMES);
        d.toggle_game(Id(1));
        assert_eq!(d.games.len(), MAX_GAMES - 1);
    }
}
