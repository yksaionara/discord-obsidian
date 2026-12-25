//! Note that this file contains code very similar to [`super::wgpu_integration`].
//! When making changes to one you often also want to apply it to the other.
//!
//! This is also very complex code, and not very pretty.
//! There is a bunch of improvements we could do,
//! like removing a bunch of `unwraps`.

#![allow(clippy::undocumented_unsafe_blocks)]

use std::{cell::RefCell, rc::Rc, sync::Arc, time::Instant};

use egui_winit::ActionRequested;
use winit::{
    event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy},
    window::{Window, WindowId},
};

use ahash::{HashMap, HashSet};
use egui::{
    DeferredViewportUiCallback, ImmediateViewport, ViewportBuilder, ViewportClass, ViewportId,
    ViewportIdMap, ViewportIdPair, ViewportInfo, ViewportOutput,
};
#[cfg(feature = "accesskit")]
use egui_winit::accesskit_winit;

use crate::{
    native::epi_integration::EpiIntegration, App, AppCreator, CreationContext, NativeOptions,
    Result, Storage,
};

use super::{
    epi_integration, event_loop_context,
    graphics::{Graphics, Painter, Surface},
    meshes::Meshes,
    pointer,
    winit_integration::{create_egui_context, EventResult, UserEvent, WinitApp},
};

// ----------------------------------------------------------------------------
// Types:

pub struct GlowWinitApp<'app> {
    repaint_proxy: Arc<egui::mutex::Mutex<EventLoopProxy<UserEvent>>>,
    app_name: String,
    native_options: NativeOptions,
    running: Option<GlowWinitRunning<'app>>,

    // Note that since this `AppCreator` is FnOnce we are currently unable to support
    // re-initializing the `GlowWinitRunning` state on Android if the application
    // suspends and resumes.
    app_creator: Option<AppCreator<'app>>,
}

/// State that is initialized when the application is first starts running via
/// a Resumed event. On Android this ensures that any graphics state is only
/// initialized once the application has an associated `SurfaceView`.
struct GlowWinitRunning<'app> {
    integration: EpiIntegration,
    app: Box<dyn 'app + App>,

    // These needs to be shared with the immediate viewport renderer, hence the Rc/Arc/RefCells:
    glutin: Rc<RefCell<GlutinWindowContext>>,

    // NOTE: one painter shared by all viewports.
    painter: Rc<RefCell<Painter>>,

    /// RustCord: what each viewport last presented (see [`OnScreen`]).
    on_screen: ViewportIdMap<OnScreen>,

    /// RustCord: when each viewport's next frame may start (see [`Pace`]).
    pace: ViewportIdMap<Pace>,

    /// RustCord: the display's frame interval, and when it was looked up.
    display: Option<(Instant, std::time::Duration)>,

    /// RustCord: why each viewport's next frame is wanted (see [`pointer`]).
    wake: ViewportIdMap<pointer::Wake>,

    /// RustCord: until when a move of the pointer is nothing to wake up for.
    quiet: Option<Instant>,

    /// RustCord: what screen readers are told (see [`Reader`]).
    #[cfg(feature = "accesskit")]
    reader: Reader,
}

/// RustCord: egui describes every widget to screen readers in every frame,
/// once some program has asked for that. It needn't be a screen reader: much
/// that looks at other programs' windows asks, and it never ends then. While
/// only the pointer moves or something is animated, a description a few times
/// a second does as well.
#[cfg(feature = "accesskit")]
#[derive(Default)]
struct Reader {
    /// Some program has asked.
    on: bool,

    /// When it was last told.
    told: Option<Instant>,

    /// The window has changed since.
    stale: bool,
}

#[cfg(feature = "accesskit")]
impl Reader {
    const EVERY: std::time::Duration = std::time::Duration::from_millis(100);
}

/// RustCord: the refresh rate (Hz) frames are paced to; 0, the default, uses
/// the window's monitor's. A test aid: a test window on a 60 Hz screen can
/// stand in for one on a faster screen.
pub static DISPLAY_HZ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// RustCord: frames are paced to the display. The pointer's every move (500 or
/// 1000 a second) would otherwise run the UI, where the display only shows a
/// new frame every few ms. And a drawn frame made as soon as the last one was
/// presented waits for the display inside the driver, which some (NVIDIA) do
/// by spinning a core for most of the frame: so a drawn frame's successor
/// starts only its usual work, plus a margin, before the display wants it.
/// That also shows input a little sooner than a frame made early would.
#[derive(Clone, Copy)]
struct Pace {
    /// When the next frame may start.
    next: Instant,

    /// When the next one may that only shows new pictures (see
    /// [`epi::App::show_pictures`]).
    pictures: Instant,

    /// The recent longest work of a drawn frame, waits for the display not
    /// counted; it shrinks a little with every frame.
    work: std::time::Duration,
}

impl Pace {
    /// A frame was just shown, on a display that takes one every `interval`.
    fn shown(&mut self, interval: std::time::Duration) {
        let now = Instant::now();
        let lead = self.work * 5 / 4 + std::time::Duration::from_micros(1500);
        self.next = now + interval.saturating_sub(lead);
        // Pictures that come one shortly after the other (two streams', say)
        // are shown together. Sooner than the display's next frame, so that
        // one that came late doesn't hold up all those after it.
        self.pictures = now + interval.max(std::time::Duration::from_millis(8)) * 3 / 4;
    }
}

/// RustCord: the last frame a viewport presented. A new frame that would look
/// exactly the same (same shapes, no texture changes, same window) is not
/// tessellated, drawn or presented again: moving the pointer over things that
/// don't react to it, and the raw mouse motion egui wakes up for, would
/// otherwise redraw the whole window at the display's refresh rate.
struct OnScreen {
    look: Look,
    meshes: Meshes,
    at: Instant,
    /// What it shows textures of, in the main window: only while it has them
    /// all can it be drawn again (see [`epi::App::show_pictures`]).
    textures: Option<Vec<egui::TextureId>>,
    /// Something happened to the window since that egui knows nothing of: the
    /// next frame is drawn however alike.
    outdated: bool,
    /// Nobody sees the window, and the painter knows (see `Painter::rest`).
    resting: bool,
}

/// RustCord: what decides a frame's pixels besides its shapes.
#[derive(PartialEq)]
struct Look {
    size: [u32; 2],
    pixels_per_point: f32,
    clear_color: [f32; 4],
    /// Shown and not minimized: a window coming back may have lost its pixels.
    shown: bool,
    /// How glyphs are antialiased (set by the app, read by the painter).
    text_lcd: u8,
    /// Which emoji pictures the tessellator gets (see `epaint::emoji::generation`).
    emoji_pictures: u64,
}

impl OnScreen {
    /// However alike, a frame is presented again at least this often, so a
    /// window that lost its pixels some way not seen here gets them back.
    const MAX_AGE: std::time::Duration = std::time::Duration::from_secs(1);

    fn shows(&self, look: &Look, shapes: &[egui::epaint::ClippedShape]) -> bool {
        !self.outdated
            && self.look == *look
            && self.at.elapsed() < Self::MAX_AGE
            && self.meshes.shows(shapes)
    }

    /// Whether any of these changes shows.
    fn shows_any(&self, textures: &egui::TexturesDelta) -> bool {
        self.textures
            .as_ref()
            .is_some_and(|shown| textures.set.iter().any(|(id, _)| shown.contains(id)))
    }

    /// Whether it may show one of these.
    fn may_show(&self, textures: &[egui::TextureId]) -> bool {
        !textures.is_empty()
            && self
                .textures
                .as_ref()
                .is_none_or(|shown| textures.iter().any(|id| shown.contains(id)))
    }

    /// Whether it could be drawn again once these textures are gone.
    fn does_without(&self, gone: &[egui::TextureId]) -> bool {
        self.textures
            .as_ref()
            .is_some_and(|shown| gone.iter().all(|id| !shown.contains(id)))
    }

    /// Whether new pictures can go into it as it is, if anyone sees it.
    fn takes_pictures(&self) -> bool {
        !self.look.shown || !self.outdated && self.textures.is_some()
    }

    /// Another window's frame changed or freed these.
    fn note_changed(&mut self, textures: &egui::TexturesDelta) {
        self.outdated |= self.shows_any(textures);
        if !self.does_without(&textures.free) {
            self.textures = None;
        }
    }
}

/// Every texture these show.
fn textures_of(primitives: &[egui::ClippedPrimitive]) -> Vec<egui::TextureId> {
    let mut all = Vec::new();
    for p in primitives {
        if let egui::epaint::Primitive::Mesh(mesh) = &p.primitive {
            if all.last() != Some(&mesh.texture_id) && !all.contains(&mesh.texture_id) {
                all.push(mesh.texture_id);
            }
        }
    }
    all
}

/// This struct will contain both persistent and temporary glutin state.
///
/// RustCord: or Direct3D's (see [`Graphics`]), where most of this is simpler.
///
/// Platform Quirks:
/// * Microsoft Windows: requires that we create a window before opengl context.
/// * Android: window and surface should be destroyed when we receive a suspend event. recreate on resume event.
///
/// winit guarantees that we will get a Resumed event on startup on all platforms.
/// * Before Resumed event: `gl_config`, `gl_context` can be created at any time. on windows, a window must be created to get `gl_context`.
/// * Resumed: `gl_surface` will be created here. `window` will be re-created here for android.
/// * Suspended: on android, we drop window + surface.  on other platforms, we don't get Suspended event.
///
/// The setup is divided between the `new` fn and `on_resume` fn. we can just assume that `on_resume` is a continuation of
/// `new` fn on all platforms. only on android, do we get multiple resumed events because app can be suspended.
struct GlutinWindowContext {
    egui_ctx: egui::Context,

    graphics: Graphics,

    max_texture_side: Option<usize>,

    viewports: ViewportIdMap<Viewport>,
    viewport_from_window: HashMap<WindowId, ViewportId>,
    window_from_viewport: ViewportIdMap<WindowId>,

    focused_viewport: Option<ViewportId>,

    /// RustCord: the textures that immediate viewports' frames have changed or
    /// freed since the main window's last one, which hears nothing of it:
    /// egui tells the window whose frame ends first of every change, whoever
    /// made it.
    changed_textures: Vec<egui::TextureId>,

    /// RustCord: an immediate viewport found the graphics card gone.
    card_lost: bool,
}

struct Viewport {
    ids: ViewportIdPair,
    class: ViewportClass,
    builder: ViewportBuilder,
    deferred_commands: Vec<egui::viewport::ViewportCommand>,
    info: ViewportInfo,
    actions_requested: HashSet<egui_winit::ActionRequested>,

    /// The user-callback that shows the ui.
    /// None for immediate viewports.
    viewport_ui_cb: Option<Arc<DeferredViewportUiCallback>>,

    // These three live and die together.
    // TODO(emilk): clump them together into one struct!
    surface: Option<Surface>,
    window: Option<Arc<Window>>,
    egui_winit: Option<egui_winit::State>,

    /// RustCord: what an immediate viewport last presented. (The others' is in
    /// [`GlowWinitRunning::on_screen`].)
    last: Option<OnScreen>,
}

// ----------------------------------------------------------------------------

impl<'app> GlowWinitApp<'app> {
    pub fn new(
        event_loop: &EventLoop<UserEvent>,
        app_name: &str,
        native_options: NativeOptions,
        app_creator: AppCreator<'app>,
    ) -> Self {
        crate::profile_function!();
        Self {
            repaint_proxy: Arc::new(egui::mutex::Mutex::new(event_loop.create_proxy())),
            app_name: app_name.to_owned(),
            native_options,
            running: None,
            app_creator: Some(app_creator),
        }
    }

    /// RustCord: where Direct3D can't draw the main window, OpenGL gets to try.
    fn create_windowed_context(
        egui_ctx: &egui::Context,
        event_loop: &ActiveEventLoop,
        storage: Option<&dyn Storage>,
        native_options: &mut NativeOptions,
    ) -> Result<(GlutinWindowContext, Painter)> {
        let made = Self::try_windowed_context(egui_ctx, event_loop, storage, native_options);
        #[cfg(target_os = "windows")]
        if let Err(why) = &made {
            if !super::graphics::OPENGL.swap(true, std::sync::atomic::Ordering::Relaxed) {
                log::warn!("no Direct3D 11, so OpenGL draws the windows: {why}");
                return Self::try_windowed_context(egui_ctx, event_loop, storage, native_options);
            }
        }
        made
    }

    fn try_windowed_context(
        egui_ctx: &egui::Context,
        event_loop: &ActiveEventLoop,
        storage: Option<&dyn Storage>,
        native_options: &mut NativeOptions,
    ) -> Result<(GlutinWindowContext, Painter)> {
        crate::profile_function!();

        let window_settings = epi_integration::load_window_settings(storage);

        let winit_window_builder = epi_integration::viewport_builder(
            egui_ctx.zoom_factor(),
            event_loop,
            native_options,
            window_settings,
        )
        .with_visible(false); // Start hidden until we render the first frame to fix white flash on startup (https://github.com/emilk/egui/pull/3631)

        let mut glutin_window_context =
            GlutinWindowContext::new(egui_ctx, winit_window_builder, native_options, event_loop)?;

        // Creates the window - must come before we create our glow context
        glutin_window_context.initialize_window(ViewportId::ROOT, event_loop)?;

        {
            let viewport = &glutin_window_context.viewports[&ViewportId::ROOT];
            let window = viewport.window.as_ref().unwrap(); // Can't fail - we just called `initialize_all_viewports`
            epi_integration::apply_window_settings(window, window_settings);
        }

        let painter = Painter::new(&glutin_window_context.graphics, native_options)?;

        Ok((glutin_window_context, painter))
    }

    fn init_run_state(
        &mut self,
        event_loop: &ActiveEventLoop,
    ) -> Result<&mut GlowWinitRunning<'app>> {
        crate::profile_function!();

        let storage = if let Some(file) = &self.native_options.persistence_path {
            epi_integration::create_storage_with_file(file)
        } else {
            epi_integration::create_storage(
                self.native_options
                    .viewport
                    .app_id
                    .as_ref()
                    .unwrap_or(&self.app_name),
            )
        };

        let egui_ctx = create_egui_context(storage.as_deref());

        let (mut glutin, painter) = Self::create_windowed_context(
            &egui_ctx,
            event_loop,
            storage.as_deref(),
            &mut self.native_options,
        )?;
        let gl = painter.gl().cloned();

        let max_texture_side = painter.max_texture_side();
        glutin.max_texture_side = Some(max_texture_side);
        for viewport in glutin.viewports.values_mut() {
            if let Some(egui_winit) = viewport.egui_winit.as_mut() {
                egui_winit.set_max_texture_side(max_texture_side);
            }
        }

        let painter = Rc::new(RefCell::new(painter));

        let integration = EpiIntegration::new(
            egui_ctx,
            &glutin.window(ViewportId::ROOT),
            &self.app_name,
            &self.native_options,
            storage,
            gl.clone(),
            // (RustCord has no textures of its own making.)
            None,
            #[cfg(feature = "wgpu")]
            None,
        );

        {
            let event_loop_proxy = self.repaint_proxy.clone();
            integration
                .egui_ctx
                .set_request_repaint_callback(move |info| {
                    log::trace!("request_repaint_callback: {info:?}");
                    // RustCord: `run_ui_and_paint` decides about this one.
                    if pointer::asked(info.delay) {
                        return;
                    }
                    let when = pointer::wanted(info.delay);
                    let cumulative_pass_nr = info.current_cumulative_pass_nr;
                    event_loop_proxy
                        .lock()
                        .send_event(UserEvent::RequestRepaint {
                            viewport_id: info.viewport_id,
                            when,
                            cumulative_pass_nr,
                        })
                        .ok();
                });
        }

        #[cfg(feature = "accesskit")]
        {
            let event_loop_proxy = self.repaint_proxy.lock().clone();
            let viewport = glutin.viewports.get_mut(&ViewportId::ROOT).unwrap(); // we always have a root
            if let Viewport {
                window: Some(window),
                egui_winit: Some(egui_winit),
                ..
            } = viewport
            {
                egui_winit.init_accesskit(window, event_loop_proxy);
            }
        }

        if self
            .native_options
            .viewport
            .mouse_passthrough
            .unwrap_or(false)
        {
            if let Err(err) = glutin.window(ViewportId::ROOT).set_cursor_hittest(false) {
                log::warn!("set_cursor_hittest(false) failed: {err}");
            }
        }

        let app_creator = std::mem::take(&mut self.app_creator)
            .expect("Single-use AppCreator has unexpectedly already been taken");

        let app: Box<dyn 'app + App> = {
            // Use latest raw_window_handle for eframe compatibility
            use raw_window_handle::{HasDisplayHandle as _, HasWindowHandle as _};

            let get_proc_address = |addr: &_| glutin.graphics.get_proc_address(addr);
            let window = glutin.window(ViewportId::ROOT);
            let cc = CreationContext {
                egui_ctx: integration.egui_ctx.clone(),
                integration_info: integration.frame.info().clone(),
                storage: integration.frame.storage(),
                get_proc_address: gl.is_some().then_some(&get_proc_address),
                gl,
                #[cfg(feature = "wgpu")]
                wgpu_render_state: None,
                raw_display_handle: window.display_handle().map(|h| h.as_raw()),
                raw_window_handle: window.window_handle().map(|h| h.as_raw()),
            };
            crate::profile_scope!("app_creator");
            app_creator(&cc).map_err(crate::Error::AppCreation)?
        };

        let glutin = Rc::new(RefCell::new(glutin));

        {
            // Create weak pointers so that we don't keep
            // state alive for too long.
            let glutin = Rc::downgrade(&glutin);
            let painter = Rc::downgrade(&painter);
            let beginning = integration.beginning;

            egui::Context::set_immediate_viewport_renderer(move |egui_ctx, immediate_viewport| {
                if let (Some(glutin), Some(painter)) = (glutin.upgrade(), painter.upgrade()) {
                    render_immediate_viewport(
                        egui_ctx,
                        &glutin,
                        &painter,
                        beginning,
                        immediate_viewport,
                    );
                } else {
                    log::warn!("render_sync_callback called after window closed");
                }
            });
        }

        Ok(self.running.insert(GlowWinitRunning {
            glutin,
            painter,
            integration,
            app,
            on_screen: Default::default(),
            pace: Default::default(),
            display: None,
            wake: Default::default(),
            quiet: None,
            #[cfg(feature = "accesskit")]
            reader: Reader::default(),
        }))
    }
}

impl<'app> WinitApp for GlowWinitApp<'app> {
    fn egui_ctx(&self) -> Option<&egui::Context> {
        self.running.as_ref().map(|r| &r.integration.egui_ctx)
    }

    fn window(&self, window_id: WindowId) -> Option<Arc<Window>> {
        let running = self.running.as_ref()?;
        let glutin = running.glutin.borrow();
        let viewport_id = *glutin.viewport_from_window.get(&window_id)?;
        let window = glutin.viewports.get(&viewport_id)?.window.as_ref()?;
        // RustCord: run.rs requests redraws here. A minimized or hidden
        // root may never receive RedrawRequested. Let its immediate window
        // drive the same update, including repaints requested by decoders.
        if viewport_id == ViewportId::ROOT && glutin.viewports.len() > 1
            && (window.is_minimized() == Some(true) || window.is_visible() == Some(false))
        {
            if let Some(child) = glutin.viewports.values().find(|v| v.ids.this != ViewportId::ROOT && v.viewport_ui_cb.is_none()) {
                if let Some(child) = &child.window {
                    return Some(child.clone());
                }
            }
        }
        Some(window.clone())
    }

    fn window_id_from_viewport_id(&self, id: ViewportId) -> Option<WindowId> {
        self.running
            .as_ref()
            .and_then(|r| r.glutin.borrow().window_from_viewport.get(&id).copied())
    }

    fn repaint_requested(&mut self, id: ViewportId, when: Instant) {
        if let Some(running) = &mut self.running {
            running.wake(id).at(when);
        }
    }

    fn new_picture(&mut self) -> EventResult {
        match &mut self.running {
            Some(running) => running.new_picture(),
            None => EventResult::Wait,
        }
    }

    fn can_wait(&self, window_id: WindowId, now: Instant) -> Option<Instant> {
        let running = self.running.as_ref()?;
        running.can_wait(running.drawn_by(window_id)?, now)
    }

    fn quiet_until(&self) -> Option<Instant> {
        self.running.as_ref().and_then(|r| r.quiet)
    }

    fn save_and_destroy(&mut self) {
        if let Some(mut running) = self.running.take() {
            crate::profile_function!();

            running.integration.save(
                running.app.as_mut(),
                Some(&running.glutin.borrow().window(ViewportId::ROOT)),
            );
            running
                .app
                .on_exit(running.painter.borrow().gl().map(|gl| &**gl));
            running.painter.borrow_mut().destroy();
        }
    }

    fn run_ui_and_paint(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
    ) -> Result<EventResult> {
        if let Some(running) = &mut self.running {
            running.run_ui_and_paint(event_loop, window_id)
        } else {
            Ok(EventResult::Wait)
        }
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) -> crate::Result<EventResult> {
        log::debug!("Event::Resumed");

        let running = if let Some(running) = &mut self.running {
            // Not the first resume event. Create all outstanding windows.
            running
                .glutin
                .borrow_mut()
                .initialize_all_windows(event_loop);
            running
        } else {
            // First resume event. Create our root window etc.
            self.init_run_state(event_loop)?
        };
        let window_id = running.glutin.borrow().window_from_viewport[&ViewportId::ROOT];
        Ok(EventResult::RepaintNow(window_id))
    }

    fn suspended(&mut self, _: &ActiveEventLoop) -> crate::Result<EventResult> {
        if let Some(running) = &mut self.running {
            running.glutin.borrow_mut().on_suspend()?;
        }
        Ok(EventResult::Wait)
    }

    fn device_event(
        &mut self,
        _: &ActiveEventLoop,
        _: winit::event::DeviceId,
        event: winit::event::DeviceEvent,
    ) -> crate::Result<EventResult> {
        if let winit::event::DeviceEvent::MouseMotion { delta } = event {
            if let Some(running) = &mut self.running {
                let mut glutin = running.glutin.borrow_mut();
                if let Some(viewport) = glutin
                    .focused_viewport
                    .and_then(|viewport| glutin.viewports.get_mut(&viewport))
                {
                    // RustCord: raw motion is passed on but wakes no frame. It
                    // comes for every move of the mouse anywhere on screen while
                    // the window has focus, and nothing on screen depends on it;
                    // over the window, the pointer's own moves wake frames.
                    if let Some(egui_winit) = viewport.egui_winit.as_mut() {
                        egui_winit.on_mouse_motion(delta);
                    }
                }
            }
        }

        Ok(EventResult::Wait)
    }

    fn window_event(
        &mut self,
        _: &ActiveEventLoop,
        window_id: WindowId,
        event: winit::event::WindowEvent,
    ) -> Result<EventResult> {
        if let Some(running) = &mut self.running {
            Ok(running.on_window_event(window_id, &event))
        } else {
            Ok(EventResult::Wait)
        }
    }

    #[cfg(feature = "accesskit")]
    fn on_accesskit_event(&mut self, event: accesskit_winit::Event) -> crate::Result<EventResult> {
        use super::winit_integration;

        if let Some(running) = &mut self.running {
            // RustCord: what a screen reader does is input, and the first
            // description isn't kept waiting.
            running.wake(ViewportId::ROOT).input = true;
            match event.window_event {
                accesskit_winit::WindowEvent::InitialTreeRequested => running.reader.on = true,
                accesskit_winit::WindowEvent::AccessibilityDeactivated => running.reader.on = false,
                accesskit_winit::WindowEvent::ActionRequested(_) => {}
            }

            let mut glutin = running.glutin.borrow_mut();
            if let Some(viewport_id) = glutin.viewport_from_window.get(&event.window_id).copied() {
                if let Some(viewport) = glutin.viewports.get_mut(&viewport_id) {
                    if let Some(egui_winit) = &mut viewport.egui_winit {
                        return Ok(winit_integration::on_accesskit_window_event(
                            egui_winit,
                            event.window_id,
                            &event.window_event,
                        ));
                    }
                }
            }
        }

        Ok(EventResult::Wait)
    }
}

impl<'app> GlowWinitRunning<'app> {
    fn run_ui_and_paint(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
    ) -> Result<EventResult> {
        crate::profile_function!();

        let Some(viewport_id) = self.drawn_by(window_id) else {
            return Ok(EventResult::Wait);
        };

        // RustCord: see [`Pace`], [`pointer`] and [`epi::App::pictures_due`].
        let started = Instant::now();
        if let Some(until) = self.can_wait(viewport_id, started) {
            return Ok(EventResult::RepaintAt(window_id, until));
        }
        if self.only_pictures(viewport_id, started) {
            return self.show_pictures(window_id, started);
        }
        let interval = self.frame_interval(viewport_id);
        let touched = self.touched(viewport_id);
        let wake = self.wake(viewport_id);
        let for_pointer = wake.for_pointer(started);
        let new_touch = touched != wake.touched;
        let input = std::mem::take(&mut wake.input);
        wake.app = None;
        wake.pictures = None;
        wake.moved = false;
        wake.last = started;
        pointer::forget_watched();

        // RustCord: see [`Reader`].
        #[cfg(feature = "accesskit")]
        let untold = self.reader.on
            && !input
            && self
                .reader
                .told
                .is_some_and(|told| started.duration_since(told) < Reader::EVERY);
        #[cfg(feature = "accesskit")]
        if untold {
            self.integration.egui_ctx.disable_accesskit();
        }

        #[cfg(feature = "puffin")]
        puffin::GlobalProfiler::lock().new_frame();

        let mut frame_timer = crate::stopwatch::Stopwatch::new();
        frame_timer.start();

        let (raw_input, viewport_ui_cb) = {
            let mut glutin = self.glutin.borrow_mut();
            let egui_ctx = glutin.egui_ctx.clone();
            let Some(viewport) = glutin.viewports.get_mut(&viewport_id) else {
                return Ok(EventResult::Wait);
            };
            let Some(window) = viewport.window.as_ref() else {
                return Ok(EventResult::Wait);
            };
            egui_winit::update_viewport_info(&mut viewport.info, &egui_ctx, window, false);

            let Some(egui_winit) = viewport.egui_winit.as_mut() else {
                return Ok(EventResult::Wait);
            };
            let mut raw_input = egui_winit.take_egui_input(window);
            let viewport_ui_cb = viewport.viewport_ui_cb.clone();

            self.integration.pre_update();

            raw_input.time = Some(self.integration.beginning.elapsed().as_secs_f64());
            raw_input.viewports = glutin
                .viewports
                .iter()
                .map(|(id, viewport)| (*id, viewport.info.clone()))
                .collect();

            (raw_input, viewport_ui_cb)
        };

        let clear_color = self
            .app
            .clear_color(&self.integration.egui_ctx.style().visuals);

        // RustCord: the window is cleared only when a frame is drawn (RustCord
        // paints nothing between the clear colour and egui), so a frame that
        // looks like the one on screen makes no GL calls at all.

        // ------------------------------------------------------------
        // The update function, which could call immediate viewports,
        // so make sure we don't hold any locks here required by the immediate viewports rendeer.

        let full_output =
            self.integration
                .update(self.app.as_mut(), viewport_ui_cb.as_deref(), raw_input);

        #[cfg(feature = "accesskit")]
        if untold {
            self.integration.egui_ctx.enable_accesskit();
        }

        // ------------------------------------------------------------

        let Self {
            integration,
            app,
            glutin,
            painter,
            on_screen,
            pace,
            wake,
            #[cfg(feature = "accesskit")]
            reader,
            ..
        } = self;

        let mut glutin = glutin.borrow_mut();
        let mut painter = painter.borrow_mut();

        if std::mem::take(&mut glutin.card_lost) {
            return Err(crate::Error::GraphicsCardLost);
        }
        let changed_elsewhere = std::mem::take(&mut glutin.changed_textures);

        let egui::FullOutput {
            platform_output,
            textures_delta,
            shapes,
            pixels_per_point,
            viewport_output,
        } = full_output;

        // The last swap can have left the shared context on the child
        // surface, even for several frames if the root hasn't changed.
        if glutin.viewports.len() > viewport_output.len() {
            let GlutinWindowContext { graphics, viewports, .. } = &mut *glutin;
            if let Some(surface) = viewports[&ViewportId::ROOT].surface.as_ref() {
                graphics.make_current(surface);
            }
        }
        glutin.remove_viewports_not_in(&viewport_output);

        let GlutinWindowContext {
            viewports,
            graphics,
            ..
        } = &mut *glutin;

        let has_child = viewport_id == ViewportId::ROOT && viewports.len() > 1;
        let mut child_shown = false;
        let mut one_scale = true;
        for (_, other) in viewports.iter_mut().filter(|(id, _)| **id != viewport_id) {
            if let Some(last) = &mut other.last {
                last.note_changed(&textures_delta);
            }
            let last = other.last.as_ref();
            child_shown |= last.is_none_or(|last| last.look.shown);
            one_scale &= last.is_some_and(|last| last.look.pixels_per_point == pixels_per_point);
        }
        on_screen.retain(|id, _| viewports.contains_key(id));
        pace.retain(|id, _| viewports.contains_key(id));
        wake.retain(|id, _| viewports.contains_key(id));

        let Some(viewport) = viewports.get_mut(&viewport_id) else {
            return Ok(EventResult::Wait);
        };

        viewport.info.events.clear(); // they should have been processed
        let window = viewport.window.clone().unwrap();
        let surface = viewport.surface.as_mut().unwrap();
        let egui_winit = viewport.egui_winit.as_mut().unwrap();

        egui_winit.handle_platform_output(&window, platform_output);

        // RustCord: a frame that looks like the one on screen is not drawn again.
        let screen_size_in_pixels: [u32; 2] = window.inner_size().into();
        let counts = &egui_glow::painter::PAINTED;
        let step = Instant::now();
        let shown = window.is_visible() != Some(false) && window.is_minimized() != Some(true);
        let look = Look {
            size: screen_size_in_pixels,
            pixels_per_point,
            clear_color,
            shown,
            text_lcd: egui_glow::painter::TEXT_LCD.load(std::sync::atomic::Ordering::Relaxed),
            emoji_pictures: egui::epaint::emoji::generation(),
        };
        // Update shared textures without tessellating or swapping a hidden
        // window. Its cached frame goes: it is drawn again when it comes back.
        let mut hidden = false;
        if let Some(last) = on_screen.get_mut(&viewport_id).filter(|_| !shown) {
            hidden = true;
            if !textures_delta.is_empty() {
                graphics.make_current(surface);
                painter.update_textures(&textures_delta);
            }
            last.look.shown = false;
            last.outdated = false;
            last.meshes = Meshes::default();
            last.textures = None;
            if !has_child && !std::mem::replace(&mut last.resting, true) {
                painter.rest();
            }
        }
        let unchanged = hidden || textures_delta.is_empty()
            && !viewport
                .actions_requested
                .contains(&ActionRequested::Screenshot)
            && on_screen.get(&viewport_id).is_some_and(|last| {
                last.shows(&look, &shapes) && !last.may_show(&changed_elsewhere)
            });

        // When something that plays needs a new picture (see
        // [`epi::App::pictures_due`]), if anyone can see it.
        let pictures = if viewport_id == ViewportId::ROOT && (shown || child_shown) {
            app.pictures_due().map(|time| integration.at(time))
        } else {
            None
        };

        if !unchanged {
            egui_glow::painter::PaintCounts::add_time(&counts.check_us, step);
            let step = Instant::now();
            let mut meshes = on_screen
                .remove(&viewport_id)
                .map(|last| last.meshes)
                .unwrap_or_default();
            meshes.update(&integration.egui_ctx, pixels_per_point, one_scale, shapes);
            if viewport_id == ViewportId::ROOT {
                egui::epaint::emoji::asked_for_all();
            }
            egui_glow::painter::PaintCounts::add_time(&counts.tessellate_us, step);
            let last = on_screen.entry(viewport_id).or_insert(OnScreen {
                look,
                at: Instant::now(),
                textures: (viewport_id == ViewportId::ROOT)
                    .then(|| textures_of(meshes.primitives())),
                meshes,
                outdated: false,
                resting: false,
            });

            {
                // We may need to switch contexts again, because of immediate viewports:
                frame_timer.pause();
                graphics.make_current(surface);
                frame_timer.resume();
            }

            let step = Instant::now();
            let painted = painter.paint(
                surface,
                screen_size_in_pixels,
                pixels_per_point,
                clear_color,
                last.meshes.primitives(),
                &textures_delta,
            );
            last.outdated = !painted;
            egui_glow::painter::PaintCounts::add_time(&counts.paint_us, step);
        } else {
            egui_glow::painter::PaintCounts::add_time(&counts.check_us, step);
        }
        if let Some(last) = on_screen.get_mut(&viewport_id) {
            if !last.does_without(&textures_delta.free) {
                last.textures = None;
            }
        }

        {
            for action in viewport.actions_requested.drain() {
                match action {
                    ActionRequested::Screenshot => {
                        let screenshot = painter.read_screen(surface, screen_size_in_pixels);
                        egui_winit
                            .egui_input_mut()
                            .events
                            .push(egui::Event::Screenshot {
                                viewport_id,
                                image: screenshot.into(),
                            });
                    }
                    ActionRequested::Cut => {
                        egui_winit.egui_input_mut().events.push(egui::Event::Cut);
                    }
                    ActionRequested::Copy => {
                        egui_winit.egui_input_mut().events.push(egui::Event::Copy);
                    }
                    ActionRequested::Paste => {
                        if let Some(contents) = egui_winit.clipboard_text() {
                            let contents = contents.replace("\r\n", "\n");
                            if !contents.is_empty() {
                                egui_winit
                                    .egui_input_mut()
                                    .events
                                    .push(egui::Event::Paste(contents));
                            }
                        }
                    }
                }
            }

            integration.post_rendering(&window);
        }

        if !unchanged {
            // vsync - don't count as frame-time:
            frame_timer.pause();
            crate::profile_scope!("swap_buffers");
            let step = Instant::now();
            graphics.present(surface)?;
            egui_glow::painter::PaintCounts::add_time(&egui_glow::painter::PAINTED.swap_us, step);
            frame_timer.resume();
        }

        // RustCord: when the next frame may start (see [`Pace`]).
        let pace = pace.entry(viewport_id).or_insert(Pace {
            next: started,
            pictures: started,
            work: std::time::Duration::ZERO,
        });
        if unchanged {
            pace.next = started + interval;
        } else {
            let work = std::time::Duration::from_secs_f32(frame_timer.total_time_sec());
            pace.work = work.max(pace.work * 15 / 16);
            pace.shown(interval);
        }

        // RustCord: what the next frame may wait for (see [`pointer`]).
        let wake = wake.entry(viewport_id).or_default();
        if for_pointer {
            wake.follows = !unchanged && !new_touch;
        }
        wake.touched =
            pointer::touched(&integration.egui_ctx, viewport_id, egui_winit.pointer_pos());
        if integration.wants_another {
            wake.at(if unchanged && !input && integration.only_moves {
                started + pointer::SETTLE
            } else {
                Instant::now()
            });
        }
        #[cfg(feature = "accesskit")]
        if reader.on {
            if untold {
                reader.stale |= !unchanged;
            } else {
                reader.told = Some(started);
                reader.stale = false;
            }
            if let (true, Some(told)) = (reader.stale, reader.told) {
                wake.at(told + Reader::EVERY);
            }
        }
        wake.pictures = pictures;
        if on_screen.get(&viewport_id).is_some_and(|last| last.outdated) {
            // The driver couldn't draw it: that is worth another try.
            wake.at(Instant::now() + OnScreen::MAX_AGE);
        }
        let next = wake.next();

        // give it time to settle:
        #[cfg(feature = "__screenshot")]
        if integration.egui_ctx.cumulative_pass_nr() == 2 {
            if let Ok(path) = std::env::var("EFRAME_SCREENSHOT_TO") {
                let viewport = glutin.viewport(viewport_id);
                let surface = viewport.surface.as_ref().unwrap();
                save_screenshot_and_exit(&path, &painter, surface, screen_size_in_pixels);
            }
        }

        glutin.handle_viewport_output(event_loop, &integration.egui_ctx, &viewport_output);

        integration.report_frame_time(frame_timer.total_time_sec()); // don't count auto-save time as part of regular frame time

        integration.maybe_autosave(app.as_mut(), Some(&window));

        if !has_child && window.is_minimized() == Some(true) {
            // On Mac, a minimized Window uses up all CPU:
            // https://github.com/emilk/egui/issues/325
            crate::profile_scope!("minimized_sleep");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        if integration.should_close() {
            Ok(EventResult::Exit)
        } else if let Some(next) = next {
            Ok(EventResult::RepaintAt(window_id, next))
        } else {
            Ok(EventResult::Wait)
        }
    }

    /// The viewport whose frames draw this window. An immediate viewport
    /// borrows the app in its parent's update: that one runs directly
    /// instead of queuing another OS redraw.
    fn drawn_by(&self, window_id: WindowId) -> Option<ViewportId> {
        let glutin = self.glutin.borrow();
        let id = glutin.viewport_from_window.get(&window_id)?;
        let viewport = glutin.viewports.get(id)?;
        Some(if *id != ViewportId::ROOT && viewport.viewport_ui_cb.is_none() {
            viewport.ids.parent
        } else {
            *id
        })
    }

    /// RustCord: see [`super::winit_integration::new_picture`].
    fn new_picture(&mut self) -> EventResult {
        let glutin = self.glutin.borrow();
        let Some(&window_id) = glutin.window_from_viewport.get(&ViewportId::ROOT) else {
            return EventResult::Wait;
        };
        drop(glutin);
        let now = Instant::now();
        let takes_pictures = self.takes_pictures();
        let wake = self.wake.entry(ViewportId::ROOT).or_default();
        match takes_pictures {
            // Nobody can see it. The frame that brings a window back, or the
            // next one the app wants, has the newest.
            None => return EventResult::Wait,
            Some(true) => wake.pictures = Some(wake.pictures.map_or(now, |at| at.min(now))),
            Some(false) => wake.at(now),
        }
        EventResult::RepaintAt(window_id, now)
    }

    /// RustCord: whether new pictures can go into what the windows show as it
    /// is. None if nobody sees any of them.
    fn takes_pictures(&self) -> Option<bool> {
        let (mut seen, mut all) = (false, true);
        for (id, viewport) in &self.glutin.borrow().viewports {
            let last = self.on_screen.get(id).or(viewport.last.as_ref());
            seen |= last.is_none_or(|last| last.look.shown);
            all &= last.is_some_and(OnScreen::takes_pictures);
        }
        seen.then_some(all)
    }

    /// RustCord: whether all there is to do now is to show new pictures in
    /// what is on screen (see [`epi::App::show_pictures`]).
    fn only_pictures(&self, viewport_id: ViewportId, now: Instant) -> bool {
        let due = |wake: &pointer::Wake| wake.pictures.is_some_and(|at| at <= now);
        viewport_id == ViewportId::ROOT
            && self.wake.get(&viewport_id).is_some_and(|wake| {
                due(wake)
                    && wake.for_pointer(now)
                    && (!wake.moved || self.rests(viewport_id, wake, now))
            })
            && self.takes_pictures() == Some(true)
    }

    /// RustCord: a frame without the UI's code (see [`Self::only_pictures`]).
    fn show_pictures(&mut self, window_id: WindowId, started: Instant) -> Result<EventResult> {
        crate::profile_function!();
        let interval = self.frame_interval(ViewportId::ROOT);
        let Self {
            integration,
            app,
            glutin,
            painter,
            on_screen,
            pace,
            wake,
            ..
        } = self;
        let egui_ctx = &integration.egui_ctx;
        app.show_pictures(egui_ctx, integration.time(started));
        let mut textures = egui_ctx.tex_manager().write().take_delta();

        let mut glutin = glutin.borrow_mut();
        let mut painter = painter.borrow_mut();
        let GlutinWindowContext {
            viewports,
            graphics,
            ..
        } = &mut *glutin;
        let wake = wake.entry(ViewportId::ROOT).or_default();
        if let Some(surface) = viewports
            .get(&ViewportId::ROOT)
            .and_then(|viewport| viewport.surface.as_ref())
            .filter(|_| !textures.set.is_empty())
        {
            graphics.make_current(surface);
            painter.set_textures(&textures.set);
        }
        let changed = !textures.is_empty();
        let unchanged = egui::TexturesDelta::default();
        let mut drawn = false;
        for (id, viewport) in viewports.iter_mut() {
            let last = on_screen.get_mut(id).or(viewport.last.as_mut());
            let (Some(surface), Some(last)) = (viewport.surface.as_mut(), last) else {
                continue;
            };
            if last.look.shown && last.shows_any(&textures) {
                graphics.make_current(surface);
                let painted = painter.paint_again(
                    surface,
                    last.look.size,
                    last.look.pixels_per_point,
                    last.look.clear_color,
                    &unchanged,
                    last.meshes.primitives(),
                );
                last.outdated = !painted;
                graphics.present(surface)?;
                last.at = Instant::now();
                drawn = true;
                if let Some(pace) = pace.get_mut(&ViewportId::ROOT) {
                    pace.shown(interval);
                }
                if last.outdated {
                    // The driver couldn't draw it: that is worth another try.
                    wake.at(Instant::now() + OnScreen::MAX_AGE);
                }
            }
            if !last.does_without(&textures.free) {
                last.textures = None;
            }
        }
        textures.set.clear();
        if changed && !(drawn && textures.free.is_empty()) {
            painter.update_textures(&textures);
        }

        wake.pictures = app.pictures_due().map(|time| integration.at(time));
        Ok(match wake.next() {
            Some(next) => EventResult::RepaintAt(window_id, next),
            None => EventResult::Wait,
        })
    }

    /// RustCord: why the viewport's next frame is wanted. An immediate
    /// viewport has no frames of its own: its parent's draw it.
    fn wake(&mut self, viewport_id: ViewportId) -> &mut pointer::Wake {
        let drawn_by = match self.glutin.borrow().viewports.get(&viewport_id) {
            Some(v) if viewport_id != ViewportId::ROOT && v.viewport_ui_cb.is_none() => {
                v.ids.parent
            }
            _ => viewport_id,
        };
        self.wake.entry(drawn_by).or_default()
    }

    /// RustCord: what the pointer touches now (see [`pointer::touched`]).
    fn touched(&self, viewport_id: ViewportId) -> u64 {
        let pos = self
            .glutin
            .borrow()
            .viewports
            .get(&viewport_id)
            .and_then(|v| v.egui_winit.as_ref())
            .and_then(|w| w.pointer_pos());
        pointer::touched(&self.integration.egui_ctx, viewport_id, pos)
    }

    /// RustCord: when the viewport's next frame may start, if not yet: the
    /// display isn't ready for it (see [`Pace`]), or all it is for is a move of
    /// the pointer that changes nothing (see [`pointer`]).
    fn can_wait(&self, viewport_id: ViewportId, now: Instant) -> Option<Instant> {
        if self
            .on_screen
            .get(&viewport_id)
            .is_none_or(|last| last.outdated)
        {
            return None;
        }
        let pace = self.pace.get(&viewport_id);
        let next = pace.map(|p| p.next).filter(|next| now < *next);
        let Some(wake) = self.wake.get(&viewport_id) else {
            return next;
        };
        if let Some(pace) = pace.filter(|_| self.only_pictures(viewport_id, now)) {
            // (A whole frame wanted sooner than that comes sooner.)
            let whole = wake.app.map(|at| at.max(pace.next));
            let until = whole.map_or(pace.pictures, |at| at.min(pace.pictures));
            return Some(until).filter(|until| now < *until);
        }
        if !self.rests(viewport_id, wake, now) {
            return next;
        }
        let until = wake.last + pointer::REST;
        let until = wake.next().map_or(until, |at| at.min(until));
        Some(next.map_or(until, |next| next.max(until))).filter(|until| now < *until)
    }

    /// RustCord: whether a frame now would only be for a move of the pointer
    /// that changes nothing, and too soon after the last one.
    fn rests(&self, viewport_id: ViewportId, wake: &pointer::Wake, now: Instant) -> bool {
        now < wake.last + pointer::REST
            && !wake.follows
            && wake.for_pointer(now)
            && !self
                .integration
                .egui_ctx
                .input_for(viewport_id, |i| i.pointer.any_down())
            && self.touched(viewport_id) == wake.touched
    }

    /// RustCord: how often the display under the viewport shows a new frame
    /// (looked up again every few seconds: the window may have moved).
    fn frame_interval(&mut self, viewport_id: ViewportId) -> std::time::Duration {
        let now = Instant::now();
        if let Some((at, interval)) = self.display {
            if now.duration_since(at) < std::time::Duration::from_secs(3) {
                return interval;
            }
        }
        let hz = match DISPLAY_HZ.load(std::sync::atomic::Ordering::Relaxed) {
            0 => self
                .glutin
                .borrow()
                .viewports
                .get(&viewport_id)
                .and_then(|v| v.window.as_ref())
                .and_then(|w| w.current_monitor())
                .and_then(|m| m.refresh_rate_millihertz())
                .map_or(60.0, |mhz| mhz as f64 / 1000.0),
            hz => hz as f64,
        };
        let interval = std::time::Duration::from_secs_f64(1.0 / hz.max(10.0));
        self.display = Some((now, interval));
        interval
    }

    fn on_window_event(
        &mut self,
        window_id: WindowId,
        event: &winit::event::WindowEvent,
    ) -> EventResult {
        let mut glutin = self.glutin.borrow_mut();
        let viewport_id = glutin.viewport_from_window.get(&window_id).copied();

        // On Windows, if a window is resized by the user, it should repaint synchronously, inside the
        // event handler.
        //
        // If this is not done, the compositor will assume that the window does not want to redraw,
        // and continue ahead.
        //
        // In eframe's case, that causes the window to rapidly flicker, as it struggles to deliver
        // new frames to the compositor in time.
        //
        // The flickering is technically glutin or glow's fault, but we should be responding properly
        // to resizes anyway, as doing so avoids dropping frames.
        //
        // See: https://github.com/emilk/egui/issues/903
        let mut repaint_asap = false;

        // RustCord: anything but input (a resize, a move, focus, the theme...)
        // may change what the window shows without changing egui's shapes.
        use winit::event::WindowEvent as E;
        if !matches!(
            event,
            E::CursorMoved { .. }
                | E::CursorEntered { .. }
                | E::CursorLeft { .. }
                | E::MouseInput { .. }
                | E::MouseWheel { .. }
                | E::KeyboardInput { .. }
                | E::ModifiersChanged(_)
                | E::Ime(_)
                | E::Touch(_)
                | E::AxisMotion { .. }
        ) {
            if let Some(id) = viewport_id {
                let viewport = glutin.viewports.get_mut(&id);
                let theirs = viewport.and_then(|v| v.last.as_mut());
                if let Some(last) = self.on_screen.get_mut(&id).or(theirs) {
                    last.outdated = true;
                }
            }
        }

        // RustCord: a move of the pointer may need no frame (see [`pointer`]).
        // An immediate viewport's frames are its parent's, which knows nothing
        // of the pointer there, so they always run.
        let moved = matches!(event, E::CursorMoved { .. });
        let own_frames = viewport_id.is_some_and(|id| {
            id == ViewportId::ROOT
                || glutin
                    .viewports
                    .get(&id)
                    .is_some_and(|v| v.viewport_ui_cb.is_some())
        });
        if let Some(id) = viewport_id {
            if !matches!(event, E::CursorEntered { .. } | E::AxisMotion { .. }) {
                drop(glutin);
                let wake = self.wake(id);
                if own_frames && moved {
                    wake.moved = true;
                } else {
                    wake.input = true;
                }
                glutin = self.glutin.borrow_mut();
            }
        }

        match event {
            winit::event::WindowEvent::Focused(new_focused) => {
                glutin.focused_viewport = new_focused.then(|| viewport_id).flatten();
            }

            winit::event::WindowEvent::Resized(physical_size) => {
                // Resize with 0 width and height is used by winit to signal a minimize event on Windows.
                // See: https://github.com/rust-windowing/winit/issues/208
                // This solves an issue where the app would panic when minimizing on Windows.
                if 0 < physical_size.width && 0 < physical_size.height {
                    if let Some(viewport_id) = viewport_id {
                        repaint_asap = true;
                        glutin.resize(viewport_id, *physical_size);
                    }
                }
            }

            winit::event::WindowEvent::CloseRequested => {
                if viewport_id == Some(ViewportId::ROOT) && self.integration.should_close() {
                    log::debug!(
                        "Received WindowEvent::CloseRequested for main viewport - shutting down."
                    );
                    return EventResult::Exit;
                }

                log::debug!("Received WindowEvent::CloseRequested for viewport {viewport_id:?}");

                if let Some(viewport_id) = viewport_id {
                    if let Some(viewport) = glutin.viewports.get_mut(&viewport_id) {
                        // Tell viewport it should close:
                        viewport.info.events.push(egui::ViewportEvent::Close);

                        // We may need to repaint both us and our parent to close the window,
                        // and perhaps twice (once to notice the close-event, once again to enforce it).
                        // `request_repaint_of` does a double-repaint though:
                        self.integration.egui_ctx.request_repaint_of(viewport_id);
                        self.integration
                            .egui_ctx
                            .request_repaint_of(viewport.ids.parent);
                    }
                }
            }

            winit::event::WindowEvent::Destroyed => {
                log::debug!(
                    "Received WindowEvent::Destroyed for viewport {:?}",
                    viewport_id
                );
                if viewport_id == Some(ViewportId::ROOT) {
                    return EventResult::Exit;
                } else {
                    return EventResult::Wait;
                }
            }

            _ => {}
        }

        if self.integration.should_close() {
            return EventResult::Exit;
        }

        let mut event_response = egui_winit::EventResponse {
            consumed: false,
            repaint: false,
        };
        if let Some(viewport_id) = viewport_id {
            if let Some(viewport) = glutin.viewports.get_mut(&viewport_id) {
                if let (Some(window), Some(egui_winit)) =
                    (&viewport.window, &mut viewport.egui_winit)
                {
                    event_response = self.integration.on_window_event(window, egui_winit, event);
                }
            } else {
                log::trace!("Ignoring event: no viewport for {viewport_id:?}");
            }
        } else {
            log::trace!("Ignoring event: no viewport_id");
        }

        drop(glutin);
        if let (true, Some(id)) = (moved && own_frames, viewport_id) {
            let now = Instant::now();
            self.quiet = Some(now + self.frame_interval(id));
            if let Some(until) = self.can_wait(id, now) {
                return EventResult::RepaintAt(window_id, until);
            }
        }

        if event_response.repaint {
            if repaint_asap {
                EventResult::RepaintNow(window_id)
            } else {
                EventResult::RepaintNext(window_id)
            }
        } else {
            EventResult::Wait
        }
    }
}

impl GlutinWindowContext {
    fn new(
        egui_ctx: &egui::Context,
        viewport_builder: ViewportBuilder,
        native_options: &NativeOptions,
        event_loop: &ActiveEventLoop,
    ) -> Result<Self> {
        crate::profile_function!();

        let (graphics, window) =
            Graphics::new(egui_ctx, &viewport_builder, native_options, event_loop)?;
        if let Some(window) = &window {
            egui_winit::apply_viewport_builder_to_window(egui_ctx, window, &viewport_builder);
        }

        let mut viewport_from_window = HashMap::default();
        let mut window_from_viewport = ViewportIdMap::default();
        let mut info = ViewportInfo::default();
        if let Some(window) = &window {
            viewport_from_window.insert(window.id(), ViewportId::ROOT);
            window_from_viewport.insert(ViewportId::ROOT, window.id());
            egui_winit::update_viewport_info(&mut info, egui_ctx, window, true);
        }

        let mut viewports = ViewportIdMap::default();
        viewports.insert(
            ViewportId::ROOT,
            Viewport {
                ids: ViewportIdPair::ROOT,
                class: ViewportClass::Root,
                builder: viewport_builder,
                deferred_commands: vec![],
                info,
                actions_requested: Default::default(),
                viewport_ui_cb: None,
                surface: None,
                window: window.map(Arc::new),
                egui_winit: None,
                last: None,
            },
        );

        let mut slf = Self {
            egui_ctx: egui_ctx.clone(),
            graphics,
            viewports,
            viewport_from_window,
            max_texture_side: None,
            window_from_viewport,
            focused_viewport: Some(ViewportId::ROOT),
            changed_textures: Vec::new(),
            card_lost: false,
        };

        slf.initialize_window(ViewportId::ROOT, event_loop)?;

        Ok(slf)
    }

    /// RustCord: see [`Self::changed_textures`].
    fn note_changed(&mut self, textures: &egui::TexturesDelta) {
        let set = textures.set.iter().map(|(id, _)| id);
        self.changed_textures.extend(set.chain(&textures.free));
    }

    /// Create a surface, window, and winit integration for all viewports lacking any of that.
    ///
    /// Errors will be logged.
    fn initialize_all_windows(&mut self, event_loop: &ActiveEventLoop) {
        crate::profile_function!();

        let viewports: Vec<ViewportId> = self.viewports.keys().copied().collect();

        for viewport_id in viewports {
            if let Err(err) = self.initialize_window(viewport_id, event_loop) {
                log::error!("Failed to initialize a window for viewport {viewport_id:?}: {err}");
            }
        }
    }

    /// Create a surface, window, and winit integration for the viewport, if missing.
    pub(crate) fn initialize_window(
        &mut self,
        viewport_id: ViewportId,
        event_loop: &ActiveEventLoop,
    ) -> Result {
        crate::profile_function!();

        let viewport = self
            .viewports
            .get_mut(&viewport_id)
            .expect("viewport doesn't exist");

        let window = if let Some(window) = &mut viewport.window {
            window
        } else {
            log::debug!("Creating a window for viewport {viewport_id:?}");
            let window_attributes = egui_winit::create_winit_window_attributes(
                &self.egui_ctx,
                event_loop,
                viewport.builder.clone(),
            );
            let window = self.graphics.create_window(event_loop, window_attributes)?;
            egui_winit::apply_viewport_builder_to_window(
                &self.egui_ctx,
                &window,
                &viewport.builder,
            );

            // RustCord: a saved call window may have been on a display
            // that's since been unplugged. Clamp once, after winit knows
            // the scale and native decoration sizes of the new window.
            if viewport_id != ViewportId::ROOT && viewport.builder.position.is_some() {
                fit_to_monitor(&window);
            }
            egui_winit::update_viewport_info(&mut viewport.info, &self.egui_ctx, &window, true);
            viewport.window.insert(Arc::new(window))
        };

        viewport.egui_winit.get_or_insert_with(|| {
            log::debug!("Initializing egui_winit for viewport {viewport_id:?}");
            egui_winit::State::new(
                self.egui_ctx.clone(),
                viewport_id,
                event_loop,
                Some(window.scale_factor() as f32),
                event_loop.system_theme(),
                self.max_texture_side,
            )
        });

        if viewport.surface.is_none() {
            log::debug!("Creating a surface for viewport {viewport_id:?}");
            viewport.surface = Some(self.graphics.create_surface(window)?);
        }
        self.viewport_from_window.insert(window.id(), viewport_id);
        self.window_from_viewport.insert(viewport_id, window.id());

        Ok(())
    }

    /// only applies for android. but we basically drop surface + window and make context not current
    fn on_suspend(&mut self) -> Result {
        log::debug!("received suspend event. dropping window and surface");
        for viewport in self.viewports.values_mut() {
            viewport.surface = None;
            viewport.window = None;
        }
        self.graphics.suspend()
    }

    fn viewport(&self, viewport_id: ViewportId) -> &Viewport {
        self.viewports
            .get(&viewport_id)
            .expect("viewport doesn't exist")
    }

    fn window(&self, viewport_id: ViewportId) -> Arc<Window> {
        self.viewport(viewport_id)
            .window
            .clone()
            .expect("winit window doesn't exist")
    }

    fn resize(&mut self, viewport_id: ViewportId, physical_size: winit::dpi::PhysicalSize<u32>) {
        if let Some(viewport) = self.viewports.get_mut(&viewport_id) {
            if let Some(surface) = &mut viewport.surface {
                self.graphics.resize(surface, physical_size);
            }
        }
    }

    pub(crate) fn remove_viewports_not_in(
        &mut self,
        viewport_output: &ViewportIdMap<ViewportOutput>,
    ) {
        // GC old viewports
        self.viewports
            .retain(|id, _| viewport_output.contains_key(id));
        self.viewport_from_window
            .retain(|_, id| viewport_output.contains_key(id));
        self.window_from_viewport
            .retain(|id, _| viewport_output.contains_key(id));
    }

    fn handle_viewport_output(
        &mut self,
        event_loop: &ActiveEventLoop,
        egui_ctx: &egui::Context,
        viewport_output: &ViewportIdMap<ViewportOutput>,
    ) {
        crate::profile_function!();

        for (
            viewport_id,
            ViewportOutput {
                parent,
                class,
                builder,
                viewport_ui_cb,
                mut commands,
                repaint_delay: _, // ignored - we listened to the repaint callback instead
            },
        ) in viewport_output.clone()
        {
            let ids = ViewportIdPair::from_self_and_parent(viewport_id, parent);

            let viewport = initialize_or_update_viewport(
                &mut self.viewports,
                ids,
                class,
                builder,
                viewport_ui_cb,
            );

            if let Some(window) = &viewport.window {
                let old_inner_size = window.inner_size();

                viewport.deferred_commands.append(&mut commands);

                egui_winit::process_viewport_commands(
                    egui_ctx,
                    &mut viewport.info,
                    std::mem::take(&mut viewport.deferred_commands),
                    window,
                    &mut viewport.actions_requested,
                );

                // For Wayland : https://github.com/emilk/egui/issues/4196
                if cfg!(target_os = "linux") {
                    let new_inner_size = window.inner_size();
                    if new_inner_size != old_inner_size {
                        self.resize(viewport_id, new_inner_size);
                    }
                }
            }
        }

        // Create windows for any new viewports:
        self.initialize_all_windows(event_loop);

        self.remove_viewports_not_in(viewport_output);
    }
}

fn fit_to_monitor(window: &Window) {
    let Ok(pos) = window.outer_position() else { return };
    let Some(monitor) = window.current_monitor().or_else(|| window.primary_monitor()).or_else(|| window.available_monitors().next()) else { return };
    let origin = monitor.position();
    let size = monitor.size();
    let outer = window.outer_size();
    let inner = window.inner_size();
    let width = size.width.saturating_sub(outer.width.saturating_sub(inner.width));
    let height = size.height.saturating_sub(outer.height.saturating_sub(inner.height));
    if inner.width > width || inner.height > height {
        let _ = window.request_inner_size(winit::dpi::PhysicalSize::new(inner.width.min(width).max(1), inner.height.min(height).max(1)));
    }
    let x = pos.x.clamp(origin.x, origin.x + size.width.saturating_sub(outer.width) as i32);
    let y = pos.y.clamp(origin.y, origin.y + size.height.saturating_sub(outer.height) as i32);
    if (x, y) != (pos.x, pos.y) {
        window.set_outer_position(winit::dpi::PhysicalPosition::new(x, y));
    }
}

fn initialize_or_update_viewport(
    viewports: &mut ViewportIdMap<Viewport>,
    ids: ViewportIdPair,
    class: ViewportClass,
    mut builder: ViewportBuilder,
    viewport_ui_cb: Option<Arc<dyn Fn(&egui::Context) + Send + Sync>>,
) -> &mut Viewport {
    crate::profile_function!();

    if builder.icon.is_none() {
        // Inherit icon from parent
        builder.icon = viewports
            .get_mut(&ids.parent)
            .and_then(|vp| vp.builder.icon.clone());
    }

    match viewports.entry(ids.this) {
        std::collections::hash_map::Entry::Vacant(entry) => {
            // New viewport:
            log::debug!("Creating new viewport {:?} ({:?})", ids.this, builder.title);
            entry.insert(Viewport {
                ids,
                class,
                builder,
                deferred_commands: vec![],
                info: Default::default(),
                actions_requested: Default::default(),
                viewport_ui_cb,
                window: None,
                egui_winit: None,
                surface: None,
                last: None,
            })
        }

        std::collections::hash_map::Entry::Occupied(mut entry) => {
            // Patch an existing viewport:
            let viewport = entry.get_mut();

            viewport.ids.parent = ids.parent;
            viewport.class = class;
            viewport.viewport_ui_cb = viewport_ui_cb;

            let (mut delta_commands, recreate) = viewport.builder.patch(builder);

            if recreate {
                log::debug!(
                    "Recreating window for viewport {:?} ({:?})",
                    ids.this,
                    viewport.builder.title
                );
                viewport.surface = None;
                viewport.window = None;
                viewport.egui_winit = None;
                viewport.last = None;
            }

            viewport.deferred_commands.append(&mut delta_commands);

            entry.into_mut()
        }
    }
}

/// This is called (via a callback) by user code to render immediate viewports,
/// i.e. viewport that are directly nested inside a parent viewport.
fn render_immediate_viewport(
    egui_ctx: &egui::Context,
    glutin: &RefCell<GlutinWindowContext>,
    painter: &RefCell<Painter>,
    beginning: Instant,
    immediate_viewport: ImmediateViewport<'_>,
) {
    crate::profile_function!();

    let ImmediateViewport {
        ids,
        builder,
        mut viewport_ui_cb,
    } = immediate_viewport;

    let viewport_id = ids.this;

    let made = {
        let mut glutin = glutin.borrow_mut();

        initialize_or_update_viewport(
            &mut glutin.viewports,
            ids,
            ViewportClass::Immediate,
            builder,
            None,
        );

        event_loop_context::with_current_event_loop(|event_loop| {
            glutin.initialize_window(viewport_id, event_loop)
        })
    };

    if let Some(Err(err)) = made {
        log::error!("Failed to initialize a window for immediate viewport {viewport_id:?}: {err}");
        // RustCord: the callback has to run whatever happens (egui panics
        // otherwise), so it hears that its window closes.
        let mut info = ViewportInfo {
            parent: Some(ids.parent),
            ..Default::default()
        };
        info.events.push(egui::ViewportEvent::Close);
        let input = egui::RawInput {
            viewport_id,
            viewports: std::iter::once((viewport_id, info)).collect(),
            time: Some(beginning.elapsed().as_secs_f64()),
            ..Default::default()
        };
        let output = egui_ctx.run(input, |ctx| viewport_ui_cb(ctx));
        let mut glutin = glutin.borrow_mut();
        glutin.note_changed(&output.textures_delta);
        if glutin.graphics.is_lost() {
            glutin.card_lost = true;
        } else {
            painter
                .borrow_mut()
                .update_textures(&output.textures_delta);
        }
        return;
    }

    let input = {
        let mut glutin = glutin.borrow_mut();

        let Some(viewport) = glutin.viewports.get_mut(&viewport_id) else {
            return;
        };
        let (Some(egui_winit), Some(window)) = (&mut viewport.egui_winit, &viewport.window) else {
            return;
        };
        egui_winit::update_viewport_info(&mut viewport.info, egui_ctx, window, false);

        let mut raw_input = egui_winit.take_egui_input(window);
        raw_input.viewports = glutin
            .viewports
            .iter()
            .map(|(id, viewport)| (*id, viewport.info.clone()))
            .collect();
        raw_input.time = Some(beginning.elapsed().as_secs_f64());
        raw_input
    };

    // ---------------------------------------------------
    // Call the user ui-code, which could re-entrantly call this function again!
    // No locks may be hold while calling this function.

    let egui::FullOutput {
        platform_output,
        textures_delta,
        shapes,
        pixels_per_point,
        viewport_output,
    } = egui_ctx.run(input, |ctx| {
        viewport_ui_cb(ctx);
    });

    // ---------------------------------------------------

    let mut glutin = glutin.borrow_mut();
    glutin.note_changed(&textures_delta);

    let GlutinWindowContext {
        graphics,
        viewports,
        card_lost,
        ..
    } = &mut *glutin;

    let Some(viewport) = viewports.get_mut(&viewport_id) else {
        return;
    };

    viewport.info.events.clear(); // they should have been processed

    let (Some(egui_winit), Some(window), Some(surface)) = (
        &mut viewport.egui_winit,
        &viewport.window,
        &mut viewport.surface,
    ) else {
        return;
    };

    let screen_size_in_pixels: [u32; 2] = window.inner_size().into();

    graphics.make_current(surface);

    if !graphics.is_current(surface) {
        log::error!(
            "egui::show_viewport_immediate: viewport {:?} ({:?}) was not created on main thread.",
            viewport.ids.this,
            viewport.builder.title
        );
    }

    // RustCord: as in `run_ui_and_paint`, a frame that nobody sees or that
    // looks like the one on screen isn't drawn.
    let look = Look {
        size: screen_size_in_pixels,
        pixels_per_point,
        clear_color: [0.0; 4],
        shown: window.is_minimized() != Some(true),
        text_lcd: egui_glow::painter::TEXT_LCD.load(std::sync::atomic::Ordering::Relaxed),
        emoji_pictures: egui::epaint::emoji::generation(),
    };
    let unchanged = textures_delta.is_empty()
        && viewport
            .last
            .as_ref()
            .is_some_and(|last| last.textures.is_some() && last.shows(&look, &shapes));
    if !look.shown {
        painter.borrow_mut().update_textures(&textures_delta);
        viewport.last = Some(OnScreen {
            look,
            meshes: Meshes::default(),
            at: Instant::now(),
            textures: None,
            outdated: false,
            resting: false,
        });
    } else if !unchanged {
        let mut meshes = viewport
            .last
            .take()
            .map(|last| last.meshes)
            .unwrap_or_default();
        meshes.update(egui_ctx, pixels_per_point, true, shapes);
        let painted = painter.borrow_mut().paint(
            surface,
            screen_size_in_pixels,
            pixels_per_point,
            look.clear_color,
            meshes.primitives(),
            &textures_delta,
        );
        if !painted {
            // The driver couldn't draw it: that is worth another try.
            egui_ctx.request_repaint_after_for(OnScreen::MAX_AGE, ids.parent);
        }
        let last = viewport.last.insert(OnScreen {
            look,
            at: Instant::now(),
            textures: Some(textures_of(meshes.primitives())),
            meshes,
            outdated: !painted,
            resting: false,
        });
        if !last.does_without(&textures_delta.free) {
            last.textures = None;
        }

        crate::profile_scope!("swap_buffers");
        if let Err(err) = graphics.present(surface) {
            log::error!("swap_buffers failed: {err}");
            *card_lost |= matches!(err, crate::Error::GraphicsCardLost);
        }
    } else if let Some(last) = &viewport.last {
        last.meshes.ask_again();
    }

    egui_winit.handle_platform_output(window, platform_output);

    event_loop_context::with_current_event_loop(|event_loop| {
        glutin.handle_viewport_output(event_loop, egui_ctx, &viewport_output);
    });
}

#[cfg(feature = "__screenshot")]
fn save_screenshot_and_exit(
    path: &str,
    painter: &Painter,
    surface: &Surface,
    screen_size_in_pixels: [u32; 2],
) {
    assert!(
        path.ends_with(".png"),
        "Expected EFRAME_SCREENSHOT_TO to end with '.png', got {path:?}"
    );
    let screenshot = painter.read_screen(surface, screen_size_in_pixels);
    image::save_buffer(
        path,
        screenshot.as_raw(),
        screenshot.width() as u32,
        screenshot.height() as u32,
        image::ColorType::Rgba8,
    )
    .unwrap_or_else(|err| {
        panic!("Failed to save screenshot to {path:?}: {err}");
    });
    log::info!("Screenshot saved to {path:?}.");

    #[allow(clippy::exit)]
    std::process::exit(0);
}
