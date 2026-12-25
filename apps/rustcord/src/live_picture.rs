//! A picture that changes many times a second (a stream's, a camera's), as a
//! texture. A new one doesn't lay the window out again: the decoder says
//! there is one (`eframe::new_picture`), and `RustCord::show_live_pictures`
//! puts it into the texture the last frame drew.

use eframe::egui::epaint::{VideoColors, VideoFormat, VideoImage};
use eframe::egui::{Context, TextureHandle, TextureOptions, ViewportId};
use std::cell::Cell;
use std::sync::Arc;

/// Whether the renderer takes a decoder's pictures as they are and turns them
/// into colours itself: Direct3D's does (crates/egui-d3d11).
pub fn takes_nv12() -> bool {
    cfg!(windows) && !eframe::OPENGL.load(std::sync::atomic::Ordering::Relaxed)
}

#[derive(Default)]
pub struct LivePicture {
    texture: Option<TextureHandle>,
    /// The number of the frame it shows.
    seq: u64,
    /// That frame flipped left to right, if it is to be. The next one goes
    /// into the same memory: new memory is cleared by the system first, 8 MB
    /// of it for a 1080p frame.
    flipped: Arc<Vec<u8>>,
    /// The window that drew it last (or would have, had it been there), and in
    /// which of its passes: each window counts its own.
    drawn: Cell<(ViewportId, u64)>,
}

impl LivePicture {
    /// The texture, to be drawn in this frame.
    pub fn drawn(&self, ctx: &Context) -> Option<TextureHandle> {
        self.drawn.set((ctx.viewport_id(), ctx.cumulative_pass_nr()));
        self.texture.clone()
    }

    /// Whether the last frame drew it. To be asked between frames.
    pub fn on_screen(&self, ctx: &Context) -> bool {
        let (window, pass) = self.drawn.get();
        pass + 1 == ctx.cumulative_pass_nr_for(window)
    }

    /// Shows `frame`, if it shows another; `mirrored`, flipped left to right
    /// (your own camera's, which is RGBA). Says whether that takes laying out
    /// the UI again: it is the first picture, or of another size.
    pub fn show(&mut self, ctx: &Context, name: &str, frame: &voice::VideoFrame, mirrored: bool) -> bool {
        if self.texture.is_some() && self.seq == frame.seq {
            return false;
        }
        let format = match frame.layout {
            voice::PixelLayout::Rgba => VideoFormat::Rgba,
            voice::PixelLayout::Nv12 => VideoFormat::Nv12(VideoColors::BT601),
        };
        let mut image = VideoImage { size: [frame.width as usize, frame.height as usize], format, bytes: frame.bytes.clone() };
        if image.bytes.is_empty() || !image.is_whole() {
            return false;
        }
        self.seq = frame.seq;
        if mirrored && format == VideoFormat::Rgba {
            image.bytes = self.flip(&frame.bytes, image.size[0]);
        }
        let size = image.size;
        match &mut self.texture {
            Some(texture) => {
                let resized = texture.size() != size;
                texture.set(image, TextureOptions::LINEAR);
                resized
            }
            None => {
                self.texture = Some(ctx.load_texture(name, image, TextureOptions::LINEAR));
                true
            }
        }
    }

    /// `rgba` with each row the other way round.
    fn flip(&mut self, rgba: &[u8], width: usize) -> Arc<Vec<u8>> {
        // (The renderer has long let go of the last one.)
        if Arc::get_mut(&mut self.flipped).is_none_or(|bytes| bytes.capacity() > rgba.len() * 2) {
            self.flipped = Arc::default();
        }
        if let Some(bytes) = Arc::get_mut(&mut self.flipped) {
            bytes.clear();
            bytes.reserve_exact(rgba.len());
            for row in rgba.chunks_exact(width * 4) {
                bytes.extend(row.as_chunks::<4>().0.iter().rev().flatten());
            }
        }
        self.flipped.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{self, ImageData};

    fn frame(width: u32, height: u32, seq: u64) -> voice::VideoFrame {
        let rgba = (1..=width * height).flat_map(|p| [p as u8, 0, 0, 255]).collect::<Vec<u8>>();
        voice::VideoFrame { width, height, layout: voice::PixelLayout::Rgba, bytes: rgba.into(), seq }
    }

    /// The red of each pixel, as the renderer is given them.
    fn sent(ctx: &Context) -> Vec<u8> {
        let delta = ctx.tex_manager().write().take_delta();
        let Some((_, last)) = delta.set.last() else { return Vec::new() };
        let ImageData::Video(image) = &last.image else { return Vec::new() };
        image.to_color_image().pixels.iter().map(|p| p.r()).collect()
    }

    #[test]
    fn a_new_frame_is_just_another_picture() {
        let ctx = Context::default();
        let mut picture = LivePicture::default();
        assert!(picture.show(&ctx, "test", &frame(3, 2, 1), false), "the first");
        assert_eq!(sent(&ctx), [1, 2, 3, 4, 5, 6]);
        assert!(!picture.show(&ctx, "test", &frame(3, 2, 1), false));
        assert!(sent(&ctx).is_empty(), "the same frame twice");
        assert!(!picture.show(&ctx, "test", &frame(3, 2, 2), true));
        assert_eq!(sent(&ctx), [3, 2, 1, 6, 5, 4], "mirrored");
        let memory = picture.flipped.as_ptr();
        assert!(!picture.show(&ctx, "test", &frame(3, 2, 3), true));
        assert_eq!(sent(&ctx), [3, 2, 1, 6, 5, 4]);
        assert_eq!(picture.flipped.as_ptr(), memory, "in the memory it has");
        assert!(picture.show(&ctx, "test", &frame(2, 2, 4), false), "another size");
        // A frame that stops short is left alone.
        assert!(!picture.show(&ctx, "test", &voice::VideoFrame { height: 3, ..frame(3, 2, 5) }, false));
    }

    #[test]
    fn a_decoder_s_picture_goes_to_the_renderer_as_it_is() {
        let ctx = Context::default();
        let bytes: Arc<Vec<u8>> = Arc::new([[16; 4], [235; 4], [128; 4]].concat());
        let nv12 = voice::VideoFrame { width: 4, height: 2, layout: voice::PixelLayout::Nv12, bytes: bytes.clone(), seq: 1 };
        LivePicture::default().show(&ctx, "test", &nv12, false);
        let delta = ctx.tex_manager().write().take_delta();
        let Some((_, last)) = delta.set.last() else { panic!("no texture") };
        let ImageData::Video(image) = &last.image else { panic!("another kind of picture") };
        assert!(Arc::ptr_eq(&image.bytes, &bytes));
        assert_eq!(image.to_color_image().pixels.iter().map(|p| p.r()).collect::<Vec<_>>(), [0, 0, 0, 0, 255, 255, 255, 255]);
    }

    #[test]
    fn it_is_on_screen_while_frames_draw_it() {
        let ctx = Context::default();
        let picture = LivePicture::default();
        let _ = ctx.run(Default::default(), |ctx| drop(picture.drawn(ctx)));
        assert!(picture.on_screen(&ctx));
        let _ = ctx.run(Default::default(), |_| {});
        assert!(!picture.on_screen(&ctx));
    }

    #[test]
    fn a_second_window_counts_its_own_frames() {
        Context::set_immediate_viewport_renderer(|ctx, mut window| {
            let id = window.ids.this;
            let viewports = std::iter::once((id, Default::default())).collect();
            let _ = ctx.run(egui::RawInput { viewport_id: id, viewports, ..Default::default() }, |ctx| (window.viewport_ui_cb)(ctx));
        });
        let ctx = Context::default();
        ctx.set_embed_viewports(false);
        let picture = LivePicture::default();
        let frame = |second: bool, draws: bool| {
            let _ = ctx.run(Default::default(), |ctx| {
                if second {
                    ctx.show_viewport_immediate(ViewportId::from_hash_of("call"), Default::default(), |ctx, _| {
                        if draws {
                            drop(picture.drawn(ctx));
                        }
                    });
                }
            });
        };
        frame(false, false);
        frame(false, false);
        for _ in 0..2 {
            frame(true, true);
            assert!(picture.on_screen(&ctx));
        }
        frame(true, false);
        assert!(!picture.on_screen(&ctx));
    }
}
