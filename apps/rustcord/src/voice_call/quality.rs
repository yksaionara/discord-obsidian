//! Five minutes of receiver reports, and a one-shot region comparison
//! requested from the connection popover. Both belong to this call only.

use super::{Theme, Ui, ping_graph};
use crate::backend::Command;
use crate::i18n::{tr, trf};
use crate::ui::button::{Button, Size};
use eframe::egui::{self, RichText};
use std::collections::VecDeque;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Quality {
    reports: VecDeque<(Instant, u32, u8)>,
    pending: Option<Receiver<Vec<(String, Option<Duration>)>>>,
    results: Option<Vec<(String, Option<Duration>)>>,
}

impl Quality {
    pub fn report(&mut self, jitter: u32, loss: u8) {
        if self.reports.len() >= 300 {
            self.reports.pop_front();
        }
        self.reports.push_back((Instant::now(), jitter, loss));
    }

    /// What is lost of your voice on its way to Discord, in percent: what the
    /// voice server last reported.
    pub fn loss(&self) -> Option<f32> {
        self.reports.back().map(|&(_, _, fraction)| f32::from(fraction) * 100.0 / 256.0)
    }

    pub fn graphs(&self, ui: &mut Ui, t: &Theme) {
        let mut jitter = Vec::new();
        let mut loss = Vec::new();
        for &(at, ms, fraction) in &self.reports {
            if at.elapsed() <= super::GRAPH_WINDOW {
                jitter.push((at, ms));
                loss.push((at, (u32::from(fraction) * 100 + 128) / 256));
            }
        }
        for (name, samples) in [("Jitter (ms)", jitter), ("Packet loss (%)", loss)] {
            ui.label(RichText::new(tr(name)).size(12.0).color(t.text_normal));
            ping_graph(ui, t, &samples);
        }
    }

    pub fn compare(&mut self, ui: &mut Ui, t: &Theme) -> Option<Command> {
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => {
                    ui.label(tr("Measuring…"));
                    ui.ctx().request_repaint_after(Duration::from_millis(150));
                    return None;
                }
                result => {
                    self.pending = None;
                    self.results = Some(result.unwrap_or_default());
                }
            }
        }
        if Button::secondary("Compare regions").size(Size::Sm).show(ui, t).clicked() {
            let (tx, rx) = mpsc::channel();
            self.pending = Some(rx);
            self.results = None;
            ui.ctx().request_repaint();
            return Some(Command::CompareRegions(tx));
        }
        if let Some(rows) = &self.results {
            if rows.is_empty() {
                ui.label(tr("No regions answered."));
            }
            egui::Grid::new("region_times").show(ui, |ui| {
                for (region, rtt) in rows {
                    ui.label(region);
                    ui.label(rtt.map_or_else(|| tr("No response").to_string(), |rtt| trf("{ms} ms", &[("ms", &rtt.as_millis())])));
                    ui.end_row();
                }
            });
        }
        None
    }
}

#[test]
fn reports_are_bounded() {
    let mut q = Quality::default();
    for n in 0..500 {
        q.report(n, 0);
    }
    assert_eq!(q.loss(), Some(0.0));
    q.report(0, 64);
    assert_eq!(q.loss(), Some(25.0));
    q = Quality::default();
    assert_eq!(q.loss(), None);
    for n in 0..500 {
        q.report(n, 0);
    }
    assert_eq!(q.reports.len(), 300);
    assert_eq!(q.reports.front().unwrap().1, 200);
}
