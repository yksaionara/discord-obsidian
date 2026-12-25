mod app_icon;
mod epi_integration;
mod event_loop_context;
mod pointer;
pub mod run;

/// File storage which can be used by native backends.
#[cfg(feature = "persistence")]
pub mod file_storage;

pub(crate) mod winit_integration;

#[cfg(feature = "glow")]
mod glow_integration;

#[cfg(feature = "glow")]
mod graphics;

#[cfg(feature = "glow")]
mod meshes;

#[cfg(feature = "glow")]
pub use {
    glow_integration::DISPLAY_HZ,
    graphics::{graphics, prepare, OPENGL},
};

pub use pointer::pointer_over;
pub use winit_integration::new_picture;

#[cfg(feature = "wgpu")]
mod wgpu_integration;

