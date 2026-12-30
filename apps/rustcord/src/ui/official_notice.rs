//! Discord's notices in its official DM, drawn as its web client draws them
//! (chunk 147637, modules 798362 and 975430): "You broke Discord's community
//! guidelines" with its red foot, and the account notices with their links.
//! A violation's details open in its window (`standing.rs`).

use super::chat::UiAction;
use crate::app::RustCord;
use crate::i18n::{tr, trf};
use crate::style::{bold_font, icon, icon_font, medium, overlay};
use discord::model::{Embed, Id};
use eframe::egui::{self, pos2, vec2, Align2, Color32, CursorIcon, FontId, Frame, Id as UiId, Label, Rect, RichText, Rounding, Sense, Shape, Stroke, Ui};

const WARNING: &[u8] = include_bytes!("../../assets/standing/warning.svg");
/// Discord's red (--control-critical-primary-background-default and -hover).
const RED: Color32 = Color32::from_rgb(0xd2, 0x2d, 0x39);
const RED_HOVER: Color32 = Color32::from_rgb(0xa9, 0x23, 0x2e);
/// --icon-feedback-critical.
const CRITICAL: Color32 = Color32::from_rgb(0xf8, 0x7e, 0x7a);

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mark {
    Megaphone,
    Warning,
}

/// A link at a notice's foot.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Link<'a> {
    /// "See Details": the window of that violation.
    Details(u64),
    /// "Learn More": a page.
    Page(&'a str),
}

/// What a notice says.
#[derive(Debug, PartialEq)]
struct Notice<'a> {
    mark: Option<Mark>,
    header: &'a str,
    body: &'a str,
    /// When it happened (Unix seconds).
    at: i64,
    /// Red foot, or the quiet grey one.
    red: bool,
    links: Vec<Link<'a>>,
    /// The whole card is its one link, its foot says "Learn more".
    whole: bool,
}

/// Is it one of the embeds Discord fills with values for its own cards? They
/// are never listed as an embed's fields.
pub(super) fn is_official(kind: Option<&str>) -> bool {
    matches!(kind, Some("safety_policy_notice" | "safety_system_notification" | "age_verification_system_notification" | "auto_moderation_message" | "auto_moderation_notification"))
}

impl<'a> Notice<'a> {
    fn of(e: &'a Embed) -> Option<Notice<'a>> {
        let field = |name: &str| e.fields.iter().find(|f| f.name == name).map(|f| f.value.as_str()).filter(|v| !v.is_empty());
        let violation = field("classification_id").and_then(|v| v.parse::<u64>().ok());
        let seconds = |name: &str| field(name).and_then(|v| v.parse::<f64>().ok()).map(|v| v as i64);
        match e.kind.as_deref()? {
            "safety_policy_notice" => Some(Notice {
                mark: Some(Mark::Warning),
                header: tr("You broke Discord's community guidelines"),
                body: tr("We've taken action that affects your account."),
                at: seconds("incident_time")?,
                red: true,
                links: vec![Link::Details(violation?)],
                whole: true,
            }),
            "safety_system_notification" => {
                let links = field("ctas").unwrap_or_default().split(',').filter_map(|c| match c.trim() {
                    "policy_violation_detail" => violation.map(Link::Details),
                    "learn_more_link" => field("learn_more_link").filter(|l| l.starts_with("https://")).map(Link::Page),
                    _ => None,
                });
                let mark = match field("icon_type") {
                    Some("default") => Some(Mark::Megaphone),
                    Some("danger") => Some(Mark::Warning),
                    _ => None,
                };
                let (header, body) = (field("header").unwrap_or_default(), field("body").unwrap_or_default());
                // (Nothing of it readable: nothing to show.)
                (!header.is_empty() || !body.is_empty()).then(|| Notice { mark, header, body, at: seconds("timestamp").unwrap_or(0), red: field("theme") == Some("danger"), links: links.collect(), whole: false })
            }
            _ => None,
        }
    }
}

/// "Today", "Yesterday" or "5 days ago": the whole days since `at`, as Discord
/// counts them.
fn age(at: i64, now: i64) -> String {
    match (now - at).max(0) / 86_400 {
        0 => tr("Today").to_string(),
        1 => tr("Yesterday").to_string(),
        n => trf("{n} days ago", &[("n", &n)]),
    }
}

impl RustCord {
    /// The card of one of Discord's notices. True when `e` is one.
    pub(super) fn official_notice(&self, ui: &mut Ui, message: Id, e: &Embed, actions: &mut Vec<UiAction>) -> bool {
        let Some(n) = Notice::of(e) else { return false };
        let t = &self.theme;
        let id = UiId::new(("official_notice", message.0));
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            let (fill, foot_fill) = (ui.painter().add(Shape::Noop), ui.painter().add(Shape::Noop));
            // The foot's links, 16 px apart, 8 px in.
            let label = |l: &Link| match l {
                _ if n.whole => tr("Learn more"),
                Link::Details(_) => tr("See Details"),
                Link::Page(_) => tr("Learn More"),
            };
            let font = if n.whole { medium(16.0) } else { FontId::proportional(16.0) };
            let ink = if n.red { Color32::WHITE } else { t.text_link };
            let links: Vec<_> = n.links.iter().map(|l| (*l, ui.painter().layout_no_wrap(label(l).to_owned(), font.clone(), ink))).collect();
            let links_w: f32 = links.iter().map(|(_, g)| g.size().x + 16.0).sum();

            let text = Frame::none().inner_margin(12.0).show(ui, |ui| {
                ui.set_min_width((links_w - 24.0).max(0.0));
                ui.horizontal(|ui| {
                    if let Some(mark) = n.mark {
                        let (r, _) = ui.allocate_exact_size(vec2(14.0, 20.0), Sense::hover());
                        let r = Rect::from_center_size(r.center(), vec2(14.0, 14.0));
                        match mark {
                            Mark::Warning => egui::Image::new(super::add_server::tinted_svg("standing-warning", WARNING, CRITICAL)).paint_at(ui, r),
                            Mark::Megaphone => {
                                ui.painter().text(r.center(), Align2::CENTER_CENTER, icon::ANNOUNCEMENT, icon_font(14.0), t.text_link);
                            }
                        }
                        ui.add_space(4.0);
                    }
                    ui.add(Label::new(RichText::new(n.header).font(bold_font(16.0)).line_height(Some(20.0)).color(t.text_normal)).wrap());
                });
                ui.add_space(4.0);
                ui.add(Label::new(RichText::new(age(n.at, chrono::Utc::now().timestamp())).font(medium(12.0)).line_height(Some(16.0)).color(t.text_muted)));
                if !n.body.is_empty() {
                    ui.add_space(8.0);
                    ui.add(Label::new(RichText::new(n.body).size(16.0).line_height(Some(20.0)).color(t.text_muted)).wrap());
                }
            });
            let mut card = text.response.rect;
            if !links.is_empty() {
                let (foot, _) = ui.allocate_exact_size(vec2(card.width(), 36.0), Sense::hover());
                card = card.union(foot);
                // (The policy notice is one big button, as on Discord.)
                if n.whole {
                    let resp = ui.interact(card, id.with("card"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
                    super::a11y(&resp, egui::WidgetType::Button, tr("Learn more"));
                    if resp.clicked() {
                        if let Link::Details(v) = links[0].0 {
                            actions.push(UiAction::OpenViolation(v));
                        }
                    }
                }
                let on_foot = eframe::pointer_over(ui, foot);
                let color = match (n.red, on_foot) {
                    (true, true) if n.whole => RED_HOVER,
                    (true, _) => RED,
                    (false, hovered) => overlay(if hovered { 0.16 } else { 0.12 }),
                };
                ui.painter().set(foot_fill, Shape::rect_filled(foot, Rounding { sw: 8.0, se: 8.0, ..Rounding::ZERO }, color));
                // The red foot of an account notice has its links in the middle.
                let mut x = match (n.whole, n.red) {
                    (true, _) => foot.left() + 4.0,
                    (false, true) => foot.center().x - links_w / 2.0,
                    (false, false) => foot.left(),
                };
                for (i, (link, galley)) in links.into_iter().enumerate() {
                    x += 8.0;
                    let r = Rect::from_min_size(pos2(x, foot.center().y - galley.size().y / 2.0), galley.size());
                    x = r.right() + 8.0;
                    let name = galley.text().to_owned();
                    ui.painter().galley(r.min, galley, ink);
                    if n.whole {
                        continue;
                    }
                    let resp = ui.interact(r, id.with(("link", i)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
                    super::a11y(&resp, egui::WidgetType::Link, &name);
                    if resp.hovered() {
                        ui.painter().hline(r.x_range(), r.bottom() - 1.0, Stroke::new(1.0_f32, ink));
                    }
                    if resp.clicked() {
                        match link {
                            Link::Details(v) => actions.push(UiAction::OpenViolation(v)),
                            Link::Page(url) => ui.ctx().open_url(egui::OpenUrl::new_tab(url)),
                        }
                    }
                }
            }
            // (The policy notice lies on the chat's own colour, so only its foot shows.)
            if !n.whole {
                ui.painter().set(fill, Shape::rect_filled(card, 8.0, t.card.unwrap_or(if t.layered() { t.bg_hover } else { t.surface_high })));
            }
        });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn embed(kind: &str, fields: &[(&str, &str)]) -> Embed {
        let fields: Vec<_> = fields.iter().map(|(name, value)| json!({ "name": name, "value": value, "inline": false })).collect();
        serde_json::from_value(json!({ "type": kind, "fields": fields })).unwrap()
    }

    #[test]
    fn a_policy_notice_opens_its_violation() {
        let e = embed("safety_policy_notice", &[("client_version_message", "Update your app"), ("classification_id", "1234567890123456789"), ("incident_time", "1782729112.0")]);
        let n = Notice::of(&e).unwrap();
        assert_eq!((n.at, n.red, n.whole, n.links), (1_782_729_112, true, true, vec![Link::Details(1_234_567_890_123_456_789)]));
        // Discord draws nothing without its two values.
        assert_eq!(Notice::of(&embed("safety_policy_notice", &[("incident_time", "1.0")])), None);
        assert_eq!(Notice::of(&embed("safety_policy_notice", &[("classification_id", "5")])), None);
        assert_eq!(Notice::of(&embed("rich", &[("header", "hi")])), None);
    }

    #[test]
    fn an_account_notice_says_what_discord_wrote() {
        let e = embed(
            "safety_system_notification",
            &[
                ("header", "Your account can't send messages"),
                ("body", "Line one\nLine two"),
                ("icon_type", "danger"),
                ("theme", "danger"),
                ("timestamp", "1796151868.061131"),
                ("ctas", "policy_violation_detail,learn_more_link,something_new"),
                ("learn_more_link", "https://support.discord.com/hc/articles/1"),
                ("classification_id", "77"),
            ],
        );
        let n = Notice::of(&e).unwrap();
        assert_eq!((n.header, n.body, n.mark, n.red, n.whole), ("Your account can't send messages", "Line one\nLine two", Some(Mark::Warning), true, false));
        assert_eq!(n.links, vec![Link::Details(77), Link::Page("https://support.discord.com/hc/articles/1")]);
        // A link without its address, or one that isn't a web page, isn't offered.
        let e = embed("safety_system_notification", &[("header", "Hello"), ("ctas", "policy_violation_detail,learn_more_link"), ("learn_more_link", "file:///c:/x")]);
        let n = Notice::of(&e).unwrap();
        assert_eq!((n.links.len(), n.mark, n.red), (0, None, false));
    }

    #[test]
    fn ages_are_whole_days() {
        let day = 86_400;
        assert_eq!(age(1000, 1000 + day - 1), "Today");
        assert_eq!(age(1000, 1000 + day), "Yesterday");
        assert_eq!(age(1000, 1000 + 5 * day + 3), "5 days ago");
        assert_eq!(age(1000, 0), "Today");
    }
}
