//! The warning about suspended accounts: a window of RustCord's own next to
//! Discord's login page. Discord sometimes suspends an account that an
//! unofficial app uses, and lifts that once its password is changed (#662,
//! #679). It says so before you log in, and what to do when it has happened.
//!
//! It is a window, not a part of the login page: that page is Discord's, and
//! RustCord puts nothing into it. (Nor could RustCord draw over it: the page
//! covers what egui draws in the main window.)

use crate::app::{RustCord, Screen};
use crate::i18n::tr;
use crate::style::{bold_font, icon, icon_font, medium, Theme};
use eframe::egui::{self, vec2, Align, Align2, Color32, Context, FontId, Layout, Margin, Pos2, RichText, Sense, Ui, ViewportId};
use std::time::{Duration, Instant};

/// How long after one of [`Risky`]'s actions a login that ends is put down to it.
const LOCK_FOLLOWS: Duration = Duration::from_secs(60);
const WIDTH: f32 = 480.0;
const MARGIN: f32 = 24.0;
/// The lock at the top (Discord's warning yellow).
const YELLOW: Color32 = Color32::from_rgb(253, 184, 51);

/// What Discord has been seen to end an account's logins right after.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Risky {
    FriendRequest,
    Block,
    Join,
}

impl Risky {
    /// The one behind a login that ended at `now`, if the last was moments ago.
    fn behind(last: Option<(Instant, Risky)>, now: Instant) -> Option<Risky> {
        last.filter(|(at, _)| now.saturating_duration_since(*at) < LOCK_FOLLOWS).map(|(_, what)| what)
    }
}

/// Why the window is up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// You're about to log in.
    LoggingIn,
    /// Discord ended the login, maybe because of what you had just done.
    Ended(Option<Risky>),
    /// Discord refused to log you in until the password is changed.
    NewPassword,
}

impl Why {
    fn title(self) -> &'static str {
        match self {
            Why::LoggingIn => "Before you log in",
            Why::Ended(_) => "Discord signed you out",
            Why::NewPassword => "Discord wants a new password",
        }
    }

    fn text(self) -> &'static str {
        match self {
            Why::LoggingIn => {
                "Discord Obsidian isn't made by Discord, and Discord sometimes temporarily suspends accounts that use an unofficial app. It can happen right after logging in, sending a friend request, blocking someone or joining a server."
            }
            Why::Ended(Some(Risky::FriendRequest)) => "It happened right after a friend request, and Discord may have suspended the account.",
            Why::Ended(Some(Risky::Block)) => "It happened right after you blocked or unblocked someone, and Discord may have suspended the account.",
            Why::Ended(Some(Risky::Join)) => "It happened right after you tried to join a server, and Discord may have suspended the account.",
            Why::Ended(None) => "If you didn't change your password or log out your devices yourself, Discord may have suspended the account.",
            Why::NewPassword => "Discord won't let this account log in until its password is changed.",
        }
    }
}

pub struct LockWindow {
    why: Why,
    /// "Don't show this again" is ticked.
    hide: bool,
    /// Where it opens (the middle of the main window).
    pos: Option<Pos2>,
    /// As high as its text, which every language makes another length.
    height: f32,
    /// It stays above the main window (see [`keep_above`]).
    owned: bool,
    /// It takes the keyboard as it opens: only from RustCord itself, never
    /// from the app or game you're in when a login ends behind it.
    active: Option<bool>,
}

impl LockWindow {
    pub fn new(why: Why) -> Self {
        Self { why, hide: false, pos: None, height: 400.0, owned: false, active: None }
    }
}

impl RustCord {
    /// You did something Discord has ended logins right after.
    pub(crate) fn did_risky(&mut self, what: Risky) {
        self.risky = Some((Instant::now(), what));
    }

    /// Discord has answered a friend-list change, which may have waited its
    /// turn: what it does about a friend request comes after this.
    pub(crate) fn risky_answered(&mut self) {
        if Risky::behind(self.risky, Instant::now()) == Some(Risky::FriendRequest) {
            self.did_risky(Risky::FriendRequest);
        }
    }

    /// What may be behind a login that has just ended. Asked once: the next
    /// login starts afresh.
    pub(crate) fn take_risky(&mut self) -> Option<Risky> {
        Risky::behind(self.risky.take(), Instant::now())
    }

    /// The login page is open: the warning goes with it, once per visit.
    pub(crate) fn warn_before_login(&mut self) {
        if !std::mem::replace(&mut self.login.warned, true) && !self.prefs.login_warning_hidden && self.lock_window.is_none() {
            self.lock_window = Some(LockWindow::new(Why::LoggingIn));
        }
    }

    pub(crate) fn lock_window_ui(&mut self, ctx: &Context) {
        let Some(mut window) = self.lock_window.take() else { return };
        if self.screen != Screen::Login {
            return;
        }
        // (With the main window out of sight, so is this one.)
        if self.is_out_of_sight(ctx) {
            (window.owned, window.active) = (false, None);
            self.lock_window = Some(window);
            return;
        }
        let t = self.theme.clone();
        let title = format!("{} - Discord Obsidian", tr(window.why.title()));
        // (Small screen, large zoom: what doesn't fit is scrolled to.)
        let most = ctx.input(|i| i.viewport().monitor_size).map_or(f32::INFINITY, |s| s.y - 100.0).max(200.0);
        let size = vec2(WIDTH, window.height.min(most));
        let pos = window.pos.or_else(|| ctx.input(|i| i.viewport().outer_rect).map(|main| main.center() - size / 2.0));
        window.pos = pos;
        let mut builder = egui::ViewportBuilder::default().with_title(&title).with_inner_size(size).with_resizable(false).with_maximize_button(false).with_minimize_button(false).with_taskbar(false);
        #[cfg(target_os = "linux")]
        {
            builder = builder.with_icon(self.prefs.app_icon.window_icon());
        }
        if let Some(pos) = pos {
            builder = builder.with_position(pos);
        }
        let active = *window.active.get_or_insert_with(|| crate::tray::is_foreground(self.main_window()).unwrap_or_else(|| ctx.input(|i| i.focused)));
        builder = builder.with_active(active);
        let mut open = true;
        let mut to_discord = false;
        ctx.show_viewport_immediate(ViewportId::from_hash_of("lock_window"), builder, |ctx, class| {
            // (No windows of its own here: the notice above the page has to do.)
            if class != egui::ViewportClass::Immediate {
                open = false;
                return;
            }
            // (Enter presses what Tab is on, else it is "Got it".)
            let enter = ctx.memory(|m| m.focused().is_none());
            open = !ctx.input(|i| i.viewport().close_requested() || i.key_pressed(egui::Key::Escape) || enter && i.key_pressed(egui::Key::Enter));
            let frame = egui::Frame::none().fill(t.surface_high.to_opaque()).inner_margin(Margin::same(MARGIN));
            let content = egui::CentralPanel::default().frame(frame).show(ctx, |ui| {
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    match window.ui(ui, &t) {
                        Some(Click::Close) => open = false,
                        Some(Click::Discord) => to_discord = true,
                        None => {}
                    }
                })
            });
            let height = (content.inner.content_size.y + 2.0 * MARGIN).ceil();
            if (window.height - height).abs() >= 1.0 {
                // As high as its text now, and in the middle again.
                window.height = height;
                window.pos = None;
                ctx.request_repaint_of(ViewportId::ROOT);
            }
        });
        if to_discord {
            ctx.open_url(egui::OpenUrl::new_tab("https://discord.com/login"));
        }
        if open {
            if !window.owned {
                window.owned = keep_above(&title, self.main_window());
            }
            self.lock_window = Some(window);
        } else if window.hide {
            self.prefs.login_warning_hidden = true;
            crate::features::save_prefs(self.config_dir.as_deref(), &self.prefs);
        }
    }
}

enum Click {
    Close,
    Discord,
}

impl LockWindow {
    fn ui(&mut self, ui: &mut Ui, t: &Theme) -> Option<Click> {
        let mut click = None;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            let (rect, _) = ui.allocate_exact_size(vec2(24.0, 28.0), Sense::hover());
            ui.painter().text(rect.center(), Align2::CENTER_CENTER, icon::LOCK, icon_font(22.0), YELLOW);
            ui.add(egui::Label::new(RichText::new(tr(self.why.title())).font(bold_font(20.0)).color(t.header_primary)).wrap());
        });
        ui.add_space(12.0);
        paragraph(ui, t, self.why.text());
        ui.add_space(20.0);
        ui.label(RichText::new(tr(if self.why == Why::LoggingIn { "If Discord suspends your account" } else { "What to do" })).font(medium(16.0)).color(t.header_primary));
        for (n, step) in [
            "Look for an email from Discord, in the spam folder too.",
            "Set a new password with the button in that email.",
            "Log in to Discord's own app or discord.com first, and don't keep trying here.",
        ]
        .into_iter()
        .enumerate()
        {
            ui.add_space(8.0);
            let text = tr(step);
            let galley = ui.painter().layout(text.to_string(), FontId::proportional(14.0), t.text_normal, ui.available_width() - 24.0);
            let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), galley.size().y), Sense::hover());
            super::a11y(&resp, egui::WidgetType::Label, text);
            ui.painter().text(rect.min, Align2::LEFT_TOP, format!("{}.", n + 1), medium(14.0), t.header_primary);
            ui.painter().galley(rect.min + vec2(24.0, 0.0), galley, t.text_normal);
        }
        ui.add_space(20.0);
        paragraph(ui, t, "These suspensions usually end once the password is changed, but there's no guarantee. Don't use an account you can't afford to lose.");
        ui.add_space(24.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if self.why == Why::LoggingIn {
                super::compose_tools::checkbox(ui, t, &mut self.hide, "Don't show this again");
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if super::button::Button::primary("Got it").show(ui, t).clicked() {
                    click = Some(Click::Close);
                }
                if self.why != Why::LoggingIn && super::button::Button::secondary("Open on discord.com").show(ui, t).clicked() {
                    click = Some(Click::Discord);
                }
            });
        });
        click
    }
}

fn paragraph(ui: &mut Ui, t: &Theme, text: &str) {
    ui.add(egui::Label::new(RichText::new(tr(text)).size(14.0).color(t.text_normal)).wrap());
}

/// Make the window titled `title` the main window's, so that it stays above
/// it (and above nothing else) and goes where it goes. Whether that's done.
#[cfg(windows)]
fn keep_above(title: &str, main: isize) -> bool {
    use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM};
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{EnumThreadWindows, GetWindowTextW, SetWindowLongPtrW, GWLP_HWNDPARENT};
    struct Search {
        title: Vec<u16>,
        found: HWND,
    }
    unsafe extern "system" fn each(window: HWND, search: LPARAM) -> BOOL {
        // SAFETY: `search` is the `Search` below, which outlives the call.
        let search = unsafe { &mut *(search as *mut Search) };
        let mut buf = [0u16; 256];
        // SAFETY: `buf` is as long as it says.
        let n = unsafe { GetWindowTextW(window, buf.as_mut_ptr(), buf.len() as i32) };
        if buf[..n.max(0) as usize] == search.title[..] {
            search.found = window;
            return 0;
        }
        1
    }
    if main == 0 {
        return false;
    }
    let mut search = Search { title: title.encode_utf16().take(255).collect(), found: std::ptr::null_mut() };
    // SAFETY: `each` only uses `search`, during the call; both windows are
    // this thread's own.
    unsafe {
        EnumThreadWindows(GetCurrentThreadId(), Some(each), &mut search as *mut Search as LPARAM);
        if search.found.is_null() || search.found as isize == main {
            return false;
        }
        SetWindowLongPtrW(search.found, GWLP_HWNDPARENT, main);
    }
    true
}

/// (Elsewhere it is an ordinary window, in front when it opens.)
#[cfg(not(windows))]
fn keep_above(_title: &str, _main: isize) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_login_that_ends_moments_after_a_friend_request_is_put_down_to_it() {
        let then = Instant::now();
        // Issue #679's log: the login ended 11 s after the request went out.
        assert_eq!(Risky::behind(Some((then, Risky::FriendRequest)), then + Duration::from_secs(11)), Some(Risky::FriendRequest));
        assert_eq!(Risky::behind(Some((then, Risky::Block)), then + Duration::from_secs(3600)), None);
        assert_eq!(Risky::behind(None, then), None);
    }
}
