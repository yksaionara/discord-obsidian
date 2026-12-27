//! Gift cards under messages, the gift window and claiming, as Discord's web
//! app draws and does them (read 2026-12-25).
//!
//! The card: the gift's box (or its store picture), a title, who gives what,
//! Accept / Open Gift / Claimed, and how many copies or hours are left. Wide
//! enough, it lies down with the picture on the right; else it's a 240 px
//! tile. A gift that doesn't exist (any more) says so instead.
//!
//! The window asks before claiming, then says what you got or why not.

use super::button::{Alert, Button, Size};
use super::chat::UiAction;
use super::invite_card::{text, wall_ms};
use crate::app::{RustCord, SettingsTab};
use crate::backend::{Command, Refusal};
use crate::gifts::{Claimer, Gift, Seen, State, Step, Window, CUSTOM_GIFT, UNKNOWN_GIFT_CODE};
use crate::i18n::{tr, trf};
use crate::style::{bold_font, overlay, Theme};
use discord::model::{Id, Message};
use eframe::egui::{self, pos2, vec2, Color32, FontId, Galley, Rect, Rounding, Sense, Stroke, Ui};
use std::sync::Arc;
use std::time::Instant;

/// The card lying down, and the narrowest chat it fits in.
const WIDE: egui::Vec2 = vec2(660.0, 173.0);
/// The upright tile.
const TILE: egui::Vec2 = vec2(240.0, 300.0);
const PAD: f32 = 4.0;
const TEXT_PAD: f32 = 12.0;
/// The picture's width beside the text, and its height above it.
const MEDIA_W: f32 = 305.0;
const MEDIA_H: f32 = 128.0;
const BUTTON_H: f32 = 32.0;

/// Discord's gift box (a Lottie animation, 900 × 700): waiting, and opened.
const BOX: &str = "https://cdn.discordapp.com/assets/content/c1363a4c21c7694c37c11fd80a6b2a78caa1632059dbbadb88c08e1fc5501fbc.lottiejson";
const OPEN_BOX: &str = "https://cdn.discordapp.com/assets/content/13050a4f904230e1617429a7f6f42ab959e81a99c099d4542eb43af9beb612d2.lottiejson";
const BOX_ASPECT: f32 = 700.0 / 900.0;

/// The SKUs web's window thanks for by name.
const NITRO: Id = Id(521_847_234_246_082_599);
const NITRO_CLASSIC: Id = Id(521_846_918_637_420_545);

/// `one` for a count of 1, else `many` with its `{n}` (and `args`) filled in.
/// (English has no plural forms of its own in the packs.)
fn counted(n: u64, one: &str, many: &str, args: &[(&str, &dyn std::fmt::Display)]) -> String {
    let mut all = args.to_vec();
    all.push(("n", &n));
    trf(if n == 1 { one } else { many }, &all)
}

/// A name to show bold in a sentence (see [`bolded`]).
fn strong(name: &str) -> String {
    format!("\u{1}{}\u{1}", name.replace('\u{1}', ""))
}

/// A sentence with its [`strong`] parts bold.
fn bolded(ui: &Ui, s: &str, size: f32, color: Color32, width: f32) -> Arc<Galley> {
    let mut job = egui::text::LayoutJob::default();
    job.wrap.max_width = width;
    for (i, part) in s.split('\u{1}').enumerate().filter(|(_, p)| !p.is_empty()) {
        let font = if i % 2 == 1 {
            bold_font(size)
        } else {
            FontId::proportional(size)
        };
        job.append(
            part,
            0.0,
            egui::TextFormat {
                line_height: Some((size * 1.3).round()),
                ..egui::TextFormat::simple(font, color)
            },
        );
    }
    ui.fonts(|f| f.layout_job(job))
}

/// The card's title.
fn title(g: &Gift, custom: bool, own: bool, me: &str) -> String {
    match (own, g.subscription) {
        _ if g.promotion => tr("You got a promotion code!").into(),
        (false, _) if custom => trf("{name}, you have a gift!", &[("name", &me)]),
        (true, true) => tr("You gifted a subscription!").into(),
        (true, false) => tr("You sent a gift!").into(),
        (false, true) => tr("You've been gifted a subscription!").into(),
        (false, false) => tr("A wild gift appears!").into(),
    }
}

/// The card's sentence: why it can't be claimed, or who gives what.
fn body(g: &Gift, custom: bool, me: Claimer) -> String {
    let (name, copies) = (&g.name, g.max_uses);
    let giver = g
        .giver
        .as_ref()
        .map(|(_, n)| strong(n))
        .filter(|n| n.len() > 2);
    if g.promotion {
        return tr("This gift link is a promotion code. Click the button below to claim it.")
            .into();
    }
    if name.is_empty() {
        return tr("Loading").into();
    }
    if custom && !me.gave_it && !g.redeemed {
        return String::new();
    }
    if g.redeemed {
        return tr("Looks like you already claimed this gift.").into();
    }
    if g.gone() {
        return tr("Hmm, it seems someone already claimed this gift.").into();
    }
    if !me.verified {
        return tr("Verify your account before claiming this gift.").into();
    }
    if me.gave_it {
        return if g.not_for_giver {
            trf("Thanks for giving the gift of {gift}.", &[("gift", name)])
        } else {
            tr("If you want to claim this gift for yourself, go right ahead. We won't judge :)")
                .into()
        };
    }
    if g.new_subscribers_only && me.subscriber {
        return tr("This gift cannot be redeemed with an existing subscription.").into();
    }
    if copies > 1 {
        return match (&giver, g.subscription) {
            (Some(u), true) => trf("{user} is giving away {n} subscriptions to {gift}. Claim your gift before they're gone! Wahoooo!!!", &[("user", u), ("n", &copies), ("gift", name)]),
            (Some(u), false) => trf("{user} is giving away {n} copies of {gift}. Claim your gift before they're gone!", &[("user", u), ("n", &copies), ("gift", name)]),
            (None, true) => trf("{n} copies of {gift} are up for grabs! Claim your gift before they're gone! Wahoooo!!!", &[("n", &copies), ("gift", name)]),
            (None, false) => trf("{n} copies of {gift} are up for grabs! Claim your gift before they're gone!", &[("n", &copies), ("gift", name)]),
        };
    }
    match (&giver, g.plan) {
        (Some(u), Some((n, false))) => counted(
            n,
            "{user} has gifted you {gift} for 1 month!",
            "{user} has gifted you {gift} for {n} months!",
            &[("user", u), ("gift", name)],
        ),
        (Some(u), Some((n, true))) => counted(
            n,
            "{user} has gifted you {gift} for 1 year!",
            "{user} has gifted you {gift} for {n} years!",
            &[("user", u), ("gift", name)],
        ),
        (None, Some((n, false))) => counted(
            n,
            "You've been gifted {gift} for 1 month!",
            "You've been gifted {gift} for {n} months!",
            &[("gift", name)],
        ),
        (None, Some((n, true))) => counted(
            n,
            "You've been gifted {gift} for 1 year!",
            "You've been gifted {gift} for {n} years!",
            &[("gift", name)],
        ),
        (Some(u), None) => trf(
            "{user} has gifted you a game. Accept the gift to add it to your library.",
            &[("user", u)],
        ),
        (None, None) => {
            tr("You've been gifted a game. Accept the gift to add it to your library.").into()
        }
    }
}

/// The small print beside the button: copies left, hours left.
fn small_print(g: &Gift, now: i64) -> Vec<String> {
    let mut lines = Vec::new();
    if g.promotion {
        return lines;
    }
    if g.max_uses > 1 {
        let left = g.max_uses.saturating_sub(g.uses);
        let args: [(&str, &dyn std::fmt::Display); 2] = [("left", &left), ("total", &g.max_uses)];
        lines.push(if g.subscription {
            trf("{left} of {total} subscriptions left", &args)
        } else {
            trf("{left} of {total} copies left", &args)
        });
    }
    if let Some(at) = g.expires.filter(|at| *at > now && !g.redeemed && !g.gone()) {
        let hours = ((at - now) as u64).div_ceil(3600);
        lines.push(counted(
            hours,
            "Expires in 1 hour",
            "Expires in {n} hours",
            &[],
        ));
    }
    lines
}

/// Discord's sentence for a claim it refused.
fn why(refused: &Refusal, gift: &str) -> String {
    match refused.code {
        _ if refused.status == Some(429) => tr("Too fast! Wait a bit and try again.").into(),
        Some(50054 | 100_168) => tr("You can't accept this gift. You need to give this gift to someone else.").into(),
        Some(50050) => tr("You couldn't claim this gift because someone else beat you to the punch. That's jazz baby!").into(),
        Some(50051) => tr("You couldn't claim this gift because you already have it.").into(),
        Some(UNKNOWN_GIFT_CODE) => tr("Bummer! You couldn't claim this gift because it has been revoked.").into(),
        Some(100_023) => trf("Oops! You're unable to accept this gift because you're already subscribed to {gift}.", &[("gift", &gift)]),
        Some(100_021) => tr("Unfortunately, since you have an active subscription through an external provider, you cannot accept Nitro gifts.").into(),
        Some(100_024) => tr("Unfortunately, you're unable to accept this gift because your subscription has an open invoice.").into(),
        Some(50097) => tr("Sorry, seems like something's gone wrong and you can't use that code.").into(),
        Some(100_060) => tr("Sorry, this payment source cannot be used for redemption").into(),
        _ => tr("Something funky happened and we failed to secure the bag...try again?").into(),
    }
}

/// What the window says once it's yours.
fn thanks(g: &Gift) -> String {
    match (g.sku, g.plan) {
        (Some(NITRO), Some((n, false))) => counted(n, "Thanks to another generous human, you now have access to enhanced chat perks and Server Boosts for 1 month.", "Thanks to another generous human, you now have access to enhanced chat perks and Server Boosts for {n} months.", &[]),
        (Some(NITRO), Some((n, true))) => counted(n, "Thanks to another generous human, you now have access to enhanced chat perks and Server Boosts for 1 year.", "Thanks to another generous human, you now have access to enhanced chat perks and Server Boosts for {n} years.", &[]),
        (Some(NITRO_CLASSIC), Some((n, false))) => counted(n, "Thanks to another generous human, you now have access to enhanced chat perks for 1 month.", "Thanks to another generous human, you now have access to enhanced chat perks for {n} months.", &[]),
        (Some(NITRO_CLASSIC), Some((n, true))) => counted(n, "Thanks to another generous human, you now have access to enhanced chat perks for 1 year.", "Thanks to another generous human, you now have access to enhanced chat perks for {n} years.", &[]),
        _ if g.subscription || g.boxed => tr("Go forth and enjoy your gift!").into(),
        _ => trf("{gift} is now available in your library. Go forth and play!", &[("gift", &g.name)]),
    }
}

/// Where a card's parts are, for a chat `room` wide.
struct Places {
    card: egui::Vec2,
    /// Lying down: the picture on the right.
    wide: bool,
    text_w: f32,
}

fn places(room: f32) -> Places {
    let wide = room > WIDE.x;
    let card = if wide {
        WIDE
    } else {
        vec2(TILE.x.min(room), TILE.y)
    };
    let column = card.x - 2.0 * PAD - if wide { MEDIA_W } else { 0.0 };
    Places {
        card,
        wide,
        text_w: (column - 2.0 * TEXT_PAD).max(40.0),
    }
}

/// The picture's and the text's places in a card's `rect`.
fn split(rect: Rect, wide: bool) -> (Rect, Rect) {
    let inner = rect.shrink(PAD);
    if wide {
        let (words, media) = inner.split_left_right_at_x(inner.right() - MEDIA_W);
        (media, words.shrink(TEXT_PAD))
    } else {
        let (media, words) = inner.split_top_bottom_at_y(inner.top() + MEDIA_H);
        (media, words.shrink(TEXT_PAD))
    }
}

fn frame(ui: &Ui, t: &Theme, rect: Rect) {
    ui.painter().rect(
        rect,
        8.0,
        t.surface_high,
        Stroke::new(1.0_f32, t.border_subtle),
    );
}

/// The gift's box, or its picture in the store.
fn paint_media(ui: &mut Ui, g: &Gift, media: Rect, wide: bool) {
    if g.boxed {
        let (w, left, bottom) = if wide {
            (234.0, 36.0, 24.0)
        } else {
            (174.0, 33.0, 18.0)
        };
        // (Drawn into a square, the picture at its top.)
        let at = Rect::from_min_size(
            pos2(
                media.left() + left,
                media.bottom() - bottom - w * BOX_ASPECT,
            ),
            vec2(w, w),
        );
        let url = if g.redeemed || g.gone() {
            OPEN_BOX
        } else {
            BOX
        };
        let px = (w * ui.ctx().pixels_per_point()).round().clamp(16.0, 300.0) as u32;
        let frame = |still: bool| {
            crate::video::current_frame(ui.ctx(), &crate::video::lottie_key(url, px, still), true)
        };
        if let Some(uri) = super::sticker_plays()
            .then(|| frame(false))
            .flatten()
            .or_else(|| frame(true))
        {
            // (What leans out over the top is cut off, as on web.)
            let mut inside = ui.new_child(egui::UiBuilder::new().max_rect(media));
            inside.shrink_clip_rect(media);
            egui::Image::new(uri).paint_at(&inside, at);
        }
    } else if let (Some(app), Some(picture)) = (g.application, &g.picture) {
        super::paint_cover(
            ui,
            media,
            &format!("https://cdn.discordapp.com/app-assets/{app}/store/{picture}?size=600"),
            Rounding::same(4.0),
        );
    } else {
        ui.painter().rect_filled(media, 4.0, overlay(0.08));
    }
}

/// While it's looked up: web's grey bars and picture.
fn loading_card(ui: &mut Ui, t: &Theme) {
    let p = places(ui.available_width());
    let (rect, _) = ui.allocate_exact_size(p.card, Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    frame(ui, t, rect);
    let (media, words) = split(rect, p.wide);
    ui.painter().rect_filled(media, 4.0, overlay(0.08));
    let button_y = if p.wide { 102.0 } else { 120.0 };
    for (y, w, h) in [
        (0.0, 130.0, 20.0),
        (30.0, 254.0, 20.0),
        (60.0, 190.0, 20.0),
        (button_y, 66.0, BUTTON_H),
    ] {
        ui.painter().rect_filled(
            Rect::from_min_size(words.min + vec2(0.0, y), vec2(f32::min(w, p.text_w), h)),
            8.0,
            overlay(0.12),
        );
    }
}

/// A card's words and button. True when the button was clicked.
struct Words<'a> {
    title: &'a str,
    body: &'a str,
    small: &'a [String],
    button: Option<Button<'a>>,
}

fn card(ui: &mut Ui, t: &Theme, id: egui::Id, w: Words<'_>, media: Option<&Gift>) -> bool {
    let mut p = places(ui.available_width());
    // (Without a picture the words get its room.)
    if media.is_none() {
        p.text_w = p.card.x - 2.0 * (PAD + TEXT_PAD);
    }
    let title = text(ui, w.title, bold_font(18.0), t.header_primary, p.text_w);
    let body = (!w.body.is_empty()).then(|| bolded(ui, w.body, 15.0, t.text_normal, p.text_w));
    let words_h = title.size().y + body.as_ref().map_or(0.0, |b| 8.0 + b.size().y);
    let button_w = w
        .button
        .as_ref()
        .map_or(0.0, |b| b.measure(ui).min(p.text_w));
    let small_w = p.text_w - button_w - 8.0;
    let small: Vec<Arc<Galley>> = w
        .small
        .iter()
        .map(|s| text(ui, s, FontId::proportional(12.0), t.text_muted, small_w))
        .collect();
    let small_h: f32 = small.iter().map(|g| g.size().y).sum();
    let foot = if w.button.is_some() || !small.is_empty() {
        12.0 + small_h.max(BUTTON_H)
    } else {
        0.0
    };
    let above = if media.is_some() && !p.wide {
        MEDIA_H
    } else {
        0.0
    };
    // It grows for long words; without a picture it's as tall as they are.
    let need = 2.0 * (PAD + TEXT_PAD) + above + words_h + foot;
    let h = if media.is_some() {
        need.max(p.card.y)
    } else {
        need
    };
    let (rect, _) = ui.allocate_exact_size(vec2(p.card.x, h), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return false;
    }
    frame(ui, t, rect);
    let words = match media {
        Some(g) => {
            let (media, words) = split(rect, p.wide);
            paint_media(ui, g, media, p.wide);
            words
        }
        None => rect.shrink(PAD + TEXT_PAD),
    };
    let title_h = title.size().y;
    ui.painter().galley(words.min, title, t.header_primary);
    if let Some(b) = body {
        ui.painter()
            .galley(words.min + vec2(0.0, title_h + 8.0), b, t.text_normal);
    }
    let mut y = words.bottom() - (BUTTON_H + small_h) / 2.0;
    if small_h > BUTTON_H {
        y = words.bottom() - small_h;
    }
    for g in small {
        let size = g.size();
        ui.painter()
            .galley(pos2(words.right() - size.x, y), g, t.text_muted);
        y += size.y;
    }
    let at = Rect::from_min_size(
        pos2(words.left(), words.bottom() - BUTTON_H),
        vec2(button_w, BUTTON_H),
    );
    w.button.is_some_and(|b| b.show_at(ui, t, at, id).clicked())
}

impl RustCord {
    /// Who'd claim the gift: is it your own, do you have Nitro, is your
    /// email address verified.
    fn claimer(&self, g: &Gift, author: Id) -> Claimer {
        let me = self.store.me_id();
        Claimer {
            gave_it: me == Some(g.giver.as_ref().map_or(author, |(id, _)| *id)),
            subscriber: self
                .store
                .me
                .as_ref()
                .and_then(|u| u.premium_type)
                .is_some_and(|p| p > 0),
            verified: self.store.account_checks.is_none_or(|c| c.verified),
        }
    }

    /// Each frame: look up the open channel's gifts at the pace `gifts`
    /// allows.
    pub fn gifts_tick(&mut self, ctx: &egui::Context) {
        if self.gifts.here.is_empty() {
            return;
        }
        let (start, wake) = self.gifts.due(Instant::now());
        for Seen {
            code,
            author,
            custom,
            ..
        } in start
        {
            let agreement = custom || self.store.me_id() == Some(author);
            self.backend.send(Command::LookupGift { code, agreement });
        }
        if let Some(wait) = wake {
            ctx.request_repaint_after(wait);
        }
    }

    fn claim_gift(&mut self, code: String, channel: Id) {
        if !self.gifts.claiming.insert(code.clone()) {
            return;
        }
        self.backend.send(Command::ClaimGift { code, channel });
    }

    /// Discord's answer to a claim: shown in the gift window if it's open on
    /// that gift, else as a toast.
    pub fn gift_claimed(&mut self, code: &str, result: Result<(), Refusal>) {
        // (None: from before the account was switched.)
        if !self.gifts.claiming.remove(code) {
            return;
        }
        let gift = match self.gifts.state(code) {
            Some(State::Known(g)) => (**g).clone(),
            _ => Gift::default(),
        };
        let step = match &result {
            Ok(()) => {
                self.gifts.claimed(code);
                Step::Claimed
            }
            Err(refused) => {
                log::info!(
                    "claiming a gift failed (HTTP {:?}, code {:?})",
                    refused.status,
                    refused.code
                );
                self.gifts.refused(code, refused.code);
                let captcha =
                    crate::captcha_view::Challenge::from_error(&refused.message).is_some();
                Step::Failed {
                    why: why(refused, &gift.name),
                    browser: captcha,
                }
            }
        };
        if let Some(win) = self.gifts.window.as_mut().filter(|w| w.code == code) {
            win.step = step;
            return;
        }
        match step {
            Step::Failed { why, .. } => self.toast_failure(why),
            _ if gift.name.is_empty() => self.toast_success(tr("Noice!")),
            _ => self.toast_success(trf("You got {gift}!", &[("gift", &gift.name)])),
        }
    }

    /// A card's Accept: the window that asks first.
    pub(super) fn open_gift(&mut self, code: String, channel: Id, custom: bool) {
        self.gifts.window = Some(Window {
            code,
            channel,
            custom,
            step: Step::Confirm,
        });
    }

    /// The gift window, while open.
    pub fn gift_window_ui(&mut self, ctx: &egui::Context) {
        let Some(win) = self.gifts.window.clone() else {
            return;
        };
        let gift = match self.gifts.state(&win.code) {
            Some(State::Known(g)) => (**g).clone(),
            // (Taken back while the window was open: the reason still shows.)
            _ => Gift::default(),
        };
        let t = self.theme.clone();
        let busy = self.gifts.claiming.contains(&win.code);
        let named = gift.subscription && !gift.name.is_empty();
        let (title, body, action) = match &win.step {
            Step::Confirm => {
                let title = if named {
                    trf("You've been gifted {gift}", &[("gift", &gift.name)])
                } else {
                    tr("Accept this gift?").to_string()
                };
                let body = match gift.plan {
                    Some((n, false)) => counted(
                        n,
                        "Once you accept you will have {gift} for 1 month.",
                        "Once you accept you will have {gift} for {n} months.",
                        &[("gift", &gift.name)],
                    ),
                    Some((n, true)) => counted(
                        n,
                        "Once you accept you will have {gift} for 1 year.",
                        "Once you accept you will have {gift} for {n} years.",
                        &[("gift", &gift.name)],
                    ),
                    None => trf(
                        "Once you accept, {gift} will be yours FOR-EV-ERRRRRR!",
                        &[("gift", &gift.name)],
                    ),
                };
                let action = match () {
                    () if win.custom => "Woo! Accept Gift",
                    () if gift.boxed => "Gimme",
                    () if gift.subscription => "I accept",
                    () => "Heck Yeah! Add to Library",
                };
                (title, body, action)
            }
            Step::Claimed if named => (
                trf("You got {gift}!", &[("gift", &gift.name)]),
                thanks(&gift),
                "Sweet!",
            ),
            Step::Claimed => (tr("Noice!").to_string(), thanks(&gift), "Noice!"),
            Step::Failed { why, browser } => (
                tr("Sad Trombone").to_string(),
                why.clone(),
                if *browser {
                    "Open in Browser"
                } else {
                    "Oh ok."
                },
            ),
        };
        let button = Button::primary(action).loading(busy && win.step == Step::Confirm);
        let mut alert = Alert::new("gift_window", &title, button)
            .subtitle(&body)
            .enter_confirms();
        alert = if matches!(win.step, Step::Failed { browser: true, .. }) {
            alert.cancel("Close")
        } else {
            alert.alone()
        };
        let answer = alert.show(ctx, &t, |_| {});
        if answer.confirm && win.step == Step::Confirm {
            if !busy {
                self.claim_gift(win.code, win.channel);
            }
        } else if answer.confirm || answer.cancel {
            if answer.confirm && matches!(win.step, Step::Failed { browser: true, .. }) {
                super::leaving::open_link(ctx, &format!("https://discord.gift/{}", win.code));
            }
            self.gifts.window = None;
        }
    }

    /// The cards for a message's gifts (`codes`), under its text.
    pub(super) fn gift_cards(
        &self,
        ui: &mut Ui,
        m: &Message,
        codes: &[String],
        actions: &mut Vec<UiAction>,
    ) {
        for code in codes {
            let state = self.gifts.state(code);
            // (Not looked up here, in search results or pins, or not now.)
            if state.is_none() && !self.gifts.pending(code, Instant::now()) {
                continue;
            }
            ui.add_space(4.0);
            match state {
                None | Some(State::Resolving) => loading_card(ui, &self.theme),
                Some(State::Gone { outdated }) => {
                    self.bad_gift_card(ui, m, code, *outdated, actions)
                }
                Some(State::Known(g)) => self.gift_card(ui, m, code, g, actions),
            }
        }
    }

    fn gift_card(
        &self,
        ui: &mut Ui,
        m: &Message,
        code: &str,
        g: &Gift,
        actions: &mut Vec<UiAction>,
    ) {
        let me = self.claimer(g, m.author.id);
        let custom = m.kind == CUSTOM_GIFT;
        let my_name = self
            .store
            .me
            .as_ref()
            .map(|u| u.display_name())
            .unwrap_or_default();
        let label = match () {
            () if g.promotion => "Claim",
            () if g.redeemed => "Claimed",
            () if g.boxed => "Open Gift",
            () => "Accept",
        };
        let button = Button::primary(label)
            .size(Size::Sm)
            .enabled(g.promotion || g.claimable(me))
            .loading(self.gifts.claiming.contains(code));
        let (title, body, small) = (
            title(g, custom, me.gave_it, my_name),
            body(g, custom, me),
            small_print(g, wall_ms() / 1000),
        );
        let words = Words {
            title: &title,
            body: &body,
            small: &small,
            button: Some(button),
        };
        if card(
            ui,
            &self.theme,
            ui.id().with(("gift", m.id, code)),
            words,
            Some(g),
        ) {
            if g.promotion {
                super::leaving::open_link(
                    ui.ctx(),
                    &format!("https://discord.com/billing/promotions/{code}"),
                );
            } else {
                actions.push(UiAction::GiftOpen {
                    code: code.to_string(),
                    channel: m.channel_id,
                    custom,
                });
            }
        }
    }

    /// A gift that doesn't exist (any more).
    fn bad_gift_card(
        &self,
        ui: &mut Ui,
        m: &Message,
        code: &str,
        outdated: bool,
        actions: &mut Vec<UiAction>,
    ) {
        let own = Some(m.author.id) == self.store.me_id();
        let title = tr(if own {
            "You sent a gift, but..."
        } else {
            "You received a gift, but..."
        });
        let body = match (outdated, own) {
            (true, _) => tr("Your client is outdated! Please update your client to view this gift."),
            (false, true) => tr("This gift link is no longer active. Don't worry—if the item is still in your inventory, you can create a new link to send again."),
            (false, false) => tr("This gift link is no longer active. Don't worry—if the item is still in the sender's inventory, the sender can create a new link to send again."),
        };
        let button = if own {
            Button::secondary("Gift Inventory")
        } else {
            Button::primary("Accept").enabled(false)
        };
        let words = Words {
            title,
            body,
            small: &[],
            button: Some(button.size(Size::Sm)),
        };
        if card(
            ui,
            &self.theme,
            ui.id().with(("gift", m.id, code)),
            words,
            None,
        ) {
            actions.push(UiAction::GiftInventory);
        }
    }

    /// The Gift Inventory in Settings.
    pub(super) fn open_gift_inventory(&mut self) {
        self.settings_open = true;
        self.settings_tab = SettingsTab::GiftInventory;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: Claimer = Claimer {
        gave_it: false,
        subscriber: false,
        verified: true,
    };

    fn nitro() -> Gift {
        Gift {
            giver: Some((Id(7), "ferris".into())),
            name: "Nitro".into(),
            sku: Some(NITRO),
            max_uses: 1,
            plan: Some((1, false)),
            subscription: true,
            boxed: true,
            ..Default::default()
        }
    }

    #[test]
    fn says_who_gives_what() {
        let (g, own) = (
            nitro(),
            Claimer {
                gave_it: true,
                ..ME
            },
        );
        assert_eq!(
            body(&g, false, ME),
            "\u{1}ferris\u{1} has gifted you Nitro for 1 month!"
        );
        assert_eq!(
            body(
                &Gift {
                    plan: Some((3, true)),
                    giver: None,
                    ..nitro()
                },
                false,
                ME
            ),
            "You've been gifted Nitro for 3 years!"
        );
        assert_eq!(body(&Gift { max_uses: 5, plan: None, subscription: false, ..nitro() }, false, ME), "\u{1}ferris\u{1} is giving away 5 copies of Nitro. Claim your gift before they're gone!");
        assert_eq!(
            body(
                &Gift {
                    giver: Some((Id(7), String::new())),
                    plan: None,
                    ..nitro()
                },
                false,
                ME
            ),
            "You've been gifted a game. Accept the gift to add it to your library."
        );
        // The giver's own message says it, unless you have it already.
        assert_eq!(body(&g, true, ME), "");
        assert!(body(
            &Gift {
                redeemed: true,
                ..nitro()
            },
            true,
            ME
        )
        .starts_with("Looks like you already"));
        assert!(body(&Gift { uses: 1, ..nitro() }, false, ME).contains("someone already claimed"));
        assert!(body(&g, false, own).contains("go right ahead"));
        assert!(body(
            &g,
            false,
            Claimer {
                verified: false,
                ..ME
            }
        )
        .starts_with("Verify"));
        assert_eq!(
            (
                title(&g, false, false, "Me"),
                title(&g, false, true, "Me"),
                title(&g, true, false, "Me")
            ),
            (
                "You've been gifted a subscription!".into(),
                "You gifted a subscription!".into(),
                "Me, you have a gift!".into()
            )
        );
    }

    #[test]
    fn says_what_is_left() {
        let g = Gift {
            expires: Some(10_000),
            ..nitro()
        };
        assert_eq!(small_print(&g, 10_000 - 3600), ["Expires in 1 hour"]);
        assert_eq!(small_print(&g, 10_000 - 3601), ["Expires in 2 hours"]);
        assert!(
            small_print(&g, 10_000).is_empty() && small_print(&Gift { uses: 1, ..g }, 0).is_empty()
        );
        assert_eq!(
            small_print(
                &Gift {
                    uses: 2,
                    max_uses: 5,
                    ..nitro()
                },
                0
            ),
            ["3 of 5 subscriptions left"]
        );
    }

    #[test]
    fn says_why_not() {
        let refused = |status, code| Refusal {
            status,
            code,
            message: String::new(),
        };
        assert!(why(&refused(Some(400), Some(50050)), "Nitro").contains("beat you to the punch"));
        assert!(why(&refused(Some(400), Some(100_023)), "Nitro").ends_with("subscribed to Nitro."));
        assert!(why(&refused(Some(429), None), "").starts_with("Too fast"));
        assert!(why(&refused(None, None), "").starts_with("Something funky"));
    }

    #[test]
    fn lies_down_only_where_it_fits() {
        assert!(!places(660.0).wide && places(661.0).wide);
        assert_eq!((places(400.0).card.x, places(200.0).card.x), (240.0, 200.0));
        let (media, words) = split(Rect::from_min_size(pos2(0.0, 0.0), WIDE), true);
        assert_eq!(
            (media.width(), words.right()),
            (MEDIA_W, media.left() - TEXT_PAD)
        );
    }
}
