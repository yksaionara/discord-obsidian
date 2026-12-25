use egui::epaint::Mesh;
use egui::{pos2, Color32, ColorImage, Rect};
use windows::core::PCSTR;
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCompile, D3DStripShader, D3DCOMPILER_STRIP_DEBUG_INFO, D3DCOMPILER_STRIP_REFLECTION_DATA, D3DCOMPILER_STRIP_TEST_BLOBS, D3DCOMPILE_ENABLE_STRICTNESS, D3DCOMPILE_OPTIMIZATION_LEVEL3, D3DCOMPILE_WARNINGS_ARE_ERRORS};
use windows::Win32::Graphics::Direct3D::ID3DBlob;

use super::*;

fn bytes(blob: &ID3DBlob) -> &[u8] {
    // SAFETY: a blob is a pointer to that many bytes, for as long as it lives.
    unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast(), blob.GetBufferSize()) }
}

fn source() -> String {
    include_str!("shader.hlsl").replace("\r\n", "\n")
}

/// `entry` of shader.hlsl, compiled for `target`.
fn compiled(entry: PCSTR, target: PCSTR) -> Vec<u8> {
    let source = source();
    let flags = D3DCOMPILE_OPTIMIZATION_LEVEL3 | D3DCOMPILE_ENABLE_STRICTNESS | D3DCOMPILE_WARNINGS_ARE_ERRORS;
    let strip = D3DCOMPILER_STRIP_REFLECTION_DATA.0 | D3DCOMPILER_STRIP_DEBUG_INFO.0 | D3DCOMPILER_STRIP_TEST_BLOBS.0;
    let (mut code, mut errors) = (None, None);
    // SAFETY: `source` and what is made outlive the calls.
    unsafe {
        let made = D3DCompile(source.as_ptr().cast(), source.len(), None, None, None, entry, target, flags, 0, &mut code, Some(&mut errors));
        if let Some(errors) = errors {
            panic!("{}", String::from_utf8_lossy(bytes(&errors)));
        }
        made.expect("shader.hlsl doesn't compile");
        let code = code.unwrap();
        bytes(&D3DStripShader(code.GetBufferPointer(), code.GetBufferSize(), strip as u32).unwrap()).to_vec()
    }
}

/// shader.hlsl compiles, and is what the compiled shaders were made from. (What
/// comes out of it may differ a little from one Windows to the next.)
#[test]
fn shaders() {
    let vertex = compiled(s!("vertex"), s!("vs_4_0"));
    let pixel = compiled(s!("pixel"), s!("ps_4_0"));
    // (FNV-1a.)
    let sum = source().bytes().fold(0xcbf2_9ce4_8422_2325_u64, |sum, byte| (sum ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3));
    if std::env::var_os("RUSTCORD_WRITE_SHADERS").is_some() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        std::fs::write(src.join("vertex.cso"), &vertex).unwrap();
        std::fs::write(src.join("pixel.cso"), &pixel).unwrap();
        std::fs::write(src.join("shader.sum"), format!("{sum:016x}\n")).unwrap();
        return;
    }
    assert_eq!(format!("{sum:016x}"), include_str!("shader.sum").trim(), "shader.hlsl changed: compile it again as it says at its top");
}

/// A surface on a window nobody sees.
fn surface(device: &Device, size: [u32; 2]) -> Surface {
    use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, WINDOW_EX_STYLE, WS_POPUP};
    // SAFETY: a plain call; the window lives until the test's thread ends.
    let window = unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), windows::core::w!("STATIC"), None, WS_POPUP, 0, 0, size[0] as i32, size[1] as i32, None, None, None, None) }.unwrap();
    device.surface(window.0 as isize, size).unwrap()
}

/// A quad with one colour, or a texture tinted with it.
fn quad(at: Rect, clip: Rect, texture: TextureId, color: Color32) -> ClippedPrimitive {
    let mut mesh = Mesh::with_texture(texture);
    mesh.add_rect_with_uv(at, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), color);
    ClippedPrimitive { clip_rect: clip, primitive: Primitive::Mesh(mesh) }
}

fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect::from_min_size(pos2(x, y), egui::vec2(w, h))
}

/// What is drawn is where and as egui wants it: in points, over what is there,
/// cut to its clip rectangle, with the texture's own pixels.
#[test]
fn a_frame() {
    // (GitHub's machines have no graphics card, but Windows' stand-in.)
    let mut painter = Painter::new(Device::new().unwrap()).unwrap();
    let size = [40, 20];
    let mut surface = surface(&painter.device, size);
    let picture = TextureId::User(1);
    let colors = [Color32::from_rgb(10, 200, 30), Color32::from_rgb(1, 2, 3), Color32::from_rgb(250, 128, 90), Color32::WHITE];
    let image = |size: [usize; 2], pixels: &[Color32]| ImageData::Color(std::sync::Arc::new(ColorImage { size, pixels: pixels.to_vec() }));
    painter.set_texture(picture, &ImageDelta { image: image([2, 2], &colors), options: TextureOptions::NEAREST, pos: None });
    // One of its pixels changes later.
    painter.set_texture(picture, &ImageDelta { image: image([1, 1], &[Color32::from_rgb(77, 88, 99)]), options: TextureOptions::NEAREST, pos: Some([1, 0]) });

    let everywhere = rect(0.0, 0.0, 20.0, 10.0);
    let frame = [
        // Two pixels per point: the texture's pixels are four wide here.
        quad(rect(1.0, 1.0, 4.0, 4.0), everywhere, picture, Color32::WHITE),
        // Cut in half.
        quad(rect(10.0, 0.0, 4.0, 4.0), rect(10.0, 0.0, 2.0, 4.0), picture, Color32::WHITE),
        // Half see-through, over the background.
        quad(rect(1.0, 6.0, 2.0, 2.0), everywhere, picture, Color32::from_rgba_premultiplied(0, 0, 0, 128)),
    ];
    // The same again after the window grew.
    for size in [size, [60, 30]] {
        painter.paint(&mut surface, size, 2.0, [1.0, 0.0, 0.0, 1.0], &frame);
        let drawn = painter.read(&surface).unwrap();
        assert_eq!(drawn.size, size.map(|side| side as usize));
        let near = |x: usize, y: usize, wanted: Color32| {
            let got = drawn[(x, y)];
            let off = got.to_array().iter().zip(wanted.to_array()).map(|(a, b)| a.abs_diff(b)).max().unwrap();
            assert!(off <= 1, "{got:?} at {x}, {y} instead of {wanted:?}");
        };
        near(0, 0, Color32::RED);
        near(2, 2, colors[0]);
        near(5, 5, colors[0]);
        near(6, 5, Color32::from_rgb(77, 88, 99));
        near(5, 6, colors[2]);
        near(9, 9, colors[3]);
        near(10, 9, Color32::RED);
        near(23, 1, colors[0]);
        near(24, 1, Color32::RED);
        near(3, 13, Color32::from_rgb(127, 0, 0));
        assert_eq!(surface.present(), Presented::Shown);
    }
}

/// A frame of a video, in the format it was decoded into, has the colours it
/// would have on a renderer that only takes those.
#[test]
fn a_video() {
    let mut painter = Painter::new(Device::new().unwrap()).unwrap();
    let size = [16, 8];
    let mut window = surface(&painter.device, size);
    let everywhere = rect(0.0, 0.0, 16.0, 8.0);
    let video = |first: u8, size: [usize; 2]| {
        let [width, height] = size;
        let brightness = (0..width * height).map(|i| (i * 7) as u8 ^ first);
        // Each pair of rows has one colour, so filtering finds nothing to mix.
        let chroma = (0..height / 2).flat_map(|row| [(row * 60) as u8 ^ first, 255 - (row * 50) as u8]).flat_map(|c| [c]).collect::<Vec<_>>();
        let chroma = chroma.chunks(2).flat_map(|pair| pair.repeat(width / 2)).collect::<Vec<_>>();
        VideoImage { size, format: VideoFormat::Nv12(VideoColors::BT601), bytes: std::sync::Arc::new(brightness.chain(chroma).collect()) }
    };
    let options = TextureOptions::NEAREST;
    let set = |painter: &mut Painter, image: ImageData| painter.set_texture(TextureId::User(1), &ImageDelta { image, options, pos: None });
    // Then the next frame, one of another size, and an ordinary picture.
    for (first, size_now) in [(0, [16, 8]), (91, [16, 8]), (91, [8, 4]), (5, [16, 8])] {
        let frame = video(first, size_now);
        set(&mut painter, frame.clone().into());
        let mesh = quad(everywhere, everywhere, TextureId::User(1), Color32::WHITE);
        painter.paint(&mut window, size, 1.0, [0.0, 0.0, 0.0, 1.0], &[mesh]);
        let (drawn, wanted) = (painter.read(&window).unwrap(), frame.to_color_image());
        for (i, got) in drawn.pixels.iter().enumerate() {
            let (x, y) = (i % 16 * size_now[0] / 16, i / 16 * size_now[1] / 8);
            let want = wanted[(x, y)];
            let off = got.to_array().iter().zip(want.to_array()).map(|(a, b)| a.abs_diff(b)).max().unwrap();
            assert!(off <= 1, "{got:?} at {x}, {y} instead of {want:?}");
        }
        set(&mut painter, ImageData::Color(std::sync::Arc::new(ColorImage::new([2, 2], Color32::GOLD))));
        painter.paint_again(&mut window, size, 1.0, [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(painter.read(&window).unwrap()[(3, 3)], Color32::GOLD);
    }
}

/// A frame drawn again shows what its textures hold by then, on the same
/// window only.
#[test]
fn a_frame_again() {
    let mut painter = Painter::new(Device::new().unwrap()).unwrap();
    let size = [8, 8];
    let (mut window, mut other) = (surface(&painter.device, size), surface(&painter.device, size));
    let picture = |painter: &mut Painter, color| {
        let image = ImageData::Color(std::sync::Arc::new(ColorImage::new([2, 2], color)));
        painter.set_texture(TextureId::User(1), &ImageDelta { image, options: TextureOptions::NEAREST, pos: None });
    };
    let black = [0.0, 0.0, 0.0, 1.0];
    assert!(!painter.paint_again(&mut window, size, 1.0, black), "nothing was drawn yet");
    picture(&mut painter, Color32::RED);
    painter.paint(&mut window, size, 1.0, black, &[quad(rect(2.0, 2.0, 4.0, 4.0), rect(0.0, 0.0, 5.0, 8.0), TextureId::User(1), Color32::WHITE)]);
    let seen = |painter: &Painter, window: &Surface| {
        let drawn = painter.read(window).unwrap();
        [drawn[(1, 3)], drawn[(3, 3)], drawn[(5, 3)]]
    };
    assert_eq!(seen(&painter, &window), [Color32::BLACK, Color32::RED, Color32::BLACK]);
    assert_eq!(window.present(), Presented::Shown);
    picture(&mut painter, Color32::GREEN);
    assert!(painter.paint_again(&mut window, size, 1.0, black));
    assert_eq!(seen(&painter, &window), [Color32::BLACK, Color32::GREEN, Color32::BLACK]);

    assert!(!painter.paint_again(&mut other, size, 1.0, black));
    assert!(!painter.paint_again(&mut window, size, 2.0, black));
    painter.paint(&mut other, size, 1.0, black, &[]);
    assert!(!painter.paint_again(&mut window, size, 1.0, black), "the other window's frame came after");
}

/// A rounded rectangle worked out by the pixel shader.
#[test]
fn a_rounded_rectangle() {
    let mut painter = Painter::new(Device::new().unwrap()).unwrap();
    let mut surface = surface(&painter.device, [40, 40]);
    let white = ImageData::Color(std::sync::Arc::new(ColorImage::new([1, 1], Color32::WHITE)));
    painter.set_texture(TextureId::User(1), &ImageDelta { image: white, options: TextureOptions::LINEAR, pos: None });
    // 20 by 20 with corners of 10 (a circle), on a quad a pixel wider all round.
    let at = rect(9.0, 9.0, 22.0, 22.0);
    let mut circle = quad(at, rect(0.0, 0.0, 40.0, 40.0), TextureId::User(1), Color32::WHITE);
    let Primitive::Mesh(mesh) = &mut circle.primitive else { unreachable!() };
    for vertex in &mut mesh.vertices {
        let (right, down) = ((vertex.pos.x > at.center().x) as u16, (vertex.pos.y > at.center().y) as u16);
        vertex.shape = GpuShape { extent: at.size() / 2.0, radius: 160, code: GpuShape::KIND_FILL | right << 2 | down << 3 };
    }
    painter.paint(&mut surface, [40, 40], 1.0, [0.0, 0.0, 0.0, 1.0], &[circle]);
    let drawn = painter.read(&surface).unwrap();
    let covered: f32 = drawn.pixels.iter().map(|p| p.r() as f32 / 255.0).sum();
    let circle = std::f32::consts::PI * 100.0;
    assert!((covered - circle).abs() < 1.5, "{covered} pixels are covered, not {circle}");
    assert_eq!((drawn[(20, 20)], drawn[(11, 11)], drawn[(11, 20)], drawn[(9, 20)]), (Color32::WHITE, Color32::BLACK, Color32::WHITE, Color32::BLACK));
}

/// A glyph from the font texture looks the same on every row, also the
/// topmost ones of the texture (whose neighbours aren't glyphs) and on odd
/// rows (cards work on two at a time).
#[test]
fn a_glyph() {
    let mut painter = Painter::new(Device::new().unwrap()).unwrap();
    let mut surface = surface(&painter.device, [20, 20]);
    // Two pixels wide, three texels each, with a stem of four texels.
    let start = TextureAtlas::GLYPH_START_Y;
    let mut font = egui::FontImage::new([32, start + 8]);
    for (y, x) in (start..start + 4).flat_map(|y| (4..8).map(move |x| (y, x))) {
        font.set((x, y), 1.0);
    }
    let [w, h] = font.size.map(|side| side as f32);
    painter.set_texture(TextureId::default(), &ImageDelta { image: ImageData::Font(font), options: TextureOptions::LINEAR, pos: None });
    let glyph = |x: f32, y: f32| {
        let mut mesh = Mesh::with_texture(TextureId::default());
        mesh.add_rect_with_uv(rect(x, y, 4.0, 4.0), Rect::from_min_max(pos2(0.0, start as f32 / h), pos2(12.0 / w, (start + 4) as f32 / h)), Color32::WHITE);
        ClippedPrimitive { clip_rect: rect(0.0, 0.0, 20.0, 20.0), primitive: Primitive::Mesh(mesh) }
    };
    painter.paint(&mut surface, [20, 20], 1.0, [0.0, 0.0, 0.0, 1.0], &[glyph(2.0, 2.0), glyph(11.0, 11.0)]);
    let drawn = painter.read(&surface).unwrap();
    for at in [2, 11] {
        for y in at..at + 4 {
            // (Two thirds of the pixels in the middle: 255 * (2 / 3) ^ 0.4,
            // give or take the dithering.)
            let row = [0, 1, 2, 3].map(|x| drawn[(at + x, y)].g());
            assert!(row[0] == 0 && row[3] == 0 && row[1].abs_diff(217) <= 1 && row[2].abs_diff(217) <= 1, "row {y}: {row:?}");
        }
    }
}

#[test]
fn clip_rectangles_stay_in_the_window() {
    let to = |clip| {
        let r = scissor([100, 50], 1.5, clip);
        (r.left, r.top, r.right, r.bottom)
    };
    assert_eq!(to(rect(10.0, 10.0, 10.0, 10.0)), (15, 15, 30, 30));
    assert_eq!(to(Rect::EVERYTHING), (0, 0, 100, 50));
    assert_eq!(to(rect(-20.0, -20.0, 5.0, 500.0)), (0, 0, 0, 50));
    // Upside down, as egui's "nothing" is.
    assert_eq!(to(Rect::NOTHING), (100, 50, 100, 50));
}
