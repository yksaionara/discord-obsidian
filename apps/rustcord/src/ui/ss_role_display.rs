//! Server Settings → Roles → Edit Role → Display: Discord's Role Style and
//! Role icon sections (read from Discord web 2026-12-18).
//!
//! Role Style is three tiles, each a sample message whose author's name is
//! drawn in that style: Solid, Gradient and Holographic. The last two need
//! the server's Enhanced Role Styles perk (ENHANCED_ROLE_COLORS); without it
//! they are greyed out above an "Unlock with Boosting" prompt. While a role
//! is edited, Discord remembers each style's colours, so going to another
//! style and back brings back what was picked. Gradient swaps the colour
//! presets for twelve two-colour ones and the custom colour for a start and
//! an end colour; Holographic always has the same three colours.
//!
//! Role icon (the ROLE_ICONS perk) takes a PNG or JPEG of up to 256 KB, or
//! an emoji: a Unicode one is saved as `unicode_emoji`; for one of the
//! server's own emoji, Discord fetches its 48 px PNG from the CDN and saves
//! that as the image.

use super::*;
use crate::features::{EmojiSlot, PickedEmoji, PickerTarget};
use crate::ui::button::{Button, Look, Size};
use crate::ui::role_style::{self, RoleGradient};
use discord::model::RoleColors;
use egui::load::BytesPoll;

/// Discord's holographic colours (every holographic role has these).
const HOLOGRAPHIC: RoleColors = RoleColors { primary_color: 0xa9c9ff, secondary_color: Some(0xffbbec), tertiary_color: Some(0xffc3a0) };
/// Where the Gradient style starts: Discord's default ("blurple").
const GRADIENT: RoleColors = RoleColors { primary_color: 0x9e6bff, secondary_color: Some(0x9fc1ff), tertiary_color: None };
/// Discord's gradient presets in its order: fire, gold dust, emerald,
/// diamond, blurple, cupid, rose gold, desert, moss, platinum, plum, rose.
const GRADIENTS: [(u32, u32); 12] = [
    (0xaa3b3b, 0xff4848),
    (0xd4843d, 0xffde90),
    (0x369876, 0x71ff9e),
    (0x4cadd0, 0xb2f9ff),
    (0x9e6bff, 0x9fc1ff),
    (0xff5dd6, 0xff9cbf),
    (0x907575, 0xffcec6),
    (0x9b8666, 0xffe1b4),
    (0x749472, 0xb3e1b9),
    (0x8799ae, 0xf1f7ff),
    (0x826bc2, 0xb7a7f1),
    (0x965f7f, 0xffaadc),
];
/// The largest icon file Discord takes (its `maxFileSizeBytes`).
const MAX_ICON_BYTES: u64 = 256_000;
/// The files Discord's "Browse Files" offers.
const ICON_EXTS: [&str; 3] = ["jpg", "jpeg", "png"];
/// Discord's GUILD_BOOSTING_PINK: the gem of a perk the server has.
const BOOSTING_PINK: Color32 = Color32::from_rgb(0xff, 0x73, 0xfa);
/// The sample message's author picture (a default avatar).
const SAMPLE_AVATAR: &str = "https://cdn.discordapp.com/embed/avatars/0.png";
const TILE_W: f32 = 142.0;
const TILE_H: f32 = 96.0;
const TILE_GAP: f32 = 8.0;

/// Discord's role styles.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum RoleStyle {
    Solid,
    Gradient,
    Holographic,
}

impl RoleStyle {
    /// The tiles in Discord's order: each style with the colours its sample
    /// name shows, and its label.
    const TILES: [(RoleStyle, RoleColors, &'static str); 3] =
        [(RoleStyle::Solid, RoleColors::solid(DEFAULT_ROLE_COLOR), "Solid"), (RoleStyle::Gradient, GRADIENT, "Gradient"), (RoleStyle::Holographic, HOLOGRAPHIC, "Holographic")];

    /// The style a role's colours are in. Without the perk Discord treats
    /// every role as Solid.
    pub(super) fn of(colors: Option<RoleColors>, enhanced: bool) -> Self {
        match colors {
            Some(c) if enhanced && c.tertiary_color.is_some() => Self::Holographic,
            Some(c) if enhanced && c.secondary_color.is_some() => Self::Gradient,
            _ => Self::Solid,
        }
    }
}

/// Each style's last colours while a role is edited (Discord's
/// `styleColors`), indexed by `RoleStyle as usize`.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) struct StyleMemory([RoleColors; 3]);

impl StyleMemory {
    /// What Discord starts with: every style's defaults, and the role's own
    /// colours for the style it is in.
    pub(super) fn of(d: &RoleDraft, enhanced: bool) -> Self {
        let mut m = [RoleColors::solid(DEFAULT_ROLE_COLOR), GRADIENT, HOLOGRAPHIC];
        // (A role cached before Discord sent `colors` has only its `color`.)
        m[RoleStyle::of(d.colors, enhanced) as usize] = d.colors.unwrap_or(RoleColors::solid(d.color));
        Self(m)
    }
}

/// A tile clicked: the style's remembered colours.
pub(super) fn pick_style(d: &mut RoleDraft, memory: &StyleMemory, style: RoleStyle) {
    let c = memory.0[style as usize];
    d.color = c.primary_color;
    d.colors = Some(c);
}

/// A solid colour picked. Discord saves its grey default as no colour (0).
pub(super) fn pick_solid(d: &mut RoleDraft, memory: &mut StyleMemory, color: u32) {
    let color = if color == DEFAULT_ROLE_COLOR { 0 } else { color };
    let c = RoleColors::solid(color);
    memory.0[RoleStyle::Solid as usize] = c;
    d.color = color;
    d.colors = Some(c);
}

/// A gradient picked, from `start` to `end`.
pub(super) fn pick_gradient(d: &mut RoleDraft, memory: &mut StyleMemory, start: u32, end: u32) {
    let c = RoleColors { primary_color: start, secondary_color: Some(end), tertiary_color: None };
    memory.0[RoleStyle::Gradient as usize] = c;
    d.color = start;
    d.colors = Some(c);
}

/// A role's icon image in the editor.
#[derive(Clone, PartialEq)]
pub(super) enum RoleIcon {
    None,
    /// The one it has: its hash on Discord's CDN.
    Saved(String),
    /// A new one: the `data:` URI Discord is sent, and the picture's bytes
    /// for the preview (under `uri`).
    New {
        data_uri: Arc<str>,
        bytes: Arc<[u8]>,
        uri: String,
    },
}

/// What the server's Boost perks allow here.
#[derive(Clone, Copy, Default)]
pub(super) struct Perks {
    /// Gradient and Holographic (ENHANCED_ROLE_COLORS).
    pub(super) styles: bool,
    /// Role icons (ROLE_ICONS).
    pub(super) icons: bool,
}

impl Perks {
    pub(super) fn of(g: &discord::model::Guild) -> Self {
        Self { styles: g.has_feature("ENHANCED_ROLE_COLORS"), icons: g.has_feature("ROLE_ICONS") }
    }
}

/// What Save Changes sends for a role: the fields changed since the editor
/// opened (a colour with its style colours, an icon with its emoji). A field
/// sent back as it was then would undo what someone else changed meanwhile,
/// such as a permission taken away.
pub(super) fn save_body(orig: &RoleDraft, d: &RoleDraft) -> Value {
    let (now, before) = (fields(d), fields(orig));
    let groups: [&[&str]; 7] = [&["name"], &["description"], &["permissions"], &["color", "colors"], &["hoist"], &["mentionable"], &["icon", "unicode_emoji"]];
    let mut b = Map::new();
    for group in groups {
        if group.iter().any(|k| now.get(*k) != before.get(*k)) {
            for k in group {
                if let Some(v) = now.get(*k) {
                    b.insert((*k).to_string(), v.clone());
                }
            }
        }
    }
    Value::Object(b)
}

/// A role's fields as Discord's `updateRole` sends them: `colors` when the
/// role has them, and the icon image only when it is new (a `data:` URI) or
/// removed (null).
fn fields(d: &RoleDraft) -> Value {
    let mut b = Map::new();
    b.insert("name".into(), json!(d.name.trim()));
    if let Some(text) = &d.description {
        b.insert("description".into(), json!(text));
    }
    b.insert("permissions".into(), json!(d.perms.to_string()));
    b.insert("color".into(), json!(d.color));
    if let Some(c) = d.colors {
        b.insert("colors".into(), json!(c));
    }
    b.insert("hoist".into(), json!(d.hoist));
    b.insert("mentionable".into(), json!(d.mentionable));
    match &d.icon {
        RoleIcon::None => {
            b.insert("icon".into(), Value::Null);
        }
        RoleIcon::New { data_uri, .. } => {
            b.insert("icon".into(), json!(&**data_uri));
        }
        RoleIcon::Saved(_) => {}
    }
    b.insert("unicode_emoji".into(), json!(d.unicode_emoji));
    Value::Object(b)
}

// ---- Role Style ----------------------------------------------------------------

/// Role Style: the three tiles and, without the perk, Discord's prompt.
pub(super) fn style_section(ui: &mut Ui, t: &Theme, d: &mut RoleDraft, memory: &StyleMemory, perks: Perks, acts: &mut Vec<Act>) {
    section(ui, t, "ROLE STYLE");
    let current = RoleStyle::of(d.colors, perks.styles);
    let mut picked = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = TILE_GAP;
        for (style, colors, label) in RoleStyle::TILES {
            let locked = !perks.styles && style != RoleStyle::Solid;
            if style_tile(ui, t, colors, label, style == current, locked).clicked() && style != current {
                picked = Some(style);
            }
        }
    });
    if let Some(style) = picked {
        pick_style(d, memory, style);
    }
    if !perks.styles {
        ui.add_space(12.0);
        upsell(ui, t, acts);
    }
}

/// One tile: a sample message ("Wumpus: rocks are really old") cut off at the
/// tile's edge, whose name is in `colors` and glows, as Discord's tiles do.
fn style_tile(ui: &mut Ui, t: &Theme, colors: RoleColors, label: &str, selected: bool, locked: bool) -> Response {
    let (r, resp) = ui.allocate_exact_size(vec2(TILE_W, TILE_H), if locked { Sense::hover() } else { Sense::click() });
    if !ui.is_rect_visible(r) {
        return resp;
    }
    let fade = if locked { 0.3 } else { 1.0 };
    let mut p = ui.painter_at(r);
    p.multiply_opacity(fade);
    p.rect_filled(r, 8.0, t.bg_secondary_alt);
    if selected {
        p.rect_filled(r, 8.0, overlay(0.06));
    }
    let msg = Rect::from_min_size(r.min + vec2(2.0, 2.0), vec2(TILE_W - 4.0, 64.0));
    p.rect_filled(msg, Rounding { nw: 6.0, ne: 6.0, sw: 0.0, se: 0.0 }, t.bg_tertiary);
    // Discord's cozy message: the avatar 16 px in, the text 72 px in.
    let avatar = Rect::from_min_size(msg.min + vec2(20.0, 10.0), vec2(40.0, 40.0));
    egui::Image::new(SAMPLE_AVATAR).rounding(20.0).tint(Color32::WHITE.gamma_multiply(fade)).paint_at(ui, avatar);
    let mp = p.with_clip_rect(msg);
    let name_at = msg.min + vec2(76.0, 11.0);
    let name = mp.layout_no_wrap(tr("Wumpus").to_string(), medium(16.0), Color32::WHITE);
    match RoleGradient::new(colors, t.light) {
        Some(g) => role_style::paint(&mp, name_at, &name, g, true, resp.hovered() && !locked),
        None => mp.galley(name_at, name, rgb(crate::ui::custom_color(colors.primary_color))),
    }
    mp.text(msg.min + vec2(76.0, 33.0), Align2::LEFT_TOP, tr("rocks are really old"), FontId::proportional(16.0), t.text_normal);
    // The message fades out over its last 40 px.
    let edge = Rect::from_min_max(pos2(msg.right() - 40.0, msg.top()), msg.max);
    crate::ui::gradient::rounded_rect(&mp, edge, 0.0, 90.0, &[(0.0, Color32::TRANSPARENT), (1.0, t.bg_tertiary)]);
    let caption = Rect::from_min_max(pos2(r.left() + 2.0, msg.bottom()), r.max - vec2(2.0, 2.0));
    if !selected {
        p.rect_filled(caption, Rounding { nw: 0.0, ne: 0.0, sw: 6.0, se: 6.0 }, t.surface_high);
    }
    let ink = if selected { t.interactive_active } else { t.text_muted };
    p.text(caption.center(), Align2::CENTER_CENTER, tr(label), medium(14.0), ink);
    if selected {
        p.rect_stroke(r.shrink(1.0), 7.0, Stroke::new(2.0_f32, t.accent));
    }
    if locked {
        resp
    } else {
        resp.on_hover_cursor(CursorIcon::PointingHand)
    }
}

/// Without the perk: "Make certain roles magical" (the word in holographic
/// colours, always moving) and "Unlock with Boosting".
fn upsell(ui: &mut Ui, t: &Theme, acts: &mut Vec<Act>) {
    let (r, _) = ui.allocate_exact_size(vec2(3.0 * TILE_W + 2.0 * TILE_GAP, 60.0), Sense::hover());
    if !ui.is_rect_visible(r) {
        return;
    }
    ui.painter().rect_filled(r, 8.0, overlay(0.04));
    ui.painter().rect_stroke(r, 8.0, Stroke::new(1.0_f32, t.border_subtle));
    let button = Button::new(Look::OverlayPrimary, "Unlock with Boosting").icon(icon::BOOST).size(Size::Sm);
    let w = button.measure(ui);
    let b = Rect::from_min_size(pos2(r.right() - 12.0 - w, r.center().y - Size::Sm.height() / 2.0), vec2(w, Size::Sm.height()));
    let text = Rect::from_min_max(r.min + vec2(12.0, 12.0), pos2(b.left() - 14.0, r.bottom() - 12.0));
    let p = ui.painter_at(text);
    let template = tr("Make certain roles {magical}");
    let (before, after) = template.split_once("{magical}").unwrap_or((template, ""));
    let (font, holographic) = (bold_font(14.0), RoleGradient::new(HOLOGRAPHIC, t.light));
    let mut x = text.left();
    for (i, part) in [before, tr("magical"), after].into_iter().enumerate() {
        let galley = p.layout_no_wrap(part.to_string(), font.clone(), t.header_primary);
        let width = galley.size().x;
        match (i, holographic) {
            (1, Some(g)) => role_style::paint(&p, pos2(x, text.top()), &galley, g, true, true),
            _ => p.galley(pos2(x, text.top()), galley, t.header_primary),
        }
        x += width;
    }
    p.text(pos2(text.left(), text.top() + 20.0), Align2::LEFT_TOP, tr("Unlock new role styles with Boosting."), medium(12.0), t.text_normal);
    if button.show_at(ui, t, b, egui::Id::new("ss_role_styles_unlock")).clicked() {
        acts.push(Act::Boosts);
    }
}

// ---- Role colour (Gradient) ------------------------------------------------------

/// Role colour for the Gradient style: Discord's gradient swatch with a
/// start and an end colour button, and the twelve presets.
pub(super) fn gradient_colors(ui: &mut Ui, t: &Theme, d: &mut RoleDraft, memory: &mut StyleMemory) {
    section(ui, t, "ROLE COLOR");
    help(ui, t, "Members use the colour of the highest role they have on the roles list.");
    ui.add_space(12.0);
    let start = d.color;
    let end = d.colors.and_then(|c| c.secondary_color).unwrap_or(DEFAULT_ROLE_COLOR);
    let mut picked = None;
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        let (r, _) = ui.allocate_exact_size(vec2(154.0, 50.0), Sense::hover());
        crate::ui::gradient::rounded_rect(ui.painter(), r, 4.0, 90.0, &[(0.0, rgb(start)), (1.0, rgb(end))]);
        let at = |x: f32| Rect::from_center_size(pos2(x, r.center().y), vec2(34.0, 34.0));
        if let Some(c) = dropper(ui, at(r.left() + 25.0), start, "ss_role_gradient_start", "Custom Gradient Start Color") {
            picked = Some((c, end));
        }
        if let Some(c) = dropper(ui, at(r.right() - 25.0), end, "ss_role_gradient_end", "Custom Gradient End Color") {
            picked = Some((start, c));
        }
        ui.add_space(6.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 10.0);
            for row in GRADIENTS.chunks(6) {
                ui.horizontal(|ui| {
                    for &(a, b) in row {
                        if gradient_swatch(ui, a, b, (start, end) == (a, b)).clicked() {
                            picked = Some((a, b));
                        }
                    }
                });
            }
        });
    });
    if let Some((a, b)) = picked {
        pick_gradient(d, memory, a, b);
    }
}

/// One of the gradient swatch's colour buttons (Discord's eyedropper
/// circle): a click opens a colour picker below it. Returns a new colour.
fn dropper(ui: &mut Ui, r: Rect, color: u32, id: &str, tip: &str) -> Option<u32> {
    let id = egui::Id::new(id);
    let resp = ui.interact(r, id, Sense::click()).on_hover_cursor(CursorIcon::PointingHand).on_hover_text(tr(tip));
    let c = rgb(color);
    // A dark ring and dropper on a light colour, else white ones.
    let ink = if is_light(c) { Color32::BLACK } else { Color32::WHITE };
    ui.painter().circle_filled(r.center(), 17.0, ink);
    ui.painter().circle_filled(r.center(), 16.0, c);
    crate::ui::boosts::paint_icon(ui, "eyedropper", r.center() - vec2(7.0, 7.0), 14.0, ink);
    let popup = id.with("popup");
    if resp.clicked() {
        ui.memory_mut(|m| m.toggle_popup(popup));
    }
    egui::popup_below_widget(ui, popup, &resp, egui::PopupCloseBehavior::CloseOnClickOutside, |ui| {
        let mut picked = c;
        egui::color_picker::color_picker_color32(ui, &mut picked, egui::color_picker::Alpha::Opaque).then(|| packed(picked))
    })
    .flatten()
}

/// A gradient preset: its two colours top to bottom, checked when picked.
fn gradient_swatch(ui: &mut Ui, a: u32, b: u32, selected: bool) -> Response {
    let (r, resp) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::click());
    if ui.is_rect_visible(r) {
        crate::ui::gradient::rounded_rect(ui.painter(), r, 4.0, 180.0, &[(0.0, rgb(a)), (1.0, rgb(b))]);
        if selected {
            paint_check(ui, r, a);
        }
    }
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

fn is_light(c: Color32) -> bool {
    0.299 * c.r() as f32 + 0.587 * c.g() as f32 + 0.114 * c.b() as f32 > 160.0
}

fn packed(c: Color32) -> u32 {
    (c.r() as u32) << 16 | (c.g() as u32) << 8 | c.b() as u32
}

// ---- Role icon -------------------------------------------------------------------

/// Role icon: the perk's badge, the preview, "Choose Image" and "Remove Icon".
pub(super) fn icon_section(ui: &mut Ui, t: &Theme, d: &mut RoleDraft, perks: Perks, modal: &mut Option<Modal>, acts: &mut Vec<Act>) {
    poll_emoji_icon(ui.ctx(), d, acts);
    ui.horizontal(|ui| {
        ui.label(bold(tr("ROLE ICON")).size(12.0).color(t.header_secondary));
        ui.add_space(4.0);
        if perk_badge(ui, t, perks.icons).clicked() {
            acts.push(Act::Boosts);
        }
    });
    ui.add_space(8.0);
    help(
        ui,
        t,
        "Upload an image under 256 KB or pick a custom emoji from this server. We recommend at least 64x64 pixels. Members will see the icon for their highest role if they have multiple roles.",
    );
    ui.add_space(16.0);
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 80.0), Sense::hover());
    let preview = Rect::from_min_size(row.min, vec2(80.0, 80.0));
    ui.painter().rect_filled(preview, 8.0, t.bg_secondary);
    let shown = paint_role_icon(ui, d, Rect::from_center_size(preview.center(), vec2(32.0, 32.0)));
    if !shown {
        crate::ui::boosts::paint_icon(ui, "image-plus", preview.center() - vec2(12.0, 12.0), 24.0, t.interactive_normal);
    }
    let choose = Button::new(Look::Primary, "Choose Image");
    let w = choose.measure(ui);
    let at = |x: f32, w: f32| Rect::from_min_size(pos2(x, row.center().y - Size::Md.height() / 2.0), vec2(w, Size::Md.height()));
    if choose.show_at(ui, t, at(preview.right() + 16.0, w), egui::Id::new("ss_role_icon_choose")).clicked() {
        if perks.icons {
            *modal = Some(Modal::RoleIcon(IconForm::default()));
        } else {
            acts.push(Act::Boosts);
        }
    }
    if shown {
        let remove = Button::new(Look::CriticalSecondary, "Remove Icon");
        let rw = remove.measure(ui);
        if remove.show_at(ui, t, at(preview.right() + 16.0 + w + 8.0, rw), egui::Id::new("ss_role_icon_remove")).clicked() {
            d.icon = RoleIcon::None;
            d.unicode_emoji = None;
            forget_emoji_icon(ui.ctx());
        }
    }
}

/// Discord's badge beside "Role icon": a pink gem and "Unlocked", or the
/// level that unlocks icons (a click opens the Boosts page).
fn perk_badge(ui: &mut Ui, t: &Theme, unlocked: bool) -> Response {
    let label = tr(if unlocked { "Unlocked" } else { "LVL 2" });
    let galley = ui.painter().layout_no_wrap(label.to_string(), medium(14.0), t.text_normal);
    let sense = if unlocked { Sense::hover() } else { Sense::click() };
    let (r, resp) = ui.allocate_exact_size(vec2(20.0 + galley.size().x, 20.0), sense);
    let gem = if unlocked { BOOSTING_PINK } else { t.text_normal };
    ui.painter().text(pos2(r.left() + 8.0, r.center().y), Align2::CENTER_CENTER, icon::BOOST, icon_font(16.0), gem);
    ui.painter().galley(pos2(r.left() + 20.0, r.center().y - galley.size().y / 2.0), galley, t.text_normal);
    let resp = resp.on_hover_text(tr(if unlocked { "Included in Boosting" } else { "Click to learn more" }));
    if unlocked {
        resp
    } else {
        resp.on_hover_cursor(CursorIcon::PointingHand)
    }
}

/// Paint the role's icon in `r`: its image, else its emoji (Discord's
/// order). False when it has neither.
fn paint_role_icon(ui: &Ui, d: &RoleDraft, r: Rect) -> bool {
    match (&d.icon, &d.unicode_emoji) {
        (RoleIcon::New { uri, bytes, .. }, _) => egui::Image::from_bytes(uri.clone(), bytes.clone()).paint_at(ui, r),
        (RoleIcon::Saved(hash), _) => egui::Image::new(discord::model::role_icon_url(d.id, hash)).paint_at(ui, r),
        (RoleIcon::None, Some(e)) => egui::Image::new(crate::emoji::twemoji_url(e)).paint_at(ui, r),
        (RoleIcon::None, None) => return false,
    }
    true
}

/// The icon dialog's state.
#[derive(Clone, Default)]
pub(super) struct IconForm {
    /// On the Emoji tab (else Upload Image).
    emoji: bool,
    /// The last file picked was over 256 KB.
    too_big: bool,
}

/// Where a custom emoji picked as the icon waits for its picture:
/// (role, CDN URL).
fn emoji_fetch_id() -> egui::Id {
    egui::Id::new("ss_role_icon_emoji")
}

/// A server emoji still loading as the icon is dropped: another icon was
/// chosen meanwhile.
fn forget_emoji_icon(ctx: &egui::Context) {
    ctx.data_mut(|m| m.remove::<(Id, String)>(emoji_fetch_id()));
}

/// An emoji picked on the dialog's Emoji tab.
pub(super) fn take_icon_emoji(ctx: &egui::Context, st: &mut Ss, pick: PickedEmoji) {
    let Some(e) = st.role.as_mut() else { return };
    match pick {
        PickedEmoji::Unicode(u) => {
            forget_emoji_icon(ctx);
            e.cur.icon = RoleIcon::None;
            e.cur.unicode_emoji = Some(crate::emoji::qualified(&u).into_owned());
        }
        PickedEmoji::Custom { id, .. } => {
            let url = discord::model::emoji_url(id, false, 48);
            ctx.data_mut(|m| m.insert_temp(emoji_fetch_id(), (e.cur.id, url)));
        }
    }
    if matches!(st.modal, Some(Modal::RoleIcon(_))) {
        st.modal = None;
    }
}

/// A server emoji picked as the icon: once its PNG has loaded it becomes
/// the new image (only while that role is the one shown).
fn poll_emoji_icon(ctx: &egui::Context, d: &mut RoleDraft, acts: &mut Vec<Act>) {
    let Some((role, url)) = ctx.data(|m| m.get_temp::<(Id, String)>(emoji_fetch_id())) else {
        return;
    };
    let done = role != d.id
        || match ctx.try_load_bytes(&url) {
            Ok(BytesPoll::Ready { bytes, .. }) => {
                d.icon = new_icon("image/png", Arc::from(bytes.as_ref()));
                d.unicode_emoji = None;
                true
            }
            Ok(BytesPoll::Pending { .. }) => {
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
                false
            }
            Err(_) => {
                acts.push(Act::Note("Couldn't load that emoji."));
                true
            }
        };
    if done {
        ctx.data_mut(|m| m.remove::<(Id, String)>(emoji_fetch_id()));
    }
}

/// A new icon image from a file's bytes.
fn new_icon(mime: &str, bytes: Arc<[u8]>) -> RoleIcon {
    let ext = if mime == "image/png" { "png" } else { "jpg" };
    RoleIcon::New { data_uri: format!("data:{mime};base64,{}", base64(&bytes)).into(), uri: format!("bytes://ss-role-icon-{}.{ext}", next_seq()), bytes }
}

/// Why a file can't be the icon.
enum IconError {
    TooBig,
    Unreadable(String),
}

/// A PNG or JPEG of up to 256 KB, sent as it is (Discord doesn't shrink
/// bigger ones: it says the file is too big).
fn read_icon(path: &std::path::Path) -> Result<RoleIcon, IconError> {
    let unreadable = |e: std::io::Error| IconError::Unreadable(trf("Couldn't read the file: {e}", &[("e", &e)]));
    if std::fs::metadata(path).map_err(unreadable)?.len() > MAX_ICON_BYTES {
        return Err(IconError::TooBig);
    }
    let bytes = std::fs::read(path).map_err(unreadable)?;
    match sniff_mime(&bytes) {
        Some(mime @ ("image/png" | "image/jpeg")) => Ok(new_icon(mime, bytes.into())),
        _ => Err(IconError::Unreadable(tr("Choose a PNG or JPG to upload").to_string())),
    }
}

impl RustCord {
    /// The icon dialog's "Browse Files".
    pub(super) fn ss_pick_role_icon(&mut self, st: &mut Ss) {
        let Some(path) = crate::file_dialog::new().set_title(tr("Upload Image")).add_filter(tr("Images"), &ICON_EXTS).pick_file() else {
            return;
        };
        match read_icon(&path) {
            Ok(icon) => {
                forget_emoji_icon(&self.ctx);
                if let Some(e) = st.role.as_mut() {
                    e.cur.icon = icon;
                    e.cur.unicode_emoji = None;
                }
                st.modal = None;
            }
            Err(IconError::TooBig) => {
                if let Some(Modal::RoleIcon(f)) = st.modal.as_mut() {
                    f.too_big = true;
                }
            }
            Err(IconError::Unreadable(why)) => self.toast(why, true),
        }
    }

    /// Discord's role icon dialog: an Upload Image tab and an Emoji tab
    /// (the emoji picker, showing this server's emoji and Unicode ones).
    pub(super) fn ss_role_icon_modal(&self, ctx: &egui::Context, t: &Theme, st: &mut Ss, acts: &mut Vec<Act>) {
        let channel = self.ss_guild(st.target).and_then(|g| self.store.first_text_channel(Some(g)));
        let screen = ctx.screen_rect();
        let mut close = false;
        egui::Area::new(egui::Id::new("ss_modal_dim")).order(Order::Tooltip).fixed_pos(screen.min).show(ctx, |ui| {
            let (r, resp) = ui.allocate_exact_size(screen.size(), Sense::click());
            ui.painter().rect_filled(r, 0.0, Color32::from_black_alpha(170));
            // A click that only closed the emoji picker leaves the dialog open.
            let picker_shut = ctx.data(|d| d.get_temp::<u64>(super::super::popups::dismissed_id())) == Some(ctx.cumulative_pass_nr());
            close |= resp.clicked() && !picker_shut;
        });
        let Some(Modal::RoleIcon(form)) = st.modal.as_mut() else {
            return;
        };
        egui::Area::new(egui::Id::new("ss_modal")).order(Order::Tooltip).anchor(Align2::CENTER_CENTER, Vec2::ZERO).show(ctx, |ui| {
            ui.ctx().move_to_top(ui.layer_id());
            Frame::none().fill(t.bg_secondary).rounding(12.0).stroke(Stroke::new(1.0_f32, t.border_subtle)).shadow(POPOUT_SHADOW).inner_margin(Margin::same(16.0)).show(ui, |ui| {
                ui.set_width(424.0 - 32.0);
                ui.spacing_mut().item_spacing.y = 0.0;
                let open_picker = |acts: &mut Vec<Act>, at: egui::Pos2| {
                    if let Some(c) = channel {
                        let target = PickerTarget::Settings { channel: c, slot: EmojiSlot::RoleIcon };
                        acts.push(Act::Run(Box::new(move |app: &mut RustCord| app.open_emoji_picker(target, at))));
                    }
                };
                if let Some(i) = tabs(ui, t, &["Upload Image", "Emoji"], form.emoji as usize) {
                    form.emoji = i == 1;
                    form.too_big = false;
                    if form.emoji {
                        open_picker(acts, ui.cursor().min);
                    }
                }
                ui.add_space(24.0);
                ui.vertical_centered(|ui| {
                    if form.emoji {
                        // The picker opens over the dialog; this opens it again.
                        let (r, resp) = ui.allocate_exact_size(vec2(64.0, 64.0), Sense::click());
                        let color = if resp.hovered() { t.interactive_hover } else { t.interactive_normal };
                        ui.painter().text(r.center(), Align2::CENTER_CENTER, icon::EMOJI, icon_font(40.0), color);
                        if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                            open_picker(acts, r.left_top());
                        }
                    } else {
                        let (r, _) = ui.allocate_exact_size(vec2(80.0, 80.0), Sense::hover());
                        ui.painter().circle_filled(r.center(), 40.0, overlay(0.08));
                        crate::ui::boosts::paint_icon(ui, "image-plus", r.center() - vec2(12.0, 12.0), 24.0, t.interactive_normal);
                        ui.add_space(16.0);
                        ui.label(RichText::new(tr("Choose a PNG or JPG to upload")).size(16.0).color(t.header_primary));
                        ui.add_space(16.0);
                        if btn(ui, t, Btn::Primary, "Browse Files", true).clicked() {
                            acts.push(Act::PickRoleIcon);
                        }
                        if form.too_big {
                            ui.add_space(8.0);
                            ui.label(RichText::new(tr("Oh no! File is too big. Please select a .png or .jpg 256 KB or smaller.")).size(14.0).color(t.danger));
                        }
                    }
                });
                ui.add_space(16.0);
            });
        });
        if close {
            st.modal = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(v: Value) -> RoleDraft {
        RoleDraft::from_value(&v)
    }

    #[test]
    fn styles_follow_the_colours_where_the_perk_is() {
        let gradient = Some(GRADIENT);
        assert_eq!(RoleStyle::of(gradient, true), RoleStyle::Gradient);
        assert_eq!(RoleStyle::of(Some(HOLOGRAPHIC), true), RoleStyle::Holographic);
        assert_eq!(RoleStyle::of(Some(RoleColors::solid(0xff0000)), true), RoleStyle::Solid);
        assert_eq!(RoleStyle::of(None, true), RoleStyle::Solid);
        // Without Enhanced Role Styles everything is Solid.
        assert_eq!(RoleStyle::of(gradient, false), RoleStyle::Solid);
    }

    #[test]
    fn drafts_read_colours_icons_and_emoji() {
        let d = draft(json!({
            "id": "5", "name": "Mods", "color": 16711680, "permissions": "8", "description": null,
            "colors": { "primary_color": 16711680, "secondary_color": 255, "tertiary_color": null },
            "icon": "abc", "unicode_emoji": null,
        }));
        assert_eq!(d.colors, Some(RoleColors { primary_color: 0xff0000, secondary_color: Some(0xff), tertiary_color: None }));
        assert!(d.icon == RoleIcon::Saved("abc".into()));
        assert_eq!((d.unicode_emoji, d.description), (None, None));
        let old = draft(json!({ "id": "5", "name": "Mods", "color": 3, "unicode_emoji": "" }));
        assert_eq!(old.colors, None);
        assert!(old.icon == RoleIcon::None);
        assert_eq!(old.unicode_emoji, None);
    }

    #[test]
    fn each_style_keeps_its_colours_while_editing() {
        let mut d = draft(json!({ "id": "5", "color": 0xaa3b3b, "colors": { "primary_color": 0xaa3b3b, "secondary_color": 0xff4848 } }));
        let mut memory = StyleMemory::of(&d, true);
        // Solid starts at Discord's grey, Holographic at its own colours.
        pick_style(&mut d, &memory, RoleStyle::Solid);
        assert_eq!((d.color, d.colors), (DEFAULT_ROLE_COLOR, Some(RoleColors::solid(DEFAULT_ROLE_COLOR))));
        pick_solid(&mut d, &mut memory, 0x3498db);
        pick_style(&mut d, &memory, RoleStyle::Holographic);
        assert_eq!((d.color, d.colors), (0xa9c9ff, Some(HOLOGRAPHIC)));
        // Back to Gradient: the role's gradient; back to Solid: the blue.
        pick_style(&mut d, &memory, RoleStyle::Gradient);
        assert_eq!(d.colors.and_then(|c| c.secondary_color), Some(0xff4848));
        pick_gradient(&mut d, &mut memory, 0x9e6bff, 0x9fc1ff);
        pick_style(&mut d, &memory, RoleStyle::Solid);
        assert_eq!(d.color, 0x3498db);
        pick_style(&mut d, &memory, RoleStyle::Gradient);
        assert_eq!((d.color, d.colors), (0x9e6bff, Some(GRADIENT)));
    }

    #[test]
    fn the_default_grey_is_saved_as_no_colour() {
        let mut d = draft(json!({ "id": "5", "color": 0x3498db }));
        let mut memory = StyleMemory::of(&d, false);
        pick_solid(&mut d, &mut memory, DEFAULT_ROLE_COLOR);
        assert_eq!((d.color, d.colors), (0, Some(RoleColors::solid(0))));
    }

    #[test]
    fn saving_sends_only_what_changed() {
        let orig = draft(json!({
            "id": "5", "name": "Mods", "color": 0xaa3b3b, "permissions": "8", "hoist": true,
            "colors": { "primary_color": 0xaa3b3b, "secondary_color": 0xff4848, "tertiary_color": null }, "icon": "abc",
        }));
        let mut d = draft(json!({
            "id": "5", "name": "Mods", "color": 0xaa3b3b, "permissions": "8", "hoist": true,
            "colors": { "primary_color": 0xaa3b3b, "secondary_color": 0xff4848, "tertiary_color": null }, "icon": "abc",
        }));
        assert_eq!(save_body(&orig, &d), json!({}));
        // A new style: the colour and the style colours, not the permissions.
        let mut memory = StyleMemory::of(&d, true);
        pick_style(&mut d, &memory, RoleStyle::Solid);
        pick_solid(&mut d, &mut memory, 0x3498db);
        assert_eq!(save_body(&orig, &d), json!({ "color": 0x3498db, "colors": { "primary_color": 0x3498db, "secondary_color": null, "tertiary_color": null } }));
        // An emoji in place of the icon: both.
        d = draft(json!({ "id": "5", "name": "Mods", "color": 0xaa3b3b, "permissions": "8", "hoist": true, "icon": "abc" }));
        let orig = d.clone();
        d.icon = RoleIcon::None;
        d.unicode_emoji = Some("\u{1F980}".into());
        assert_eq!(save_body(&orig, &d), json!({ "icon": null, "unicode_emoji": "\u{1F980}" }));
    }

    #[test]
    fn saving_sends_what_discord_sends() {
        let mut d = draft(json!({
            "id": "5", "name": " Mods ", "color": 0xaa3b3b, "permissions": "8", "hoist": true, "mentionable": false,
            "colors": { "primary_color": 0xaa3b3b, "secondary_color": 0xff4848, "tertiary_color": null }, "icon": "abc",
        }));
        // The icon it has isn't sent; no emoji is null.
        assert_eq!(
            fields(&d),
            json!({
                "name": "Mods", "permissions": "8", "color": 0xaa3b3b, "hoist": true, "mentionable": false,
                "colors": { "primary_color": 0xaa3b3b, "secondary_color": 0xff4848, "tertiary_color": null },
                "unicode_emoji": null,
            })
        );
        // An emoji: no image.
        d.icon = RoleIcon::None;
        d.unicode_emoji = Some("\u{1F980}".into());
        d.description = Some("The mods".into());
        let b = fields(&d);
        assert_eq!((&b["icon"], &b["unicode_emoji"], &b["description"]), (&Value::Null, &json!("\u{1F980}"), &json!("The mods")));
        // A new image goes as its data URI; a role without `colors` sends none.
        d.icon = new_icon("image/png", Arc::from(&b"\x89PNG"[..]));
        d.colors = None;
        let b = fields(&d);
        assert_eq!(b["icon"], json!("data:image/png;base64,iVBORw=="));
        assert!(b.get("colors").is_none());
    }
}
