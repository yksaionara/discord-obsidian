//! Elsewhere (the BSDs and the like): no overlay. The watch never starts,
//! so neither does the overlay's thread.

use super::detect::Rules;
use super::thread::{Cmd, Event};
use eframe::egui;
use std::sync::mpsc::{self, Receiver};

pub struct Watch;

impl Watch {
    pub fn start(_: &egui::Context) -> Option<Self> {
        log::info!("overlay: not on this system");
        None
    }

    pub fn game(&self) -> Option<isize> {
        None
    }

    pub fn running(&self, _: isize) -> bool {
        false
    }

    pub fn set_rules(&self, _: Rules) {}
}

pub struct Handle {
    pub events: Receiver<Event>,
}

impl Handle {
    pub fn start(_: egui::Context) -> Self {
        Self { events: mpsc::channel().1 }
    }

    pub fn send(&self, _: Cmd) {}
}

pub fn game_info(_: isize) -> Option<(String, String)> {
    None
}
