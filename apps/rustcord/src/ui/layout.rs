//! The member list's place: right of the chat as in Discord, or left of it
//! (#583). A grip at its top drags it across, with an outline where it will
//! land; Settings → Appearance → Layout has the same choice.

use super::RustCord;
use eframe::egui::{self, pos2, vec2, Pos2, Rect, Sense, Stroke, Ui};

/// A side of the chat.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Left,
    /// Discord's (and anything a preferences file says that isn't a side).
    #[default]
    #[serde(other)]
    Right,
}

/// The side a list let go at `pointer` lands on: that half of `region` (the
/// chat and the list). None outside it, where letting go changes nothing.
fn side_at(pointer: Pos2, region: Rect) -> Option<Side> {
    region.contains(pointer).then(|| if pointer.x < region.center().x { Side::Left } else { Side::Right })
}

impl RustCord {
    /// The member list's grip, over the top right of its panel (`ui`'s) while
    /// the pointer is on the panel. `region` is the chat and the list together.
    pub(super) fn member_list_grip(&mut self, ui: &Ui, region: Rect) {
        let panel = ui.max_rect();
        let rect = Rect::from_min_size(pos2(panel.right() - 26.0, panel.top() + 6.0), vec2(20.0, 20.0));
        let resp = ui.interact(rect, egui::Id::new("member_list_grip"), Sense::drag());
        let dragged = resp.dragged_by(egui::PointerButton::Primary);
        if dragged || resp.drag_stopped() {
            if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
                ui.ctx().stop_dragging();
                return;
            }
            let target = resp.interact_pointer_pos().and_then(|p| side_at(p, region));
            if resp.drag_stopped_by(egui::PointerButton::Primary) {
                if let Some(side) = target.filter(|s| *s != self.prefs.member_list_side) {
                    self.prefs.member_list_side = side;
                    self.save_prefs();
                    ui.ctx().request_repaint();
                }
                return;
            }
            if let Some(side) = target {
                let left = if side == Side::Left { region.left() } else { region.right() - panel.width() };
                let landing = Rect::from_min_size(pos2(left, region.top()), vec2(panel.width(), region.height())).shrink(1.0);
                let over = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::new("member_list_landing")));
                over.rect(landing, 4.0, self.theme.accent.gamma_multiply(0.15), Stroke::new(2.0_f32, self.theme.accent));
            }
        }
        if !dragged && !ui.rect_contains_pointer(panel) {
            return;
        }
        let near = resp.hovered() || dragged;
        if near {
            ui.painter().rect_filled(rect, 4.0, self.theme.bg_hover);
        }
        let ink = if near { self.theme.header_primary } else { self.theme.text_muted };
        for (x, y) in [(-1.0, -1.0), (-1.0, 0.0), (-1.0, 1.0), (1.0, -1.0), (1.0, 0.0), (1.0, 1.0)] {
            ui.painter().circle_filled(rect.center() + vec2(x * 2.5, y * 5.0), 1.4, ink);
        }
        if dragged {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        } else {
            resp.on_hover_cursor(egui::CursorIcon::Grab).on_hover_text(crate::i18n::tr("Drag to move the member list to the other side"));
        }
    }

    /// Where a profile opened from the member list's row at `row` goes:
    /// beside the list, over the chat.
    pub(super) fn beside_member_list(&self, row: Pos2) -> Pos2 {
        match self.prefs.member_list_side {
            Side::Left => row + vec2(super::MEMBERS + 8.0, 0.0),
            Side::Right => row - vec2(352.0, 0.0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_lands_on_the_half_it_is_let_go_over() {
        let region = Rect::from_min_size(pos2(300.0, 48.0), vec2(1000.0, 700.0));
        assert_eq!(side_at(pos2(310.0, 400.0), region), Some(Side::Left));
        assert_eq!(side_at(pos2(1290.0, 50.0), region), Some(Side::Right));
        assert_eq!(side_at(pos2(100.0, 400.0), region), None, "over the channel list");
        assert_eq!(side_at(pos2(500.0, 20.0), region), None, "over the header");
    }

    /// A preferences file from before, or one edited by hand, keeps the rest
    /// of its settings.
    #[test]
    fn an_unknown_side_is_the_right_one() {
        let side = |json: &str| serde_json::from_str::<Side>(json).unwrap();
        assert_eq!((side("\"left\""), side("\"right\""), side("\"top\"")), (Side::Left, Side::Right, Side::Right));
        assert_eq!(serde_json::to_string(&Side::Left).unwrap(), "\"left\"");
        let prefs: crate::features::LocalPrefs = serde_json::from_str("{}").unwrap();
        assert_eq!(prefs.member_list_side, Side::Right);
    }
}
