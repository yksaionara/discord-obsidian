//! RustCord: what draws the windows. That is OpenGL, or on Windows Direct3D 11,
//! which costs less memory and less than half of the CPU time (see the
//! `egui_d3d11` crate). A PC whose graphics card or driver has no Direct3D 11
//! gets OpenGL as before, and so does everyone who asks for it (see
//! [`OPENGL`]).

#![allow(clippy::undocumented_unsafe_blocks, unsafe_code)]

use std::{
    num::NonZeroU32,
    sync::{atomic::AtomicBool, Arc, OnceLock},
};

use glutin::{
    config::GlConfig,
    context::NotCurrentGlContext,
    display::GetGlDisplay,
    prelude::{GlDisplay, PossiblyCurrentGlContext},
    surface::GlSurface,
};
use raw_window_handle::HasWindowHandle;
use winit::{
    event_loop::ActiveEventLoop,
    window::{Window, WindowAttributes},
};

use egui::ViewportBuilder;

use crate::{NativeOptions, Result};

/// RustCord: set before the windows are made, to have them drawn with OpenGL
/// whatever else there is.
pub static OPENGL: AtomicBool = AtomicBool::new(false);

static NAME: OnceLock<String> = OnceLock::new();

/// Direct3D's device, since [`prepare`].
#[cfg(target_os = "windows")]
static COMING: std::sync::Mutex<Option<egui_d3d11::Coming>> = std::sync::Mutex::new(None);

/// RustCord: has the graphics card set up on a thread of its own while the
/// app and its window are, which takes the driver most of the time until the
/// window shows. For the app to call once it knows that there will be a
/// window; without it, all of that comes one after the other.
pub fn prepare() {
    #[cfg(target_os = "windows")]
    if !OPENGL.load(std::sync::atomic::Ordering::Relaxed) {
        if let Ok(mut coming) = COMING.lock() {
            *coming = egui_d3d11::Coming::start().ok();
        }
    }
}

/// RustCord: what draws the windows, for the log: the graphics card, and
/// OpenGL's or Direct3D's version. Empty until the main window is made.
pub fn graphics() -> &'static str {
    NAME.get().map_or("", |name| name)
}

/// What makes the windows' surfaces and shows what is drawn on them.
pub enum Graphics {
    Gl(Gl),
    #[cfg(target_os = "windows")]
    D3d11(egui_d3d11::Device),
}

/// OpenGL's context, which draws on one window at a time.
pub struct Gl {
    swap_interval: glutin::surface::SwapInterval,
    config: glutin::config::Config,
    current: Option<glutin::context::PossiblyCurrentContext>,
    not_current: Option<glutin::context::NotCurrentContext>,
}

/// What one window is drawn on.
pub enum Surface {
    Gl(glutin::surface::Surface<glutin::surface::WindowSurface>),
    #[cfg(target_os = "windows")]
    D3d11(egui_d3d11::Surface),
}

/// Holds the textures and draws every window.
pub enum Painter {
    Gl(egui_glow::Painter),
    #[cfg(target_os = "windows")]
    D3d11(egui_d3d11::Painter),
}

impl Graphics {
    /// Decides what draws the windows, and makes the main window: OpenGL can
    /// need one to start with.
    pub fn new(
        egui_ctx: &egui::Context,
        viewport_builder: &ViewportBuilder,
        native_options: &NativeOptions,
        event_loop: &ActiveEventLoop,
    ) -> Result<(Self, Option<Window>)> {
        #[cfg(target_os = "windows")]
        if !OPENGL.load(std::sync::atomic::Ordering::Relaxed) {
            let coming = COMING.lock().ok().and_then(|mut coming| coming.take());
            let window = event_loop.create_window(egui_winit::create_winit_window_attributes(
                egui_ctx,
                event_loop,
                viewport_builder.clone(),
            ))?;
            // (On an error OpenGL is next, see `create_windowed_context`.)
            let device = match coming {
                Some(coming) => coming.get()?,
                None => egui_d3d11::Device::new()?,
            };
            return Ok((Self::D3d11(device), Some(window)));
        }
        #[cfg(target_os = "windows")]
        egui_d3d11::refuse_capture();
        let (gl, window) =
            unsafe { Gl::new(egui_ctx, viewport_builder, native_options, event_loop)? };
        Ok((Self::Gl(gl), window))
    }

    /// Makes a window that can be drawn on.
    pub fn create_window(
        &self,
        event_loop: &ActiveEventLoop,
        attributes: WindowAttributes,
    ) -> Result<Window> {
        match self {
            Self::Gl(gl) => {
                if attributes.transparent() && gl.config.supports_transparency() == Some(false) {
                    log::error!(
                        "Cannot create transparent window: the GL config does not support it"
                    );
                }
                Ok(glutin_winit::finalize_window(
                    event_loop, attributes, &gl.config,
                )?)
            }
            #[cfg(target_os = "windows")]
            Self::D3d11(_) => Ok(event_loop.create_window(attributes)?),
        }
    }

    /// Whether nothing can be drawn any more: a window that refuses the
    /// OpenGL context takes it along.
    pub fn is_lost(&self) -> bool {
        match self {
            Self::Gl(gl) => gl.current.is_none() && gl.not_current.is_none(),
            #[cfg(target_os = "windows")]
            Self::D3d11(_) => false,
        }
    }

    pub fn create_surface(&mut self, window: &Window) -> Result<Surface> {
        let size: (u32, u32) = window.inner_size().into();
        let handle = window
            .window_handle()
            .expect("Failed to get window handle")
            .as_raw();
        match self {
            Self::Gl(gl) => Ok(Surface::Gl(gl.create_surface(handle, size)?)),
            #[cfg(target_os = "windows")]
            Self::D3d11(device) => {
                let raw_window_handle::RawWindowHandle::Win32(handle) = handle else {
                    unreachable!("a window of Windows' has no other handle");
                };
                let surface = device.surface(handle.hwnd.get(), size.into())?;
                Ok(Surface::D3d11(surface))
            }
        }
    }

    /// Follows the window to a new size.
    pub fn resize(&mut self, surface: &mut Surface, size: winit::dpi::PhysicalSize<u32>) {
        match (self, surface) {
            (Self::Gl(gl), Surface::Gl(surface)) => {
                let width = NonZeroU32::new(size.width).unwrap_or(NonZeroU32::MIN);
                let height = NonZeroU32::new(size.height).unwrap_or(NonZeroU32::MIN);
                gl.make_current(surface);
                surface.resize(
                    gl.current
                        .as_ref()
                        .expect("failed to get current context to resize surface"),
                    width,
                    height,
                );
            }
            // (The painter does it before it draws the next frame.)
            #[cfg(target_os = "windows")]
            _ => {}
        }
    }

    /// Has OpenGL draw on this window from now on.
    pub fn make_current(&mut self, surface: &Surface) {
        match (self, surface) {
            (Self::Gl(gl), Surface::Gl(surface)) => gl.make_current(surface),
            #[cfg(target_os = "windows")]
            _ => {}
        }
    }

    /// Whether OpenGL is drawing on this window.
    pub fn is_current(&self, surface: &Surface) -> bool {
        match (self, surface) {
            (Self::Gl(gl), Surface::Gl(surface)) => gl
                .current
                .as_ref()
                .is_some_and(|context| surface.is_current(context)),
            #[cfg(target_os = "windows")]
            _ => true,
        }
    }

    /// Shows what was drawn on the window.
    ///
    /// # Errors
    /// When nothing can be drawn any more.
    pub fn present(&self, surface: &Surface) -> Result {
        match (self, surface) {
            (Self::Gl(gl), Surface::Gl(surface)) => {
                let context = gl.current.as_ref().ok_or(egui_glow::PainterError::from(
                    "failed to get current context to swap buffers".to_owned(),
                ))?;
                Ok(surface.swap_buffers(context)?)
            }
            #[cfg(target_os = "windows")]
            (_, Surface::D3d11(surface)) => match surface.present() {
                egui_d3d11::Presented::Shown => Ok(()),
                egui_d3d11::Presented::CardLost => Err(crate::Error::GraphicsCardLost),
            },
            #[cfg(target_os = "windows")]
            _ => Ok(()),
        }
    }

    /// Only applies for Android: the windows and their surfaces are gone.
    pub fn suspend(&mut self) -> Result {
        match self {
            Self::Gl(gl) => {
                if let Some(current) = gl.current.take() {
                    log::debug!("context is current, so making it non-current");
                    gl.not_current = Some(current.make_not_current()?);
                } else {
                    log::debug!(
                        "context is already not current??? could be duplicate suspend event"
                    );
                }
            }
            #[cfg(target_os = "windows")]
            Self::D3d11(_) => {}
        }
        Ok(())
    }

    pub fn get_proc_address(&self, addr: &std::ffi::CStr) -> *const std::ffi::c_void {
        match self {
            Self::Gl(gl) => gl.config.display().get_proc_address(addr),
            #[cfg(target_os = "windows")]
            Self::D3d11(_) => std::ptr::null(),
        }
    }
}

impl Gl {
    unsafe fn new(
        egui_ctx: &egui::Context,
        viewport_builder: &ViewportBuilder,
        native_options: &NativeOptions,
        event_loop: &ActiveEventLoop,
    ) -> Result<(Self, Option<Window>)> {
        crate::profile_function!();

        // There is a lot of complexity with opengl creation,
        // so prefer extensive logging to get all the help we can to debug issues.

        // convert native options to glutin options
        let hardware_acceleration = match native_options.hardware_acceleration {
            crate::HardwareAcceleration::Required => Some(true),
            crate::HardwareAcceleration::Preferred => None,
            crate::HardwareAcceleration::Off => Some(false),
        };
        let swap_interval = if native_options.vsync {
            glutin::surface::SwapInterval::Wait(NonZeroU32::MIN)
        } else {
            glutin::surface::SwapInterval::DontWait
        };
        /*  opengl setup flow goes like this:
            1. we create a configuration for opengl "Display" / "Config" creation
            2. choose between special extensions like glx or egl or wgl and use them to create config/display
            3. opengl context configuration
            4. opengl context creation
        */
        // start building config for gl display
        let config_template_builder = glutin::config::ConfigTemplateBuilder::new()
            .prefer_hardware_accelerated(hardware_acceleration)
            .with_depth_size(native_options.depth_buffer)
            .with_stencil_size(native_options.stencil_buffer)
            .with_transparency(native_options.viewport.transparent.unwrap_or(false));
        // we don't know if multi sampling option is set. so, check if its more than 0.
        let config_template_builder = if native_options.multisampling > 0 {
            config_template_builder.with_multisampling(
                native_options
                    .multisampling
                    .try_into()
                    .expect("failed to fit multisamples option of native_options into u8"),
            )
        } else {
            config_template_builder
        };

        log::debug!("trying to create glutin Display with config: {config_template_builder:?}");

        // Create GL display. This may probably create a window too on most platforms. Definitely on `MS windows`. Never on Android.
        let display_builder = glutin_winit::DisplayBuilder::new()
            // we might want to expose this option to users in the future. maybe using an env var or using native_options.
            .with_preference(glutin_winit::ApiPreference::FallbackEgl) // https://github.com/emilk/egui/issues/2520#issuecomment-1367841150
            .with_window_attributes(Some(egui_winit::create_winit_window_attributes(
                egui_ctx,
                event_loop,
                viewport_builder.clone(),
            )));

        let (window, gl_config) = {
            crate::profile_scope!("DisplayBuilder::build");

            display_builder
                .build(
                    event_loop,
                    config_template_builder.clone(),
                    |mut config_iterator| {
                        let config = config_iterator.next().expect(
                            "failed to find a matching configuration for creating glutin config",
                        );
                        log::debug!(
                            "using the first config from config picker closure. config: {config:?}"
                        );
                        config
                    },
                )
                .map_err(|e| crate::Error::NoGlutinConfigs(config_template_builder.build(), e))?
        };

        let gl_display = gl_config.display();
        log::debug!(
            "successfully created GL Display with version: {} and supported features: {:?}",
            gl_display.version_string(),
            gl_display.supported_features()
        );
        let glutin_raw_window_handle = window.as_ref().map(|w| {
            w.window_handle()
                .expect("Failed to get window handle")
                .as_raw()
        });
        log::debug!("creating gl context using raw window handle: {glutin_raw_window_handle:?}");

        // create gl context. if core context cannot be created, try gl es context as fallback.
        let context_attributes =
            glutin::context::ContextAttributesBuilder::new().build(glutin_raw_window_handle);
        let fallback_context_attributes = glutin::context::ContextAttributesBuilder::new()
            .with_context_api(glutin::context::ContextApi::Gles(None))
            .build(glutin_raw_window_handle);

        let gl_context_result = unsafe {
            crate::profile_scope!("create_context");
            gl_config
                .display()
                .create_context(&gl_config, &context_attributes)
        };

        let gl_context = match gl_context_result {
            Ok(it) => it,
            Err(err) => {
                log::warn!("Failed to create context using default context attributes {context_attributes:?} due to error: {err}");
                log::debug!(
                    "Retrying with fallback context attributes: {fallback_context_attributes:?}"
                );
                unsafe {
                    gl_config
                        .display()
                        .create_context(&gl_config, &fallback_context_attributes)?
                }
            }
        };

        // the fun part with opengl gl is that we never know whether there is an error. the context creation might have failed, but
        // it could keep working until we try to make surface current or swap buffers or something else. future glutin improvements might
        // help us start from scratch again if we fail context creation and go back to preferEgl or try with different config etc..
        // https://github.com/emilk/egui/pull/2541#issuecomment-1370767582

        Ok((
            Self {
                swap_interval,
                config: gl_config,
                current: None,
                not_current: Some(gl_context),
            },
            window,
        ))
    }

    fn create_surface(
        &mut self,
        window: raw_window_handle::RawWindowHandle,
        (width, height): (u32, u32),
    ) -> Result<glutin::surface::Surface<glutin::surface::WindowSurface>> {
        let surface_attributes =
            glutin::surface::SurfaceAttributesBuilder::<glutin::surface::WindowSurface>::new()
                .build(
                    window,
                    NonZeroU32::new(width).unwrap_or(NonZeroU32::MIN),
                    NonZeroU32::new(height).unwrap_or(NonZeroU32::MIN),
                );

        log::trace!("creating surface with attributes: {surface_attributes:?}");
        let gl_surface = unsafe {
            self.config
                .display()
                .create_window_surface(&self.config, &surface_attributes)?
        };

        log::trace!("surface created successfully: {gl_surface:?}. making context current");
        let not_current = match self.not_current.take() {
            Some(not_current) => not_current,
            None => self.current.take().unwrap().make_not_current().unwrap(),
        };
        let current = not_current.make_current(&gl_surface)?;

        // try setting swap interval. but its not absolutely necessary, so don't panic on failure.
        log::trace!("made context current. setting swap interval for surface");
        if let Err(err) = gl_surface.set_swap_interval(&current, self.swap_interval) {
            log::warn!("Failed to set swap interval due to error: {err}");
        }

        // we will reach this point only once in most platforms except android.
        // create window/surface/make context current once and just use them forever.
        self.current = Some(current);
        Ok(gl_surface)
    }

    fn make_current(
        &mut self,
        gl_surface: &glutin::surface::Surface<glutin::surface::WindowSurface>,
    ) {
        crate::profile_function!();

        if let Some(current) = &self.current {
            crate::profile_scope!("is_current");
            if draws_into(gl_surface, current) {
                return; // Early-out to save a lot of time.
            }
        }

        let not_current = if let Some(not_current) = self.not_current.take() {
            not_current
        } else {
            crate::profile_scope!("make_not_current");
            self.current.take().unwrap().make_not_current().unwrap()
        };

        crate::profile_scope!("make_current");
        self.current = Some(not_current.make_current(gl_surface).unwrap());
    }
}

/// Whether the context draws into this window already. Glutin can't tell on
/// Windows: it only knows that the context is current, not with which window
/// (<https://github.com/emilk/egui/issues/4289>). Switching to the window it
/// already draws into costs NVIDIA's driver most of a millisecond.
fn draws_into(
    gl_surface: &glutin::surface::Surface<glutin::surface::WindowSurface>,
    gl_context: &glutin::context::PossiblyCurrentContext,
) -> bool {
    #[cfg(target_os = "windows")]
    {
        use glutin::surface::{AsRawSurface as _, RawSurface};
        use windows_sys::Win32::Graphics::{Gdi::WindowFromDC, OpenGL::wglGetCurrentDC};
        if let RawSurface::Wgl(window) = gl_surface.raw_surface() {
            let drawn = unsafe { WindowFromDC(wglGetCurrentDC()) };
            return gl_context.is_current() && drawn != 0 && drawn == window as isize;
        }
    }
    gl_surface.is_current(gl_context)
}

impl Painter {
    /// (The main window's surface comes first: OpenGL has no functions before
    /// it draws on something.)
    pub fn new(graphics: &Graphics, native_options: &NativeOptions) -> Result<Self> {
        crate::profile_function!();
        let (painter, name) = match graphics {
            Graphics::Gl(_) => {
                let gl = unsafe {
                    crate::profile_scope!("glow::Context::from_loader_function");
                    Arc::new(glow::Context::from_loader_function(|s| {
                        let s = std::ffi::CString::new(s)
                            .expect("failed to construct C string from string for gl proc address");

                        graphics.get_proc_address(&s)
                    }))
                };
                let painter = egui_glow::Painter::new(
                    gl.clone(),
                    "",
                    native_options.shader_version,
                    native_options.dithering,
                )?;
                use glow::HasContext as _;
                let (renderer, version) = unsafe {
                    (
                        gl.get_parameter_string(glow::RENDERER),
                        gl.get_parameter_string(glow::VERSION),
                    )
                };
                (Self::Gl(painter), format!("{renderer}, OpenGL {version}"))
            }
            #[cfg(target_os = "windows")]
            Graphics::D3d11(device) => {
                let painter = egui_d3d11::Painter::new(device.clone())?;
                (Self::D3d11(painter), device.describe())
            }
        };
        NAME.set(name).ok();
        Ok(painter)
    }

    pub fn gl(&self) -> Option<&Arc<glow::Context>> {
        match self {
            Self::Gl(painter) => Some(painter.gl()),
            #[cfg(target_os = "windows")]
            Self::D3d11(_) => None,
        }
    }

    pub fn max_texture_side(&self) -> usize {
        match self {
            Self::Gl(painter) => painter.max_texture_side(),
            #[cfg(target_os = "windows")]
            Self::D3d11(painter) => painter.device().max_texture_side(),
        }
    }

    /// Draws a window's whole picture. False if the driver couldn't. (OpenGL
    /// draws on the window that was last made current.)
    pub fn paint(
        &mut self,
        surface: &mut Surface,
        size: [u32; 2],
        pixels_per_point: f32,
        background: [f32; 4],
        clipped_primitives: &[egui::ClippedPrimitive],
        textures: &egui::TexturesDelta,
    ) -> bool {
        crate::profile_function!();
        self.set_textures(&textures.set);
        let painted = match (&mut *self, surface) {
            (Self::Gl(painter), _) => {
                painter.clear(size, background);
                painter.paint_primitives(size, pixels_per_point, clipped_primitives);
                true
            }
            #[cfg(target_os = "windows")]
            (Self::D3d11(painter), Surface::D3d11(surface)) => painter.paint(
                surface,
                size,
                pixels_per_point,
                background,
                clipped_primitives,
            ),
            #[cfg(target_os = "windows")]
            _ => true,
        };
        self.free_textures(&textures.free);
        painted
    }

    /// Draws what [`Self::paint`] drew last on this window again, after these
    /// changes to its textures. `clipped_primitives` is what that was, if the
    /// card doesn't have it any longer.
    pub fn paint_again(
        &mut self,
        surface: &mut Surface,
        size: [u32; 2],
        pixels_per_point: f32,
        background: [f32; 4],
        textures: &egui::TexturesDelta,
        clipped_primitives: &[egui::ClippedPrimitive],
    ) -> bool {
        crate::profile_function!();
        self.set_textures(&textures.set);
        let mut painted = match (&mut *self, &mut *surface) {
            #[cfg(target_os = "windows")]
            (Self::D3d11(painter), Surface::D3d11(surface)) => {
                painter.paint_again(surface, size, pixels_per_point, background)
            }
            _ => false,
        };
        if !painted {
            let none = egui::TexturesDelta::default();
            painted = self.paint(
                surface,
                size,
                pixels_per_point,
                background,
                clipped_primitives,
                &none,
            );
        }
        self.free_textures(&textures.free);
        painted
    }

    /// The textures' changes alone, for a frame that isn't drawn.
    pub fn update_textures(&mut self, textures: &egui::TexturesDelta) {
        self.set_textures(&textures.set);
        self.free_textures(&textures.free);
        #[cfg(target_os = "windows")]
        if let Self::D3d11(painter) = self {
            painter.flush();
        }
    }

    /// Nothing will be drawn for a while: memory that is only for speed goes.
    pub fn rest(&self) {
        #[cfg(target_os = "windows")]
        if let Self::D3d11(painter) = self {
            painter.rest();
        }
    }

    pub fn set_textures(&mut self, set: &[(egui::TextureId, egui::epaint::ImageDelta)]) {
        for (id, delta) in set {
            match self {
                Self::Gl(painter) => painter.set_texture(*id, delta),
                #[cfg(target_os = "windows")]
                Self::D3d11(painter) => painter.set_texture(*id, delta),
            }
        }
    }

    fn free_textures(&mut self, free: &[egui::TextureId]) {
        for id in free {
            match self {
                Self::Gl(painter) => painter.free_texture(*id),
                #[cfg(target_os = "windows")]
                Self::D3d11(painter) => painter.free_texture(*id),
            }
        }
    }

    /// What was drawn on the window last, before it is shown.
    pub fn read_screen(&self, _surface: &Surface, size: [u32; 2]) -> egui::ColorImage {
        match self {
            Self::Gl(painter) => painter.read_screen_rgba(size),
            #[cfg(target_os = "windows")]
            Self::D3d11(painter) => {
                let Surface::D3d11(surface) = _surface else {
                    return egui::ColorImage::default();
                };
                painter.read(surface).unwrap_or_else(|why| {
                    log::error!("couldn't read the window's picture: {why}");
                    egui::ColorImage::default()
                })
            }
        }
    }

    pub fn destroy(&mut self) {
        match self {
            Self::Gl(painter) => painter.destroy(),
            #[cfg(target_os = "windows")]
            Self::D3d11(_) => {}
        }
    }
}
