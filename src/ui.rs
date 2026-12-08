//! Slint presentation and event-loop adapter for the shared application.
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result};
use obsidian_core::{
    application::{
        Action, AddFriend, AppState, Application, BAN_HISTORY, ChannelAsk, ChannelInput,
        ClearAfter, Compose, DmScreen, Effect, INVITE_AGES, INVITE_USES, ListedCategory,
        MenuChoice, Navigation, NewDm, PersonAsk, Place, ProfileText, ProfileView, Relation,
        RoleInput, Search, TIMEOUT_TIMES,
    },
    backend::Backend,
    chat::{
        ChannelKind, ChannelSettings, ChatMessage, Command, Delivery, EmbedField, Event, Picture,
        Placement, Presence, ProfilePicture, ProfileRole, Role, VideoCommand,
    },
    clock, discord, links, mention,
    meter::{self, InputMeter},
    network::Network,
    runtime::BackgroundRuntime,
    sounds::{self, Sound, SoundSet},
    spoiler,
    voice::{self, Phase},
};
use slint::{
    ComponentHandle, Model, ModelRc, SharedString, VecModel, winit_030::WinitWindowAccessor,
};

use crate::drop::Drag;
use crate::{autostart, custom_emoji, emoji, emoji_text, graphics, zoom};

mod appearance;
#[cfg(feature = "discord")]
mod apps_menu;
mod away;
mod browser;
mod call_link;
mod call_timer;
mod callbacks;
mod channel_settings;
#[cfg(feature = "discord")]
mod devices;
mod emoji_animation;
mod game_mode;
mod games;
mod gifs;
mod gta;
#[cfg(feature = "discord")]
mod joining;
mod menus;
mod messages;
#[cfg(feature = "discord")]
mod modal;
#[cfg(windows)]
mod move_loop;
mod name_style;
mod obsidian;
mod pictures;
mod placement;
mod polls;
mod profile;
mod refresh;
mod saved;
#[cfg(feature = "discord")]
mod server_privacy;
mod server_settings;
mod shell;
mod speech;
mod spotify;
mod streamer_mode;
mod theme;
mod tiles;
mod title_bar;

use callbacks::bind_callbacks;
use messages::*;
use obsidian_ui::*;
pub(crate) use pictures::picture as slint_image;
use pictures::*;
use profile::*;
use refresh::{Reach, SidebarShown, SwitcherShown};
use tiles::{Focus, Pip, Stage, Tiles};

/// How the desktop window ended.
pub enum Exit {
    Closed,
    /// GPU rendering failed; restart with Skia Software for this reason.
    UseSoftware(String),
    /// The renderer setting changed; restart to use it.
    Restart,
}

/// Slint releases the first window after at most 500 ms of desktop appearance
/// queries; this leaves time for the window, its GPU surface and first frames.
/// Skia disables partial repainting while a rendering notifier is installed,
/// so startup is confirmed by the native window rather than by a frame.
const GPU_START_CONFIRMATION: Duration = Duration::from_secs(3);

pub fn run(
    runtime: BackgroundRuntime,
    root: PathBuf,
    preview: bool,
    renderer: Option<graphics::Renderer>,
    gpu_failure: Option<String>,
    background: bool,
    open_link: Option<String>,
) -> Result<Exit> {
    let (plan, placement, system_title_bar, mut instance) = {
        let mut layout = Layout::read(&root);
        let instance = if preview {
            crate::instance::Instance::default()
        } else {
            match crate::instance::claim(
                &root,
                !layout.multiple_windows,
                background,
                open_link.clone(),
            ) {
                crate::instance::Start::Run(instance) => instance,
                crate::instance::Start::Handed => return Ok(Exit::Closed),
            }
        };
        // An update downloaded last time installs now, before any window:
        // its installer closes this process and starts the new version.
        obsidian_core::update::set_version(env!("CARGO_PKG_VERSION"));
        #[cfg(feature = "discord")]
        if !preview {
            obsidian_core::discord_sounds::set_folder(&root);
            // A killed process leaves its call through this.
            let program = if cfg!(target_os = "linux") {
                Ok(PathBuf::from("/proc/self/exe"))
            } else {
                std::env::current_exe()
            };
            if let Ok(program) = program {
                obsidian_core::obsidian_discord::call_guard::enable(program);
            }
        }
        #[cfg(windows)]
        if !preview && let Some(pending) = obsidian_core::update::pending(&root) {
            match obsidian_core::update::apply(&pending, background) {
                Ok(()) => return Ok(Exit::Closed),
                Err(error) => {
                    tracing::warn!(error = format!("{error:#}"), "starting without the update")
                }
            }
        }
        let plan = graphics::plan(renderer, layout.gpu_rendering, gpu_failure);
        if plan.forget_gpu {
            layout.gpu_rendering = false;
            layout.write(&root);
        }
        title_bar::choose(layout.system_title_bar);
        (plan, layout.window, layout.system_title_bar, instance)
    };
    decode_into_slint_buffers();
    pictures::make_frames_in_slint_buffers();
    // Request the graphics API explicitly so Slint cannot silently replace a
    // failed GPU surface; Discord Obsidian owns the fallback and tells the user about it.
    // Windows draws the GPU setting with Direct3D 12; see [`graphics`].
    let selector = slint::BackendSelector::new().backend_name("winit".into());
    let (selector, renderer) = match plan.renderer {
        graphics::Renderer::Gpu if cfg!(windows) => (
            selector.renderer_name("skia".into()).require_d3d(),
            "skia-direct3d",
        ),
        graphics::Renderer::Gpu => (selector.renderer_name("skia-opengl".into()), "skia-opengl"),
        graphics::Renderer::Software => (
            selector.renderer_name("skia-software".into()),
            "skia-software",
        ),
    };
    selector
        .with_winit_window_attributes_hook(|attributes| {
            crate::instance::attributes(title_bar::attributes(crate::icon::attributes(attributes)))
        })
        .select()
        .context("could not select the Slint desktop backend")?;
    slint::set_xdg_app_id(crate::icon::APP_ID)
        .context("could not set Discord Obsidian's app ID")?;
    let gpu = plan.renderer == graphics::Renderer::Gpu;
    let failed = |error: slint::PlatformError, context: &'static str| -> Result<Exit> {
        let reason = error.to_string();
        if gpu {
            tracing::error!(%reason, "GPU rendering failed; restarting with Skia Software");
            Ok(Exit::UseSoftware(reason))
        } else {
            Err(anyhow::Error::new(error).context(context))
        }
    };
    // Started at sign-in, Discord Obsidian goes to the tray with the saved session.
    // Without one there's nothing to do there but sign in, which needs the window.
    let hidden =
        background && open_link.is_none() && !preview && obsidian_core::chat::can_restore(&root);
    // Before the window maps, as the desktop looks up its icon then.
    #[cfg(target_os = "linux")]
    if !preview {
        crate::desktop_entry::install();
    }
    let window = match obsidian::window() {
        Ok(window) => window,
        Err(error) => return failed(error, "could not create the Discord Obsidian window"),
    };
    title_bar::show(&window, system_title_bar);
    window.set_app_version(env!("CARGO_PKG_VERSION").into());
    if let Some(placement) = &placement {
        placement::place(&window, placement);
    }
    if !hidden && let Err(error) = window.show() {
        return failed(error, "could not show Discord Obsidian");
    }
    if !preview {
        AUTOSTART.set(autostart::SUPPORTED);
        PROTOCOL.set(cfg!(feature = "discord") && crate::protocol::SUPPORTED);
        if PROTOCOL.get() {
            crate::protocol::refresh(&root);
        }
        autostart::refresh();
    }
    prepare(&window);
    let adapter = Adapter::new(Arc::new(runtime), root, &window)?;
    bind_callbacks(&window, &adapter);
    #[cfg(windows)]
    if !preview {
        watch_updates(adapter.borrow().root.clone());
    }
    watch_window(&window, &adapter);
    adapter.borrow_mut().watch_away();
    adapter.borrow_mut().watch_talk_key(&window);
    adapter.borrow_mut().watch_shortcuts(&window);
    #[cfg(feature = "discord")]
    adapter.borrow().watch_streamer_tools();
    if !preview {
        adapter.borrow().show_whats_new(&window);
    }
    adapter.borrow().show_protocol(&window);
    if !preview {
        adapter.borrow_mut().pending_link = open_link;
    }
    adapter.borrow_mut().refresh(&window);
    if preview {
        adapter.borrow_mut().action(&window, Action::Preview);
    } else if obsidian_core::chat::can_restore(&adapter.borrow().root) {
        adapter.borrow_mut().action(&window, Action::Restore);
    } else {
        window.invoke_focus_sign_in();
    }
    let notice = SharedString::from(plan.notice.unwrap_or_default());
    window.set_graphics_notice(notice.clone());
    window.set_gpu_running(gpu);
    window.global::<Popup>().set_fade(gpu);
    // Slint 1.18 keeps its event loop running when it creates a window late and
    // the GPU surface fails, leaving no window. Check for the native window.
    let missing_window = Rc::new(Cell::new(false));
    if gpu && !hidden {
        let missing_window = missing_window.clone();
        let weak = window.as_weak();
        // A window already closed to the tray had appeared.
        slint::Timer::single_shot(GPU_START_CONFIRMATION, move || {
            if weak
                .upgrade()
                .is_some_and(|window| !window.window().has_winit_window())
            {
                missing_window.set(true);
                let _ = slint::quit_event_loop();
            }
        });
    }
    let shell = shell::Shell::new(window, adapter.clone(), notice, gpu);
    if hidden {
        shell.start_in_tray();
    }
    instance.listen(|launch| {
        let _ = slint::invoke_from_event_loop(move || shell::launched(launch));
    });
    tracing::info!(renderer, hidden, "starting the Slint desktop window");
    let _control = test_control().map(|path| control(path, shell.clone()));
    // Until quit: closing the window to the tray doesn't end Discord Obsidian.
    let result = slint::run_event_loop_until_quit();
    let restart = shell.restarting();
    let late_gpu_failure = shell.gpu_failure();
    drop(shell);
    let mut adapter = adapter.borrow_mut();
    placement::flush(&adapter);
    // The icon goes before Discord Obsidian does, not when Windows next looks at it.
    adapter.tray = None;
    adapter.quit_backend();
    // A window made late, as from the tray after starting in it, failed on the GPU.
    if result.is_ok()
        && let Some(reason) = late_gpu_failure
    {
        tracing::error!(%reason, "GPU rendering failed; restarting with Skia Software");
        return Ok(Exit::UseSoftware(reason));
    }
    match result {
        Err(error) => failed(error, "Slint's desktop event loop failed"),
        Ok(()) if missing_window.get() => failed(
            "the window did not appear".into(),
            "Discord Obsidian's window did not appear",
        ),
        Ok(()) if restart => Ok(Exit::Restart),
        Ok(()) => Ok(Exit::Closed),
    }
}

/// How long quitting waits for Discord to hear that this account left.
const QUIT_WAIT: Duration = Duration::from_secs(2);

/// How long after starting the first update check waits, and how often it
/// checks again while the app runs, in a call or not. An unchanged release
/// costs GitHub's limit nothing; see `update::Checker`.
#[cfg(windows)]
const UPDATE_FIRST_CHECK: std::time::Duration = std::time::Duration::from_secs(5);
#[cfg(windows)]
const UPDATE_EVERY: std::time::Duration = std::time::Duration::from_secs(60);

/// What this version changed, as its release notes say; see scripts/ship.ps1.
const WHATS_NEW: &str = include_str!("../packaging/whats-new.txt");

#[cfg(windows)]
thread_local! {
    /// The data folder updates download into, and the version downloaded,
    /// which every window shows: the first, and each made again after
    /// closing to the tray or starting in it.
    static UPDATES: RefCell<(Option<PathBuf>, String)> = const { RefCell::new((None, String::new())) };
}

/// Shows a downloaded update in `window`, and installs it from its pill.
#[cfg(windows)]
fn show_update(window: &ObsidianWindow) {
    UPDATES.with(|updates| window.set_update_version(updates.borrow().1.as_str().into()));
    window.on_apply_update(|| {
        let Some(root) = UPDATES.with(|updates| updates.borrow().0.clone()) else {
            return;
        };
        let Some(pending) = obsidian_core::update::pending(&root) else {
            return;
        };
        match obsidian_core::update::apply(&pending, false) {
            Ok(()) => {
                let _ = slint::quit_event_loop();
            }
            Err(error) => {
                tracing::warn!(error = format!("{error:#}"), "could not install the update")
            }
        }
    });
}

/// Checks for an update on a thread of its own, each minute, and shows the
/// rail's Update pill once one is downloaded, in a call or not, in whichever
/// window is open. Nothing installs by itself while the app runs: the pill
/// installs it and restarts when clicked, and otherwise the next start does,
/// before any window.
#[cfg(windows)]
fn watch_updates(root: PathBuf) {
    UPDATES.with(|updates| updates.borrow_mut().0 = Some(root.clone()));
    let _ = std::thread::Builder::new()
        .name("update-check".into())
        .spawn(move || {
            std::thread::sleep(UPDATE_FIRST_CHECK);
            let mut checker = match obsidian_core::update::Checker::new() {
                Ok(checker) => checker,
                Err(error) => {
                    tracing::warn!(error = format!("{error:#}"), "no update checks");
                    return;
                }
            };
            let mut shown = String::new();
            loop {
                match checker.check(&root) {
                    Ok(Some(pending)) if pending.version != shown => {
                        shown.clone_from(&pending.version);
                        let version = pending.version;
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(window) = shell::current_window() {
                                window.set_update_version(version.as_str().into());
                            }
                            UPDATES.with(|updates| updates.borrow_mut().1 = version);
                        });
                    }
                    Ok(_) => {}
                    Err(error) => tracing::info!(error = format!("{error:#}"), "no update check"),
                }
                std::thread::sleep(UPDATE_EVERY);
            }
        });
}

/// Only the private test compositor can request a different initial size.
fn isolated_display() -> bool {
    std::env::var("OBSIDIAN_FRAMEWORK_ISOLATED_DISPLAY").as_deref() == Ok("1")
}

fn prepare(window: &ObsidianWindow) {
    #[cfg(windows)]
    show_update(window);
    // The entry is the setting, so each window reads it as it is.
    let autostart = AUTOSTART.get();
    window.set_autostart_available(autostart);
    window.set_start_on_sign_in(autostart && autostart::enabled());
    // Without Matrix everything is Discord's, so its badge would say nothing.
    window
        .global::<Badges>()
        .set_discord(cfg!(feature = "matrix"));
    if isolated_display()
        && let Ok(size) = std::env::var("OBSIDIAN_UI_TEST_SIZE")
        && let Some((width, height)) = size.split_once('x')
        && let (Ok(width), Ok(height)) = (width.parse::<u32>(), height.parse::<u32>())
        && width >= 800
        && height >= 560
    {
        window
            .window()
            .set_size(slint::PhysicalSize::new(width, height));
    }
    window.set_emoji_font(emoji::family().into());
    emoji_text::register();
    copy_whole_messages(window);
    mark_autoscrolls(window);
    type_anywhere(window);
}

/// The most backend events applied together before the window refreshes, so
/// a long burst still lets the window keep up.
const EVENT_BATCH: usize = 256;

/// How long the zoom level shows after it changes.
const ZOOM_NOTE: Duration = Duration::from_millis(1200);

/// Follows the native window's focus, for notifications, zooms the window
/// with Ctrl and +, - and 0 or the scroll wheel, keeping the level in the
/// layout, opens the quick switcher with Ctrl+K, and takes files dropped on
/// it.
fn watch_window(window: &ObsidianWindow, adapter: &Rc<RefCell<Adapter>>) {
    use slint::winit_030::{
        EventResult,
        winit::{
            event::{ElementState, KeyEvent, MouseButton, WindowEvent},
            keyboard::{Key, KeyCode, NamedKey, PhysicalKey},
        },
    };
    /// The K key: the letter K in the keyboard's layout, or in a layout
    /// without Latin letters, the key in its place.
    fn is_k(key: &KeyEvent) -> bool {
        match &key.logical_key {
            Key::Character(text) if text.chars().all(|letter| letter.is_ascii_alphabetic()) => {
                text.eq_ignore_ascii_case("k")
            }
            _ => key.physical_key == PhysicalKey::Code(KeyCode::KeyK),
        }
    }
    let saved = zoom::saved(adapter.borrow().layout.zoom);
    let adapter = Rc::downgrade(adapter);
    let (to, weak) = (adapter.clone(), window.as_weak());
    DRAGGED.set(Some(Box::new(move |drag| {
        if let (Some(adapter), Some(window)) = (to.upgrade(), weak.upgrade()) {
            adapter.borrow_mut().drag(&window, drag);
        }
    })));
    // The winit window exists once the event loop runs.
    let weak = window.as_weak();
    slint::Timer::single_shot(Duration::ZERO, move || {
        let Some(window) = weak.upgrade() else { return };
        // A window that opens focused gets no event saying so, and animation
        // would wait for one; ask it instead.
        let focused = {
            use slint::winit_030::WinitWindowAccessor as _;
            window
                .window()
                .with_winit_window(|winit| winit.has_focus())
                .unwrap_or(false)
        };
        FOCUSED.set(focused);
        show_motion(&window);
        // The display's own scale factor, which the zoom multiplies.
        let base = Rc::new(Cell::new(window.window().scale_factor()));
        let level = Rc::new(Cell::new(
            saved
                .min(zoom::most(window.window().size(), base.get()))
                .max(zoom::LEVELS[0]),
        ));
        zoom::apply(window.window(), base.get(), level.get());
        let note = Rc::new(slint::Timer::default());
        let mut keys = zoom::Keys::default();
        let mut cursor = None;
        // The winit window exists by the first event it sends.
        #[cfg(target_os = "linux")]
        let mut watching = false;
        // Files dropped together arrive one at a time, then go as one drop.
        let dropped = Rc::new(RefCell::new(Vec::new()));
        let mut hovering = false;
        // winit doesn't say where files hover, so the pointer is asked.
        let pointer: Rc<RefCell<Option<crate::drop::Pointer>>> = Rc::default();
        let following = Rc::new(slint::Timer::default());
        let mut made = false;
        let placing = Rc::new(Cell::new(false));
        let weak = window.as_weak();
        window
            .window()
            .on_winit_window_event(move |slint_window, event| {
                // Slint gives the window its display's scale as winit makes it,
                // which can come after the zoom above, so the zoom goes back on
                // top with the window's first event. On Wayland a scale other
                // than 1 also comes as ScaleFactorChanged, below; 1 never does.
                if !made {
                    made = true;
                    let (weak, base, level) = (weak.clone(), base.clone(), level.clone());
                    slint::Timer::single_shot(Duration::ZERO, move || {
                        let Some(window) = weak.upgrade() else { return };
                        if std::env::var("SLINT_SCALE_FACTOR").is_err()
                            && let Some(scale) = window
                                .window()
                                .with_winit_window(|winit| winit.scale_factor() as f32)
                        {
                            base.set(scale);
                        }
                        zoom::apply(window.window(), base.get(), level.get());
                    });
                }
                #[cfg(target_os = "linux")]
                if !watching {
                    watching = true;
                    let weak = weak.clone();
                    slint::Timer::single_shot(Duration::ZERO, move || {
                        if let Some(window) = weak.upgrade() {
                            watch_wayland_drops(&window);
                        }
                    });
                }
                // winit takes drops on X11 and Windows; see watch_wayland_drops.
                match event {
                    WindowEvent::HoveredFile(_) if !hovering => {
                        hovering = true;
                        let found = slint_window
                            .with_winit_window(crate::drop::Pointer::of)
                            .flatten();
                        if let Some(moved) = found.as_ref().and_then(crate::drop::Pointer::at) {
                            dragged(moved);
                        }
                        if found.is_some() {
                            *pointer.borrow_mut() = found;
                            let pointer = pointer.clone();
                            following.start(
                                slint::TimerMode::Repeated,
                                Duration::from_millis(40),
                                move || {
                                    let moved = pointer.borrow().as_ref().and_then(|p| p.at());
                                    if let Some(moved) = moved {
                                        dragged(moved);
                                    }
                                },
                            );
                        }
                        dragged(Drag::Entered);
                    }
                    WindowEvent::HoveredFileCancelled => {
                        hovering = false;
                        following.stop();
                        pointer.take();
                        dragged(Drag::Left);
                    }
                    WindowEvent::DroppedFile(path) => {
                        hovering = false;
                        following.stop();
                        // Where it was let go.
                        if let Some(moved) = pointer.take().as_ref().and_then(|p| p.at()) {
                            dragged(moved);
                        }
                        if dropped.borrow().is_empty() {
                            let dropped = dropped.clone();
                            slint::Timer::single_shot(Duration::ZERO, move || {
                                dragged(Drag::Dropped(dropped.take()));
                            });
                        }
                        dropped.borrow_mut().push(path.clone());
                    }
                    _ => {}
                }
                if away::is_use(event)
                    && let (Some(adapter), Some(window)) = (adapter.upgrade(), weak.upgrade())
                    && let Ok(mut adapter) = adapter.try_borrow_mut()
                {
                    adapter.used(&window);
                }
                if let WindowEvent::Focused(focused) = event {
                    FOCUSED.set(*focused);
                    if let Some(window) = weak.upgrade() {
                        window.set_window_focused(*focused);
                        show_motion(&window);
                        if *focused {
                            attention(&window, false);
                        }
                        if let Some(adapter) = adapter.upgrade()
                            && let Ok(mut adapter) = adapter.try_borrow_mut()
                        {
                            adapter.action(&window, Action::WindowFocused(*focused));
                        }
                    }
                }
                if matches!(event, WindowEvent::Moved(_) | WindowEvent::Resized(_)) {
                    #[cfg(windows)]
                    move_loop::moved(&weak);
                    // Once for the events a move or resize sends together.
                    if !placing.replace(true) {
                        let (weak, adapter, placing) =
                            (weak.clone(), adapter.clone(), placing.clone());
                        slint::Timer::single_shot(Duration::ZERO, move || {
                            placing.set(false);
                            if let (Some(adapter), Some(window)) =
                                (adapter.upgrade(), weak.upgrade())
                            {
                                window.set_window_maximized(window.window().is_maximized());
                                placement::moved(&mut adapter.borrow_mut(), &window);
                            }
                        });
                    }
                }
                // Moving to a display of another density: Slint takes its scale,
                // and then the zoom goes back on top.
                if let WindowEvent::ScaleFactorChanged { scale_factor, .. } = event
                    && std::env::var("SLINT_SCALE_FACTOR").is_err()
                {
                    base.set(*scale_factor as f32);
                    let (weak, base, level) = (weak.clone(), base.clone(), level.clone());
                    slint::Timer::single_shot(Duration::ZERO, move || {
                        if let Some(window) = weak.upgrade() {
                            zoom::apply(window.window(), base.get(), level.get());
                        }
                    });
                }
                crate::push_to_talk::window_event(event);
                // While recording the push-to-talk key, the next key becomes
                // it, and Escape stops; either way only the recorder sees it.
                if let WindowEvent::KeyboardInput { event: key, .. } = event
                    && key.state == ElementState::Pressed
                    && let Some(window) = weak.upgrade()
                    && window.get_talk_recording()
                {
                    if !key.repeat {
                        window.set_talk_recording(false);
                        let recorded = (key.logical_key != Key::Named(NamedKey::Escape))
                            .then(|| crate::push_to_talk::Keybind::recorded(key))
                            .flatten();
                        if let Some(recorded) = recorded {
                            let (adapter, weak) = (adapter.clone(), weak.clone());
                            slint::Timer::single_shot(Duration::ZERO, move || {
                                if let (Some(adapter), Some(window)) =
                                    (adapter.upgrade(), weak.upgrade())
                                {
                                    adapter.borrow_mut().set_talk_key(&window, recorded);
                                }
                            });
                        }
                    }
                    return EventResult::PreventDefault;
                }
                // While recording a mute or deafen shortcut, the next key
                // with its modifiers becomes it, and Escape stops.
                if let WindowEvent::KeyboardInput { event: key, .. } = event
                    && key.state == ElementState::Pressed
                    && let Some(window) = weak.upgrade()
                    && window.get_shortcut_recording() != 0
                {
                    if !key.repeat {
                        let which = window.get_shortcut_recording();
                        let (ctrl, shift, alt) = keys.modifiers();
                        if key.logical_key == Key::Named(NamedKey::Escape) {
                            window.set_shortcut_recording(0);
                        } else if let Some(recorded) =
                            crate::hotkeys::Shortcut::recorded(key, ctrl, shift, alt)
                        {
                            window.set_shortcut_recording(0);
                            let (adapter, weak) = (adapter.clone(), weak.clone());
                            slint::Timer::single_shot(Duration::ZERO, move || {
                                if let (Some(adapter), Some(window)) =
                                    (adapter.upgrade(), weak.upgrade())
                                {
                                    adapter.borrow_mut().set_shortcut(
                                        &window,
                                        which,
                                        Some(recorded),
                                    );
                                }
                            });
                        }
                    }
                    return EventResult::PreventDefault;
                }
                // The mute and deafen shortcuts, while the window has the
                // focus; Windows' hook leaves these keys to it.
                if let WindowEvent::KeyboardInput { event: key, .. } = event
                    && let Some(state) = adapter.upgrade()
                {
                    let (ctrl, shift, alt) = keys.modifiers();
                    let toggle = state
                        .borrow()
                        .shortcuts
                        .as_ref()
                        .and_then(|watcher| watcher.focused(key, ctrl, shift, alt));
                    if let Some(toggle) = toggle
                        && let Some(window) = weak.upgrade()
                    {
                        match toggle {
                            crate::hotkeys::Toggle::Mute => window.invoke_toggle_mute(),
                            crate::hotkeys::Toggle::Deafen => window.invoke_toggle_deafen(),
                        }
                        return EventResult::PreventDefault;
                    }
                }
                // The mouse's back and forward buttons go back and forward,
                // as the title bar's arrows do, wherever the pointer is.
                if let WindowEvent::MouseInput {
                    state: ElementState::Pressed,
                    button: button @ (MouseButton::Back | MouseButton::Forward),
                    ..
                } = event
                {
                    let back = *button == MouseButton::Back;
                    if let Some(window) = weak.upgrade()
                        && window.get_workspace()
                        && !window.get_settings_open()
                        && if back {
                            window.get_can_go_back()
                        } else {
                            window.get_can_go_forward()
                        }
                    {
                        let weak = weak.clone();
                        slint::Timer::single_shot(Duration::ZERO, move || {
                            if let Some(window) = weak.upgrade() {
                                if back {
                                    window.invoke_go_back();
                                } else {
                                    window.invoke_go_forward();
                                }
                            }
                        });
                    }
                    return EventResult::PreventDefault;
                }
                // Ctrl+K opens the quick switcher, or closes it, wherever the
                // focus is, as in Discord; not over the settings or a link
                // that asks before it opens, which the window keeps. Those
                // the application keeps, it checks itself.
                if let WindowEvent::KeyboardInput { event: key, .. } = event
                    && key.state == ElementState::Pressed
                    && keys.control_only()
                    && is_k(key)
                    && let Some(window) = weak.upgrade()
                    && window.get_workspace()
                    && !window.get_settings_open()
                    && window.get_leaving_link().is_empty()
                {
                    if !key.repeat {
                        let (adapter, weak) = (adapter.clone(), weak.clone());
                        slint::Timer::single_shot(Duration::ZERO, move || {
                            if let (Some(adapter), Some(window)) =
                                (adapter.upgrade(), weak.upgrade())
                            {
                                adapter.borrow_mut().action(&window, Action::ToggleSwitcher);
                            }
                        });
                    }
                    return EventResult::PreventDefault;
                }
                let outcome = keys.event(event);
                // Shift turns a message's hover bar into its quick actions,
                // as in Discord's client, wherever the focus is.
                match event {
                    WindowEvent::CursorMoved { position, .. } => cursor = Some(*position),
                    WindowEvent::CursorLeft { .. } => cursor = None,
                    _ => {}
                }
                if let Some(window) = weak.upgrade()
                    && window.get_shift_held() != keys.shift()
                {
                    window.set_shift_held(keys.shift());
                    // The buttons change under a pointer that stays put, and
                    // Slint looks again only when it moves; ask it to now, so
                    // the tooltip and highlight belong to what a click does.
                    // Not while the keyboard walks the messages, whose choice
                    // a row newly under the pointer would take.
                    if let Some(position) = cursor
                        && !window.get_browsing()
                    {
                        let position =
                            position.to_logical::<f32>(f64::from(slint_window.scale_factor()));
                        let position = slint::LogicalPosition::new(position.x, position.y);
                        let weak = weak.clone();
                        slint::Timer::single_shot(Duration::ZERO, move || {
                            if let Some(window) = weak.upgrade() {
                                window.window().dispatch_event(
                                    slint::platform::WindowEvent::PointerMoved { position },
                                );
                            }
                        });
                    }
                }
                // Alt+Left and Alt+Right go back and forward through the
                // conversations visited, as in Discord.
                if let WindowEvent::KeyboardInput { event: key, .. } = event
                    && key.state == ElementState::Pressed
                    && keys.alt_only()
                    && let Key::Named(named @ (NamedKey::ArrowLeft | NamedKey::ArrowRight)) =
                        key.logical_key
                    && let Some(window) = weak.upgrade()
                    && window.get_workspace()
                    && !window.get_settings_open()
                {
                    if !key.repeat {
                        let action = if named == NamedKey::ArrowLeft {
                            Action::NavigateBack
                        } else {
                            Action::NavigateForward
                        };
                        let (adapter, weak) = (adapter.clone(), weak.clone());
                        slint::Timer::single_shot(Duration::ZERO, move || {
                            if let (Some(adapter), Some(window)) =
                                (adapter.upgrade(), weak.upgrade())
                            {
                                adapter.borrow_mut().action(&window, action);
                            }
                        });
                    }
                    return EventResult::PreventDefault;
                }
                let step = match outcome {
                    zoom::Outcome::Pass => return EventResult::Propagate,
                    zoom::Outcome::Taken => return EventResult::PreventDefault,
                    zoom::Outcome::Step(step) => step,
                };
                let most = zoom::most(slint_window.size(), base.get());
                let next = zoom::stepped(level.get(), step, most);
                if let Some(window) = weak.upgrade() {
                    window.set_zoom_note(format!("{}%", (next * 100.).round()).into());
                    let weak = weak.clone();
                    note.start(slint::TimerMode::SingleShot, ZOOM_NOTE, move || {
                        if let Some(window) = weak.upgrade() {
                            window.set_zoom_note(SharedString::default());
                        }
                    });
                }
                if next != level.get() {
                    level.set(next);
                    zoom::apply(slint_window, base.get(), next);
                    if let Some(adapter) = adapter.upgrade() {
                        let mut adapter = adapter.borrow_mut();
                        adapter.layout.zoom = Some(next);
                        adapter.layout.write(&adapter.root);
                    }
                }
                EventResult::PreventDefault
            });
    });
}

/// Files dragged over the window, which the current window takes.
fn dragged(drag: Drag) {
    DRAGGED.with_borrow(|dragged| {
        if let Some(dragged) = dragged {
            dragged(drag);
        }
    });
}

/// On Wayland, where winit takes no drops, a data device on winit's own
/// connection does, once for every window, as it's the seat's.
#[cfg(target_os = "linux")]
fn watch_wayland_drops(window: &ObsidianWindow) {
    use slint::winit_030::WinitWindowAccessor;
    use slint::winit_030::winit::raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
    thread_local! {
        static WATCHING: Cell<bool> = const { Cell::new(false) };
    }
    if WATCHING.get() {
        return;
    }
    let found = window.window().with_winit_window(|window| {
        match window.display_handle().map(|handle| handle.as_raw()) {
            Ok(RawDisplayHandle::Wayland(handle)) => Some(handle.display),
            _ => None,
        }
    });
    let Some(Some(display)) = found else {
        return;
    };
    WATCHING.set(true);
    // SAFETY: winit's display stays connected while its event loop runs,
    // which is as long as Discord Obsidian does.
    unsafe {
        crate::drop::wayland::watch(display, |drag| {
            let _ = slint::invoke_from_event_loop(move || dragged(drag));
        });
    }
}

thread_local! {
    /// Takes files dragged over the window; see [`dragged`].
    static DRAGGED: RefCell<Option<TakeDrag>> = const { RefCell::new(None) };
    /// Whether Discord Obsidian's window has the keyboard focus, so notifications can wait.
    static FOCUSED: Cell<bool> = const { Cell::new(false) };
    /// Settings offer starting at sign-in: the platform can, and this isn't the preview.
    static AUTOSTART: Cell<bool> = const { Cell::new(false) };
    /// Settings offer claiming Discord's protocol links: the platform
    /// can, this build speaks Discord, and this isn't the preview.
    static PROTOCOL: Cell<bool> = const { Cell::new(false) };
    /// When animations play, as the settings say.
    static ANIMATE: Cell<Animate> = const { Cell::new(Animate::Focused) };
    /// Game Mode is on: a game runs and the setting allows it. Animations
    /// hold still, and only mentions and DMs sound or notify.
    static GAMING: Cell<bool> = const { Cell::new(false) };
    /// Opens a conversation from a clicked notification, in the current window.
    static OPEN: RefCell<Option<OpenRoom>> = const { RefCell::new(None) };
}

type OpenRoom = Box<dyn Fn(String)>;
type TakeDrag = Box<dyn Fn(Drag)>;

fn open_from_notification(room: String) {
    OPEN.with(|open| {
        if let Some(open) = open.borrow().as_ref() {
            open(room);
        }
    });
}

/// Sends keys nothing took, such as after a menu closes, to the composer, as Discord does.
fn type_anywhere(window: &ObsidianWindow) {
    let window = window.as_weak();
    i_slint_core::obsidian_typing::on_unclaimed(move |text| {
        let Some(window) = window.upgrade() else {
            return false;
        };
        if text.chars().eq([char::from(slint::platform::Key::Escape)]) {
            return window.invoke_escape_composing();
        }
        // Stepping through the messages, only letters and digits leave them.
        if window.get_browsing() && !text.chars().all(|c| c.is_ascii_alphanumeric()) {
            return false;
        }
        // Holding the key to talk shouldn't also write it.
        if window.get_voice_active()
            && !window.get_muted()
            && crate::push_to_talk::pressed_talk_key()
        {
            return false;
        }
        window.invoke_type_into_composer()
    });
}

/// Lets a selection of text copy the messages it covers whole, including those scrolled out of
/// view, which the list no longer shows.
fn copy_whole_messages(window: &ObsidianWindow) {
    let window = window.as_weak();
    i_slint_core::obsidian_selection::set_row_text(move |row| {
        Some(message_text(
            &window.upgrade()?.get_messages().row_data(row)?,
        ))
    });
}

/// Marks where a middle click started scrolling, until the scroll ends.
fn mark_autoscrolls(window: &ObsidianWindow) {
    let window = window.as_weak();
    i_slint_core::obsidian_autoscroll::on_marker(move |scrolled, marker| {
        let Some(window) = window.upgrade() else {
            return;
        };
        if !std::ptr::eq(scrolled, window.window()) {
            return;
        }
        let shown = window.global::<Autoscroll>();
        if let Some(marker) = marker {
            shown.set_x(marker.position.x);
            shown.set_y(marker.position.y);
            shown.set_vertical(marker.vertical);
            shown.set_horizontal(marker.horizontal);
        }
        shown.set_shown(marker.is_some());
    });
}

/// A message as a selection covering it copies it, reading as its row shows it: texts beside
/// each other joined by a space, others by line breaks, and each picture as `[Picture]`.
fn message_text(row: &MessageRow) -> String {
    let plain = i_slint_core::obsidian_selection::plain;
    let mut lines = Vec::new();
    if row.first {
        lines.push(format!(
            "{} {}",
            plain(&row.author_styled),
            plain(&row.time_styled)
        ));
    }
    // Text in blocks reads as each block's.
    let text = |styled: &slint::StyledText, blocks: &ModelRc<TextBlock>| {
        if blocks.row_count() == 0 {
            return plain(styled);
        }
        let blocks: Vec<String> = blocks.iter().map(|block| plain(&block.text)).collect();
        blocks.join("\n")
    };
    if !row.body.is_empty() {
        lines.push(text(&row.styled, &row.blocks));
    }
    let pictures = |count: usize| std::iter::repeat_n("[Picture]".to_string(), count);
    lines.extend(pictures(row.images.row_count()));
    for embed in row.embeds.iter() {
        let mut card = Vec::new();
        let texts = [
            (embed.has_provider, &embed.provider),
            (embed.has_author, &embed.author),
            (embed.has_title, &embed.title),
        ];
        card.extend(
            texts
                .iter()
                .filter(|(shown, _)| *shown)
                .map(|(_, text)| plain(text)),
        );
        if embed.has_description {
            card.push(text(&embed.description, &embed.description_blocks));
        }
        for fields in embed.field_rows.iter() {
            let (names, values): (Vec<_>, Vec<_>) = fields
                .fields
                .iter()
                .map(|field| (plain(&field.name), text(&field.value, &field.value_blocks)))
                .unzip();
            card.push(names.join(" "));
            card.push(values.join(" "));
        }
        card.extend(pictures(embed.images.row_count()));
        if embed.has_footer {
            card.push(plain(&embed.footer));
        }
        // The thumbnail sits level with the card's first text, to its right.
        if embed.has_thumbnail {
            card.insert(card.len().min(1), "[Picture]".into());
        }
        lines.extend(card);
    }
    for card in row.cards.iter() {
        for each in card.rows.iter() {
            lines.extend(each.blocks.iter().map(|block| plain(&block.text)));
            if each.has_thumbnail {
                lines.push("[Picture]".into());
            }
            lines.extend(pictures(each.images.row_count()));
            lines.extend(each.files.iter().map(|file| file.name.to_string()));
            let buttons = each
                .buttons
                .iter()
                .chain(each.has_button.then_some(each.button.clone()));
            let labels: Vec<_> = buttons.map(|button| button.label.to_string()).collect();
            if !labels.is_empty() {
                lines.push(labels.join(" "));
            }
            if !each.select.is_empty() {
                lines.push(each.select.to_string());
            }
        }
    }
    lines.join("\n")
}

/// A command file through which the private test compositor can hide, destroy
/// and recreate the window while Discord Obsidian keeps running, close it as its close
/// button does and open it as the tray does, and add a file to the next
/// message with `stage PATH`, as a paste would: the private display has no
/// clipboard, file chooser or window decorations to do it with.
fn test_control() -> Option<PathBuf> {
    isolated_display()
        .then(|| std::env::var_os("OBSIDIAN_UI_TEST_CONTROL"))
        .flatten()
        .map(PathBuf::from)
}

/// Run each new line of the command file.
fn control(path: PathBuf, shell: Rc<shell::Shell>) -> slint::Timer {
    let handled = Cell::new(0);
    let timer = slint::Timer::default();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(500),
        move || {
            let Ok(text) = std::fs::read_to_string(&path) else {
                return;
            };
            for command in text.lines().skip(handled.get()) {
                handled.set(handled.get() + 1);
                tracing::info!(command, "test window control");
                let window = shell.window();
                let adapter = &shell.adapter;
                let result = match command {
                    "hide" => window.map_or(Ok(()), |window| window.hide()),
                    "show" => window.map_or(Ok(()), |window| window.show()),
                    // Drops the window without giving the memory back, which
                    // `trim` then does.
                    "destroy" => {
                        drop(window);
                        shell.drop_window();
                        Ok(())
                    }
                    // As the window's close button: to the tray, or quit.
                    "close" => {
                        drop(window);
                        shell.close();
                        Ok(())
                    }
                    // As the tray's Open Discord Obsidian.
                    "create" | "open" => {
                        drop(window);
                        shell.open();
                        Ok(())
                    }
                    "trim" => {
                        trim();
                        Ok(())
                    }
                    "stats" => {
                        allocator_stats();
                        Ok(())
                    }
                    // `theme ID` chooses a theme, built in or custom, as Appearance does.
                    command if command.starts_with("theme ") => {
                        let id = &command["theme ".len()..];
                        match window {
                            Some(window) if !adapter.borrow_mut().choose_theme(&window, id) => {
                                Err("no such theme".into())
                            }
                            _ => Ok(()),
                        }
                    }
                    "quit" => slint::quit_event_loop().map_err(|error| error.to_string().into()),
                    // `pick avatar PATH` or `pick banner PATH` chooses a
                    // picture in the server profile editor, `pick icon PATH`
                    // a server's icon in its settings, and `pick emoji` and
                    // `pick sticker` a new emoji's or sticker's.
                    command if command.starts_with("pick ") => {
                        let (kind, path) =
                            command["pick ".len()..].split_once(' ').unwrap_or_default();
                        let path = PathBuf::from(path);
                        let action = match kind {
                            "icon" => Action::PickServerPicture {
                                kind: obsidian_core::chat::ServerPicture::Icon,
                                path,
                            },
                            "server-banner" => Action::PickServerPicture {
                                kind: obsidian_core::chat::ServerPicture::Banner,
                                path,
                            },
                            "splash" => Action::PickServerPicture {
                                kind: obsidian_core::chat::ServerPicture::Splash,
                                path,
                            },
                            "role-icon" => Action::PickServerPicture {
                                kind: obsidian_core::chat::ServerPicture::RoleIcon,
                                path,
                            },
                            "emoji" => Action::PickServerPicture {
                                kind: obsidian_core::chat::ServerPicture::Emoji,
                                path,
                            },
                            "sticker" => Action::PickServerPicture {
                                kind: obsidian_core::chat::ServerPicture::Sticker,
                                path,
                            },
                            "banner" => Action::PickProfilePicture {
                                kind: ProfilePicture::Banner,
                                path,
                            },
                            _ => Action::PickProfilePicture {
                                kind: ProfilePicture::Avatar,
                                path,
                            },
                        };
                        if let Some(window) = window {
                            adapter.borrow_mut().action(&window, action);
                        }
                        Ok(())
                    }
                    command if command.starts_with("stage ") => {
                        if let Some(window) = window {
                            let path = PathBuf::from(&command["stage ".len()..]);
                            adapter
                                .borrow_mut()
                                .action(&window, Action::Stage(vec![path]));
                        }
                        Ok(())
                    }
                    // A file for the thread beside's next message.
                    command if command.starts_with("stage-aside ") => {
                        if let Some(window) = window {
                            let path = PathBuf::from(&command["stage-aside ".len()..]);
                            adapter
                                .borrow_mut()
                                .action(&window, Action::StageAside(vec![path]));
                        }
                        Ok(())
                    }
                    _ => Ok(()),
                };
                if let Err(error) = result {
                    tracing::error!(command, %error, "test window control failed");
                }
            }
        },
    );
    timer
}

/// Return freed heap pages to the system, to separate memory still in use from
/// memory glibc keeps for reuse.
fn trim() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> std::ffi::c_int;
        }
        // SAFETY: malloc_trim only releases free memory held by the allocator.
        unsafe { malloc_trim(0) };
    }
}

/// Print the allocator's per-arena totals to standard error: memory held from
/// the system against memory in use.
fn allocator_stats() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            fn malloc_stats();
        }
        // SAFETY: malloc_stats only reads allocator state and writes to stderr.
        unsafe { malloc_stats() };
    }
}

/// The layout a person chose, such as the sidebar width, kept beside the session.
const LAYOUT: &str = "layout.json";

#[derive(Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct Layout {
    sidebar_width: Option<f32>,
    /// The width of a Discord thread shown beside its channel.
    aside_width: Option<f32>,
    /// The expression picker's width, the GIFs and the emoji alike, as its
    /// left edge last dragged it wider. `gif_picker_width` named it while only
    /// the GIFs took it.
    #[serde(alias = "gif_picker_width")]
    picker_width: Option<f32>,
    /// The member list shows until someone closes it.
    members_hidden: bool,
    /// So does the profile beside a one-to-one DM.
    profile_panel_hidden: bool,
    /// How far the whole window is zoomed, as one of [`zoom::LEVELS`]; 100%
    /// unless changed.
    zoom: Option<f32>,
    /// Each server's last selected channel, by server ID.
    channels: HashMap<String, String>,
    /// Each server's collapsed channel categories, by server ID: a Discord
    /// category by its room id, any other by its heading.
    collapsed: HashMap<String, std::collections::BTreeSet<String>>,
    /// The rail's open folders, by folder ID.
    open_folders: std::collections::BTreeSet<String>,
    /// How often this device added each reaction, for the frequent reactions.
    reactions: HashMap<String, u32>,
    /// List Discord channels hidden from this account, locked.
    show_hidden_channels: bool,
    /// Reading in Discord Obsidian marks Discord channels read on Discord; on unless turned off.
    sync_discord_reads: Option<bool>,
    /// Discord shows this account idle after 10 minutes nobody uses Discord Obsidian;
    /// on unless turned off.
    show_idle: Option<bool>,
    /// Games this device names itself: an executable, by file name or full
    /// path, and the game to show for it.
    game_executables: Vec<(String, String)>,
    /// Messages from people this account blocked don't show at all.
    hide_blocked: bool,
    /// A call from someone's menu starts without asking first.
    skip_call_prompt: bool,
    /// The member list's Activity panel shows only its header.
    activity_cards_hidden: bool,
    /// A message that notifies while Discord Obsidian isn't in front flashes the
    /// taskbar; on unless turned off.
    flash_taskbar: Option<bool>,
    /// DMs pinned to the top of the DM list, by room ID, the first pinned first.
    pinned: Vec<String>,
    /// Message times as 9:41 PM rather than 21:41.
    twelve_hour_clock: bool,
    /// Message times with their seconds, as 21:41:05.
    clock_seconds: bool,
    /// The order of day, month and year, as an index into
    /// [`obsidian_core::clock::DateFormat::ALL`]; follows the clock unless chosen.
    date_format: Option<i32>,
    /// Message text: 0 small, 1 default, 2 large.
    text_size: Option<i32>,
    /// Link previews under messages; on unless turned off.
    link_previews: Option<bool>,
    /// Replies mention the person they reply to; on unless turned off.
    reply_ping: Option<bool>,
    /// Tracking comes out of links in sent messages; on unless turned off.
    strip_tracking: Option<bool>,
    /// The rail's order as moved on this device: server and folder ids.
    #[serde(default)]
    server_order: Vec<String>,
    /// The Message Logger add-on's switches.
    #[serde(default)]
    message_logger: MessageLogger,
    /// The add-ons that change what's sent, and their settings.
    #[serde(default)]
    addons: Addons,
    /// Nameplates show; on unless turned off.
    nameplates: Option<bool>,
    /// The Game Activity Toggle add-on's button beside mute and deafen; on
    /// unless turned off.
    game_toggle: Option<bool>,
    /// The Who's Watching add-on's Spectators row in the voice panel; on
    /// unless turned off.
    whos_watching: Option<bool>,
    /// The voice channel this account was connected to, until it left: offered
    /// back after a restart, as Discord's notice does.
    last_voice: Option<String>,
    /// When animations play.
    animate: Animate,
    /// Accessibility's "Enable Reduced Motion": the window's transitions
    /// take no time.
    reduce_motion: bool,
    /// Accessibility's Role Colors: 0 in names, 1 beside them, 2 not shown.
    role_colors: u8,
    /// Game Mode, while a game runs; on unless turned off.
    game_mode: Option<bool>,
    /// Discord's Streamer Mode and what it hides.
    streamer_mode: streamer_mode::StreamerMode,
    /// Joining a call turns the microphone on; on unless turned off.
    unmute_on_join: Option<bool>,
    /// Joining a call deafens.
    deafen_on_join: bool,
    /// What takes out noise in Discord calls in Custom: DeepFilterNet, where
    /// Discord runs Krisp, unless changed.
    noise_suppression: obsidian_core::noise::Suppressor,
    /// The rest of Discord's voice settings.
    voice: VoiceSettings,
    /// The quietest speech Discord calls send, in dBFS; -60 unless changed.
    input_sensitivity: Option<i32>,
    /// Whether calls send the voice the gate hears or only while a key is
    /// held, the key, and how long the microphone sends after it comes up,
    /// in ms; Discord's 20 unless changed.
    input_mode: InputMode,
    push_to_talk_key: Option<crate::push_to_talk::Keybind>,
    /// The version whose "What's new" was dismissed.
    seen_version: Option<String>,
    /// Shortcuts that toggle mute and deafen in any app; none unless set.
    mute_shortcut: Option<crate::hotkeys::Shortcut>,
    deafen_shortcut: Option<crate::hotkeys::Shortcut>,
    push_to_talk_release_delay: Option<u32>,
    /// How loud every call sends the microphone and plays, as sliders'
    /// percentages from 0% to 200%; 100% unless changed.
    microphone_volume: Option<u8>,
    speaker_volume: Option<u8>,
    /// How loud people sound in calls, and their streams, by Discord or
    /// Matrix user id; see [`obsidian_core::volume`]. Unlisted people are as they
    /// come.
    volumes: std::collections::BTreeMap<String, f32>,
    stream_volumes: std::collections::BTreeMap<String, f32>,
    /// Those muted for this account alone, from their menu in a call.
    muted_people: std::collections::BTreeSet<String>,
    /// Those whose soundboard sounds this account doesn't hear, from the
    /// same menu.
    soundboard_muted_people: std::collections::BTreeSet<String>,
    /// Others see when this account is typing; on unless turned off.
    share_typing: Option<bool>,
    /// Desktop notifications, and whether they say what messages say; on unless
    /// turned off.
    notifications: Option<bool>,
    notification_text: Option<bool>,
    /// Whether notifications played the desktop's sound, before Discord Obsidian had its own;
    /// read once, to keep messages quiet for someone who turned it off.
    #[serde(skip_serializing)]
    notification_sound: Option<bool>,
    /// The instrument Discord Obsidian's sounds play on, and how loud they are as a slider's
    /// percentage from 0% to 200%; [`DEFAULT_SOUND_VOLUME`] unless changed.
    sound_set: SoundSet,
    /// Whether Discord's sounds have been chosen once for a layout from
    /// before they were offered, which had Discord Obsidian's own.
    discord_sounds: bool,
    sound_volume: Option<u8>,
    /// Each sound has its own volume too, against that one; [`Self::each_sound`]
    /// holds them.
    adjust_each_sound: bool,
    /// Each sound's own volume as a percentage up to 100%, if it isn't 100%.
    each_sound: std::collections::BTreeMap<Sound, u8>,
    /// Discord Obsidian draws with Skia GPU from its next start; see [`graphics`].
    gpu_rendering: bool,
    /// Screen sharing encodes on the GPU where it has an encoder; on unless
    /// turned off.
    gpu_encoding: Option<bool>,
    /// The theme chosen, by its id; Discord's Dark unless chosen.
    theme: Option<String>,
    /// Discord's "Sync with computer": the theme follows the system's dark
    /// or light mode, as Discord's Dark or Light.
    theme_sync: bool,
    /// The person's own themes, in the order Appearance shows them.
    custom_themes: Vec<theme::Custom>,
    /// Closing the window leaves Discord Obsidian in the system tray; on unless turned off.
    close_to_tray: Option<bool>,
    /// Starting Discord Obsidian again on this folder starts another, rather than
    /// showing the running one's window; see [`crate::instance`].
    multiple_windows: bool,
    /// Menus offer Copy ID, as Discord's Developer Mode does; off unless
    /// turned on.
    developer_mode: bool,
    /// The desktop draws the window's title bar; unset, Discord Obsidian draws its own
    /// on desktops that give windows one. See [`title_bar`].
    system_title_bar: Option<bool>,
    /// Where the window was when Discord Obsidian last ran, and how big.
    window: Option<placement::Placement>,
}

/// Discord Obsidian's sounds start as they're made: 12 dB under full scale at the loudest.
const DEFAULT_SOUND_VOLUME: u8 = 100;

/// The noise suppression dropdown's choices, in the order Discord's shows
/// them: its Krisp, Standard and None.
const SUPPRESSORS: [obsidian_core::noise::Suppressor; 3] = [
    obsidian_core::noise::Suppressor::DeepFilterNet,
    obsidian_core::noise::Suppressor::Standard,
    obsidian_core::noise::Suppressor::Off,
];
const PROFILES: [obsidian_core::noise::Profile; 3] = [
    obsidian_core::noise::Profile::VoiceIsolation,
    obsidian_core::noise::Profile::Studio,
    obsidian_core::noise::Profile::Custom,
];

/// Discord's voice settings beside the suppressor, with its defaults: the
/// input profile, Custom's switches, and the advanced voice settings.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct VoiceSettings {
    profile: obsidian_core::noise::Profile,
    echo_cancellation: bool,
    gain_control: bool,
    auto_sensitivity: bool,
    voice_activity: bool,
    bypass_processing: bool,
    device_suggestions: bool,
    silence_warning: bool,
    switch_warning: bool,
    /// Global Attenuation, in percent; 0 turns it off.
    attenuation: u8,
    attenuate_self: bool,
    attenuate_others: bool,
    quality_of_service: bool,
    /// Discord's Stream Attenuation, from a stream's menu: streams play
    /// lower while people talk.
    stream_attenuation: bool,
}

impl Default for VoiceSettings {
    fn default() -> Self {
        Self {
            profile: obsidian_core::noise::Profile::Custom,
            echo_cancellation: true,
            gain_control: true,
            auto_sensitivity: true,
            voice_activity: true,
            bypass_processing: true,
            device_suggestions: true,
            silence_warning: true,
            switch_warning: true,
            attenuation: 0,
            attenuate_self: false,
            attenuate_others: true,
            quality_of_service: false,
            stream_attenuation: true,
        }
    }
}

impl VoiceSettings {
    /// Hands these to calls.
    fn apply(&self) {
        use obsidian_core::noise;
        noise::set_profile(self.profile);
        noise::set_echo_cancellation(self.echo_cancellation);
        noise::set_gain_control(self.gain_control);
        noise::set_auto_sensitivity(self.auto_sensitivity);
        noise::set_voice_activity(self.voice_activity);
        noise::set_bypass_system_processing(self.bypass_processing);
        noise::set_silence_warning(self.silence_warning);
        noise::set_switch_warning(self.switch_warning);
        noise::set_attenuation(self.attenuation, self.attenuate_self, self.attenuate_others);
        noise::set_quality_of_service(self.quality_of_service);
        obsidian_core::volume::set_stream_attenuation(
            self.stream_attenuation,
            STREAM_ATTENUATION_STRENGTH,
        );
        // Matrix calls even the voice out with Discord Obsidian's leveling,
        // as Discord's gain control does.
        obsidian_core::leveling::set_enabled(noise::processing().gain_control);
    }

    fn show(&self, window: &ObsidianWindow) {
        window.set_input_profile(choice(&PROFILES, self.profile));
        window.set_echo_cancellation(self.echo_cancellation);
        window.set_gain_control(self.gain_control);
        window.set_auto_sensitivity(self.auto_sensitivity);
        window.set_voice_activity(self.voice_activity);
        window.set_bypass_processing(self.bypass_processing);
        window.set_device_suggestions(self.device_suggestions);
        window.set_silence_warning(self.silence_warning);
        window.set_switch_warning(self.switch_warning);
        window.set_attenuation(i32::from(self.attenuation));
        window.set_attenuate_self(self.attenuate_self);
        window.set_attenuate_others(self.attenuate_others);
        window.set_quality_of_service(self.quality_of_service);
        window.set_stream_attenuation(self.stream_attenuation);
    }

    fn chosen(window: &ObsidianWindow) -> Self {
        Self {
            profile: chosen(&PROFILES, window.get_input_profile()),
            echo_cancellation: window.get_echo_cancellation(),
            gain_control: window.get_gain_control(),
            auto_sensitivity: window.get_auto_sensitivity(),
            voice_activity: window.get_voice_activity(),
            bypass_processing: window.get_bypass_processing(),
            device_suggestions: window.get_device_suggestions(),
            silence_warning: window.get_silence_warning(),
            switch_warning: window.get_switch_warning(),
            attenuation: window.get_attenuation().clamp(0, 100) as u8,
            attenuate_self: window.get_attenuate_self(),
            attenuate_others: window.get_attenuate_others(),
            quality_of_service: window.get_quality_of_service(),
            stream_attenuation: window.get_stream_attenuation(),
        }
    }
}

/// Discord's Stream Attenuation strength, as its client starts.
const STREAM_ATTENUATION_STRENGTH: u32 = 50;

/// Custom's suppressor as the dropdown shows it: RNNoise, which it no
/// longer offers, shows as Standard.
fn shown_suppressor(
    suppressor: obsidian_core::noise::Suppressor,
) -> obsidian_core::noise::Suppressor {
    match suppressor {
        obsidian_core::noise::Suppressor::RNNoise => obsidian_core::noise::Suppressor::Standard,
        other => other,
    }
}

/// How calls decide when to send the microphone, as Discord's Input Mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum InputMode {
    #[default]
    VoiceActivity,
    PushToTalk,
}

const INPUT_MODES: [InputMode; 2] = [InputMode::VoiceActivity, InputMode::PushToTalk];

/// When GIFs, animated emoji and stickers play. Held still, an animation
/// decodes no frame past the one showing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
enum Animate {
    /// While Discord Obsidian's window has the focus, as in Discord, so they hold still
    /// on another screen.
    #[default]
    Focused,
    Always,
    Never,
}

/// The animation settings' choices, in the order they show.
const ANIMATES: [Animate; 3] = [Animate::Focused, Animate::Always, Animate::Never];

/// Asks the desktop to flash Discord Obsidian's taskbar entry, or stops it: an urgency
/// hint on X11, an activation request on Wayland, a flash on Windows.
fn attention(window: &ObsidianWindow, wanted: bool) {
    use slint::winit_030::winit::window::UserAttentionType;
    window.window().with_winit_window(|winit| {
        winit.request_user_attention(wanted.then_some(UserAttentionType::Informational));
    });
}

/// Plays animations or holds them still, as the setting and the focus say.
fn show_motion(window: &ObsidianWindow) {
    let playing = !GAMING.get()
        && match ANIMATE.get() {
            Animate::Focused => FOCUSED.get(),
            Animate::Always => true,
            Animate::Never => false,
        };
    window.global::<Motion>().set_playing(playing);
    // Animated emoji hold still with everything else, at once rather than at
    // the next refresh.
    i_slint_core::obsidian_emoji::set_playing(playing);
}

/// Where a setting's value is among its choices.
fn choice<T: PartialEq>(choices: &[T], value: T) -> i32 {
    choices
        .iter()
        .position(|choice| *choice == value)
        .unwrap_or(0) as i32
}

/// Calls send the microphone and play at the volume sliders' values.
fn play_call_volumes(window: &ObsidianWindow) {
    let gain = |value: i32| obsidian_core::volume::from_slider(value.clamp(0, 200) as f32);
    obsidian_core::volume::set_microphone(gain(window.get_microphone_volume()));
    obsidian_core::volume::set_speakers(gain(window.get_speaker_volume()));
}

/// The choice a setting shows at an index; the first if there's none.
fn chosen<T: Copy>(choices: &[T], index: i32) -> T {
    choices
        .get(usize::try_from(index).unwrap_or(0))
        .copied()
        .unwrap_or(choices[0])
}

impl Layout {
    /// Hands the date format to what formats times.
    fn apply_date_format(&self) {
        clock::set_date_format(self.date_format.and_then(|index| {
            clock::DateFormat::ALL
                .get(usize::try_from(index).ok()?)
                .copied()
        }));
    }

    /// The voice gate's sensitivity, in whole dBFS from -100 to 0.
    fn sensitivity(&self) -> i32 {
        self.input_sensitivity
            .unwrap_or(obsidian_core::noise::DEFAULT_SENSITIVITY as i32)
            .clamp(-100, 0)
    }

    /// How long the microphone sends after the push-to-talk key comes up, in ms.
    fn release_delay(&self) -> u32 {
        self.push_to_talk_release_delay
            .unwrap_or(obsidian_core::push_to_talk::DEFAULT_RELEASE_DELAY)
            .min(obsidian_core::push_to_talk::MOST_RELEASE_DELAY)
    }

    fn read(root: &std::path::Path) -> Self {
        let mut layout: Self = std::fs::read(root.join(LAYOUT))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        if layout.notification_sound.take() == Some(false) {
            layout.adjust_each_sound = true;
            layout.each_sound.insert(Sound::Message, 0);
            layout.each_sound.insert(Sound::Mention, 0);
        }
        theme::tidy(&mut layout.custom_themes);
        // Discord's sounds became the default; everyone gets them once, and
        // may choose another set after.
        if !layout.discord_sounds {
            layout.discord_sounds = true;
            layout.sound_set = SoundSet::Discord;
        }
        layout
    }

    /// Shows the custom games, and has detection use them.
    fn apply_custom_games(&self, window: &ObsidianWindow) {
        window.set_game_executables(ModelRc::new(VecModel::from(
            self.game_executables
                .iter()
                .map(|(executable, text)| GameExecutable {
                    executable: executable.as_str().into(),
                    text: text.as_str().into(),
                })
                .collect::<Vec<_>>(),
        )));
        discord::set_custom_games(&self.game_executables);
    }

    /// A sound's own volume as a percentage: 100% unless adjusted.
    fn each_sound(&self, sound: Sound) -> u8 {
        self.each_sound
            .get(&sound)
            .copied()
            .filter(|_| self.adjust_each_sound)
            .unwrap_or(100)
    }

    /// How loud a sound plays, as a gain.
    fn sound_gain(&self, sound: Sound) -> f32 {
        sounds::gain(self.sound_volume.unwrap_or(DEFAULT_SOUND_VOLUME))
            * sounds::gain(self.each_sound(sound))
    }

    // Appearance checks can apply these preferences without changing global audio gains.
    fn apply_appearance(&self, window: &ObsidianWindow) {
        // Before the first frame, which the event loop draws. A window made
        // again, after closing to the tray, keeps the theme this way too.
        let default_theme = window
            .global::<ClientStyle>()
            .get_enabled()
            .then_some("dark");
        let wanted = if self.theme_sync {
            Some(theme::synced(theme::system_dark(window)))
        } else {
            self.theme.as_deref().or(default_theme)
        };
        let (id, chosen) = theme::chosen(wanted, &self.custom_themes);
        chosen.apply(window);
        window.set_theme_id(id.into());
        window.set_theme_sync(self.theme_sync);
        theme::show_cards(window, &self.custom_themes);
        if let Some(width) = self.sidebar_width {
            window.set_sidebar_width(width);
        }
    }

    fn apply(&self, window: &ObsidianWindow) {
        self.apply_custom_games(window);
        window.set_show_idle(self.show_idle.unwrap_or(true));
        window.set_hide_blocked(self.hide_blocked);
        window.set_skip_call_prompt(self.skip_call_prompt);
        window.set_activity_cards_hidden(self.activity_cards_hidden);
        window.set_flash_taskbar(self.flash_taskbar.unwrap_or(true));
        self.apply_appearance(window);
        if let Some(width) = self.aside_width {
            window.set_aside_width(width);
        }
        if let Some(width) = self.picker_width {
            window.set_picker_width(width);
        }
        window.set_member_list(!self.members_hidden);
        window.set_profile_panel(!self.profile_panel_hidden);
        window.set_twelve_hour_clock(self.twelve_hour_clock);
        window.set_clock_seconds(self.clock_seconds);
        window.set_date_format(self.date_format.unwrap_or(-1));
        self.apply_date_format();
        window.set_text_size(self.text_size.unwrap_or(1).clamp(0, 2));
        window.set_link_previews(self.link_previews.unwrap_or(true));
        window.set_reply_ping_default(self.reply_ping.unwrap_or(true));
        window.set_strip_tracking(self.strip_tracking.unwrap_or(true));
        self.message_logger.show(window);
        self.addons.show(window);
        window.set_show_nameplates(self.nameplates.unwrap_or(true));
        window.set_game_toggle_button(self.game_toggle.unwrap_or(true));
        window.set_whos_watching(self.whos_watching.unwrap_or(true));
        window.set_animate(choice(&ANIMATES, self.animate));
        ANIMATE.set(self.animate);
        show_motion(window);
        window.set_reduce_motion(self.reduce_motion);
        window.set_role_colors(i32::from(self.role_colors.min(2)));
        window
            .global::<obsidian_ui::Theme>()
            .set_role_colors(i32::from(self.role_colors.min(2)));
        window.set_game_mode(self.game_mode.unwrap_or(true));
        window
            .global::<obsidian_ui::Theme>()
            .set_reduce_motion(self.reduce_motion || GAMING.get());
        window.set_unmute_on_join(self.unmute_on_join.unwrap_or(true));
        window.set_deafen_on_join(self.deafen_on_join);
        let suppressor = shown_suppressor(self.noise_suppression);
        window.set_noise_suppression(choice(&SUPPRESSORS, suppressor));
        obsidian_core::noise::set(suppressor);
        self.voice.show(window);
        self.voice.apply();
        let sensitivity = self.sensitivity();
        window.set_sensitivity(sensitivity);
        obsidian_core::noise::set_sensitivity(sensitivity as f32);
        window.set_input_mode(choice(&INPUT_MODES, self.input_mode));
        obsidian_core::push_to_talk::set_on(self.input_mode == InputMode::PushToTalk);
        window.set_talk_key(
            self.push_to_talk_key
                .as_ref()
                .map(|key| key.name.as_str())
                .unwrap_or_default()
                .into(),
        );
        window.set_talk_delay(self.release_delay() as i32);
        let name = |shortcut: &Option<crate::hotkeys::Shortcut>| {
            shortcut
                .as_ref()
                .map(crate::hotkeys::Shortcut::name)
                .unwrap_or_default()
        };
        window.set_mute_key(name(&self.mute_shortcut).into());
        window.set_deafen_key(name(&self.deafen_shortcut).into());
        window.set_shortcut_note(crate::hotkeys::Watcher::note().into());
        obsidian_core::push_to_talk::set_release_delay(self.release_delay());
        window.set_microphone_volume(self.microphone_volume.unwrap_or(100).into());
        window.set_speaker_volume(self.speaker_volume.unwrap_or(100).into());
        play_call_volumes(window);
        for (person, volume) in &self.volumes {
            obsidian_core::volume::set(obsidian_core::volume::Kind::Voice, person, *volume);
        }
        for (person, volume) in &self.stream_volumes {
            obsidian_core::volume::set(obsidian_core::volume::Kind::Stream, person, *volume);
        }
        for person in &self.muted_people {
            obsidian_core::volume::mute(person, true);
        }
        for person in &self.soundboard_muted_people {
            obsidian_core::volume::mute_soundboard(person, true);
        }
        window.set_share_typing(self.share_typing.unwrap_or(true));
        window.set_notifications(self.notifications.unwrap_or(true));
        window.set_notification_text(self.notification_text.unwrap_or(true));
        window.set_sound_set(choice(&SoundSet::ALL, self.sound_set));
        sounds::choose(self.sound_set);
        window.set_sound_volume(self.sound_volume.unwrap_or(DEFAULT_SOUND_VOLUME).into());
        window.set_adjust_each_sound(self.adjust_each_sound);
        window.set_gpu_rendering(self.gpu_rendering);
        window.set_gpu_encoding(self.gpu_encoding.unwrap_or(true));
        #[cfg(feature = "discord")]
        obsidian_core::stream_worker::set_hardware_encoding(self.gpu_encoding.unwrap_or(true));
        window.set_close_to_tray(self.close_to_tray.unwrap_or(true));
        window.set_multiple_windows(self.multiple_windows);
        window.set_developer_mode(self.developer_mode);
        title_bar::show(window, self.system_title_bar);
        let each: Vec<i32> = Sound::ALL
            .iter()
            .map(|sound| self.each_sound.get(sound).copied().unwrap_or(100).into())
            .collect();
        window.set_each_sound(ModelRc::new(VecModel::from(each)));
    }

    /// A message's row as these preferences show it: its time on the chosen clock, with its
    /// date when it's from another day, and its link previews only when they're on.
    fn restyle(&self, message: &ChatMessage, mut row: MessageRow) -> MessageRow {
        if message.timestamp != 0 {
            let (twelve_hour, with_seconds) = (self.twelve_hour_clock, self.clock_seconds);
            let now = obsidian_core::clock::now_ms() / 1000;
            let sent =
                obsidian_core::clock::sent(message.timestamp, now, twelve_hour, with_seconds);
            // The gutter beside a grouped message is narrow, so it shows only the clock time,
            // without AM and PM.
            let time =
                obsidian_core::clock::time_with(message.timestamp, twelve_hour, with_seconds);
            row.short_time = time.split_whitespace().next().unwrap_or_default().into();
            if let Some(notice) = &message.notice
                && !message.blocked
            {
                row.styled = notice_text(message, notice, &sent);
            }
            row.time_styled = slint::StyledText::from_plain_text(&sent);
            row.time = sent.into();
        }
        if !self.link_previews.unwrap_or(true) {
            row.embeds = ModelRc::default();
            // A bot's card can be the whole message; say it's there.
            if message.body.trim().is_empty()
                && !message.attachments.iter().any(|attachment| {
                    matches!(
                        attachment.placement,
                        Placement::Message | Placement::Sticker
                    )
                })
                && let Some(embed) = message.embeds.first()
            {
                row.hidden_card = if embed.title.is_empty() {
                    "A card, hidden while link previews are off.".into()
                } else {
                    format!(
                        "A card, \"{}\", hidden while link previews are off.",
                        embed.title
                    )
                    .into()
                };
            }
        }
        row
    }

    /// A lost layout only costs the person their arrangement; it never stops Discord Obsidian.
    fn write(&self, root: &std::path::Path) {
        let result = std::fs::create_dir_all(root).and_then(|()| {
            std::fs::write(
                root.join(LAYOUT),
                serde_json::to_vec(self).expect("layout serializes"),
            )
        });
        if let Err(error) = result {
            tracing::warn!(%error, "could not store the window layout");
        }
    }
}

#[derive(Default)]
struct Models {
    servers: Rc<VecModel<ServerRow>>,
    /// The open select menu's lines.
    select_lines: Rc<VecModel<SelectLine>>,
    rooms: Rc<VecModel<RoomRow>>,
    /// Discord friend requests and message requests, on the requests screen.
    requests_incoming: Rc<VecModel<RequestRow>>,
    requests_sent: Rc<VecModel<RequestRow>>,
    requests_spam: Rc<VecModel<RequestRow>>,
    messages: Rc<VecModel<MessageRow>>,
    /// The messages of the thread beside the open channel.
    aside_messages: Rc<VecModel<MessageRow>>,
    roster: Rc<VecModel<MemberRow>>,
    /// What the members are doing, in the panel above the member list.
    roster_activity: Rc<VecModel<MemberActivityRow>>,
    /// What waits in the title bar's inbox, while it is open.
    inbox: Rc<VecModel<InboxRow>>,
    mentions: Rc<VecModel<MentionRow>>,
    new_dm_people: Rc<VecModel<ContactRow>>,
    /// The open DM's pinned messages, what its search found, and the
    /// friends its picker offers.
    pins: Rc<VecModel<FoundRow>>,
    /// The open channel's list of its threads.
    thread_rows: Rc<VecModel<ThreadRow>>,
    /// The open forum's posts.
    post_rows: Rc<VecModel<PostRow>>,
    /// The form for a post's chosen tags, and those it offers.
    post_chosen_tags: Rc<VecModel<PostTagChoice>>,
    post_tag_choices: Rc<VecModel<PostTagChoice>>,
    /// The Reactions window's reactions, and who reacted with the chosen one.
    reaction_pills: Rc<VecModel<ReactionPill>>,
    reactor_rows: Rc<VecModel<ReactorRow>>,
    /// The answers of the poll being made.
    poll_answers: Rc<VecModel<PollAnswerDraft>>,
    /// The fields of the form an app opened.
    modal_rows: Rc<VecModel<ModalRow>>,
    search_results: Rc<VecModel<FoundRow>>,
    add_people: Rc<VecModel<PickRow>>,
    role_members: Rc<VecModel<MemberRow>>,
    bar_reactions: Rc<VecModel<EmojiCell>>,
    menu_reactions: Rc<VecModel<EmojiCell>>,
    emoji_rows: Rc<VecModel<EmojiRow>>,
    /// The picker's sidebar, built with the grid it jumps through.
    emoji_sections: Rc<VecModel<EmojiSection>>,
    emoji_suggestions: Rc<VecModel<EmojiCell>>,
    /// The slash commands or choices the composer shows, eight at a time,
    /// and the options of the command written.
    command_rows: Rc<VecModel<CommandRow>>,
    command_chips: Rc<VecModel<CommandChip>>,
    forward_targets: Rc<VecModel<PlaceRow>>,
    switcher_places: Rc<VecModel<PlaceRow>>,
    participants: Rc<VecModel<PersonRow>>,
    /// The GIF picker's tiles.
    gif_tiles: Rc<VecModel<GifTile>>,
    /// Who watches this account's stream, and the one it watches, as rows of
    /// `participants`.
    share_viewers: Rc<VecModel<PersonRow>>,
    watch_viewers: Rc<VecModel<PersonRow>>,
    /// Each participant's newest camera picture, in the same order.
    participant_frames: Rc<VecModel<slint::Image>>,
    /// The streams in tiles of their own, as indexes of their participants.
    stream_tiles: Rc<VecModel<i32>>,
    /// The streams being watched, and for each participant one more than
    /// where theirs is among them, or 0.
    watched_streams: Rc<VecModel<WatchedStream>>,
    participant_watch: Rc<VecModel<i32>>,
    /// Who is in the open DM's call, shown above its messages.
    call_people: Rc<VecModel<PersonRow>>,
    /// The call's soundboard: headings and rows of sounds.
    soundboard_rows: Rc<VecModel<SoundRow>>,
    /// The sounds Settings offers as an entrance sound, likewise, and the
    /// servers to choose one for.
    entrance_rows: Rc<VecModel<SoundRow>>,
    entrance_servers: Rc<VecModel<SharedString>>,
    /// Discord friends: all of them, and those around.
    friends: Rc<VecModel<FriendRow>>,
    friends_online: Rc<VecModel<FriendRow>>,
    /// Those the Discord account blocked, for Settings.
    blocked: Rc<VecModel<BlockedRow>>,
    /// Browse Channels' rows, after its search.
    browse_rows: Rc<VecModel<BrowseRow>>,
    microphones: Rc<VecModel<SharedString>>,
    speakers: Rc<VecModel<SharedString>>,
    cameras: Rc<VecModel<SharedString>>,
    /// Each device's name as last listed, by id, for a chosen device that
    /// isn't connected; see [`device_rows`].
    device_names: HashMap<String, SharedString>,
    staged: Rc<VecModel<StagedFile>>,
    aside_staged: Rc<VecModel<StagedFile>>,
}

impl Models {
    fn attach(&self, window: &ObsidianWindow) {
        window.set_servers(ModelRc::from(self.servers.clone()));
        window.set_rooms(ModelRc::from(self.rooms.clone()));
        window.set_requests_incoming(ModelRc::from(self.requests_incoming.clone()));
        window.set_requests_sent(ModelRc::from(self.requests_sent.clone()));
        window.set_requests_spam(ModelRc::from(self.requests_spam.clone()));
        window.set_messages(ModelRc::from(self.messages.clone()));
        window.set_aside_messages(ModelRc::from(self.aside_messages.clone()));
        window.set_roster(ModelRc::from(self.roster.clone()));
        window.set_roster_activity(ModelRc::from(self.roster_activity.clone()));
        window.set_inbox_rows(ModelRc::from(self.inbox.clone()));
        window.set_mentions(ModelRc::from(self.mentions.clone()));
        window.set_new_dm_people(ModelRc::from(self.new_dm_people.clone()));
        window.set_pins(ModelRc::from(self.pins.clone()));
        window.set_thread_rows(ModelRc::from(self.thread_rows.clone()));
        window.set_post_rows(ModelRc::from(self.post_rows.clone()));
        window.set_post_chosen_tags(ModelRc::from(self.post_chosen_tags.clone()));
        window.set_post_tag_choices(ModelRc::from(self.post_tag_choices.clone()));
        window.set_reaction_pills(ModelRc::from(self.reaction_pills.clone()));
        window.set_reactor_rows(ModelRc::from(self.reactor_rows.clone()));
        window.set_poll_answers(ModelRc::from(self.poll_answers.clone()));
        window.set_modal_rows(ModelRc::from(self.modal_rows.clone()));
        window.set_search_results(ModelRc::from(self.search_results.clone()));
        window.set_add_people(ModelRc::from(self.add_people.clone()));
        window.set_role_members(ModelRc::from(self.role_members.clone()));
        window.set_bar_reactions(ModelRc::from(self.bar_reactions.clone()));
        window.set_menu_reactions(ModelRc::from(self.menu_reactions.clone()));
        window.set_emoji_rows(ModelRc::from(self.emoji_rows.clone()));
        window.set_emoji_sections(ModelRc::from(self.emoji_sections.clone()));
        window.set_emoji_suggestions(ModelRc::from(self.emoji_suggestions.clone()));
        window.set_command_rows(ModelRc::from(self.command_rows.clone()));
        window.set_command_chips(ModelRc::from(self.command_chips.clone()));
        window.set_forward_targets(ModelRc::from(self.forward_targets.clone()));
        window.set_switcher_places(ModelRc::from(self.switcher_places.clone()));
        window.set_participants(ModelRc::from(self.participants.clone()));
        window.set_gif_tiles(ModelRc::from(self.gif_tiles.clone()));
        window.set_share_viewers(ModelRc::from(self.share_viewers.clone()));
        window.set_watch_viewers(ModelRc::from(self.watch_viewers.clone()));
        window.set_participant_frames(ModelRc::from(self.participant_frames.clone()));
        window.set_stream_tiles(ModelRc::from(self.stream_tiles.clone()));
        window.set_watched_streams(ModelRc::from(self.watched_streams.clone()));
        window.set_participant_watch(ModelRc::from(self.participant_watch.clone()));
        window.set_call_people(ModelRc::from(self.call_people.clone()));
        window.set_soundboard_rows(ModelRc::from(self.soundboard_rows.clone()));
        window.set_entrance_rows(ModelRc::from(self.entrance_rows.clone()));
        window.set_entrance_servers(ModelRc::from(self.entrance_servers.clone()));
        window.set_friends(ModelRc::from(self.friends.clone()));
        window.set_friends_online(ModelRc::from(self.friends_online.clone()));
        window.set_blocked_people(ModelRc::from(self.blocked.clone()));
        window.set_browse_rows(ModelRc::from(self.browse_rows.clone()));
        window.set_microphones(ModelRc::from(self.microphones.clone()));
        window.set_speakers(ModelRc::from(self.speakers.clone()));
        window.set_cameras(ModelRc::from(self.cameras.clone()));
        window.set_staged(ModelRc::from(self.staged.clone()));
        window.set_aside_staged(ModelRc::from(self.aside_staged.clone()));
    }
}

struct Icons {
    /// The send arrow at the end of an app's command in an Apps menu.
    #[cfg_attr(not(feature = "discord"), allow(dead_code))]
    send: slint::Image,
    /// Mark Complete, in a reminder's submenu.
    check: slint::Image,
    apps: slint::Image,
    dm: slint::Image,
    chat: slint::Image,
    text: slint::Image,
    /// A boxed ID, for Copy ID.
    id: slint::Image,
    thread: slint::Image,
    forum: slint::Image,
    voice: slint::Image,
    lock: slint::Image,
    read: slint::Image,
    call: slint::Image,
    profile: slint::Image,
    copy: slint::Image,
    befriend: slint::Image,
    cancel: slint::Image,
    pin: slint::Image,
    move_up: slint::Image,
    /// An app's row in the Apps menu, which opens its commands, and the
    /// row that goes back.
    forth: slint::Image,
    back: slint::Image,
    move_down: slint::Image,
    unpin: slint::Image,
    note: slint::Image,
    nickname: slint::Image,
    unfriend: slint::Image,
    ignore: slint::Image,
    show: slint::Image,
    block: slint::Image,
    mute: slint::Image,
    unmute: slint::Image,
    // A server member's menu.
    mention: slint::Image,
    rename: slint::Image,
    roles: slint::Image,
    timeout: slint::Image,
    kick: slint::Image,
    ban: slint::Image,
    /// A Discord server's Audit Log, Members and Invites.
    history: slint::Image,
    members: slint::Image,
    invites: slint::Image,
    /// A Discord server's Emoji; its Stickers have `note`.
    emoji: slint::Image,
    /// Transfer Ownership in a member's menu.
    crown: slint::Image,
    // A Discord server's and channel's menus.
    create: slint::Image,
    create_category: slint::Image,
    settings: slint::Image,
    edit: slint::Image,
    duplicate: slint::Image,
    delete: slint::Image,
    leave: slint::Image,
    // Someone's menu in a voice channel.
    mic_off: slint::Image,
    soundboard: slint::Image,
    deafen: slint::Image,
    move_to: slint::Image,
    disconnect: slint::Image,
}

struct Adapter {
    // Cancel the UI event receiver before releasing the actor and runtime.
    events: Option<slint::JoinHandle<()>>,
    backend: Option<Backend>,
    runtime: Arc<BackgroundRuntime>,
    root: PathBuf,
    layout: Layout,
    /// The rows of the emoji picker's grid that may hold pictures it drew, first
    /// and last: see `fill_shown_glyphs`.
    emoji_rows_filled: (usize, usize),
    app: Application,
    models: Models,
    icons: Icons,
    weak: std::rc::Weak<RefCell<Self>>,
    window: slint::Weak<ObsidianWindow>,
    away: away::Away,
    call_timer: call_timer::CallTimer,
    spotify: spotify::SpotifyTicker,
    /// Ticks ActivityClock while a profile on screen times an activity.
    activity_clock: slint::Timer,
    navigation: Navigation,
    /// Whether the forward dialog was open at the last refresh.
    forwarding: bool,
    selection_version: u64,
    /// The conversation just shown was still loading, when its composer is
    /// disabled and takes no focus; it takes it once the messages come.
    focus_when_ready: bool,
    reset_version: u64,
    /// The timeline shown, which tells the messages that changed since.
    messages: Arc<Vec<Arc<ChatMessage>>>,
    /// The rows built for those messages, as the list shows them.
    rows: Vec<MessageRow>,
    /// The same for the thread beside the open channel.
    aside_messages: Arc<Vec<Arc<ChatMessage>>>,
    aside_rows: Vec<MessageRow>,
    /// The width the thread beside the channel last fitted its rows to.
    aside_fit: i32,
    /// The thread's rows are built again at its next showing, as the
    /// timeline's were.
    aside_restyle: bool,
    /// What the sidebar showed last, so it's built again only once that changes.
    sidebar: Option<SidebarShown>,
    /// What the quick switcher listed last, while it's open.
    switcher: Option<SwitcherShown>,
    /// The room ids of the rows a Discord server's channel list drags and
    /// drops, by their places; see RoomRow.
    places: Vec<String>,
    /// The channel or category being dragged there, by room id.
    arranging: Option<String>,
    /// The voice channel of the call the rail last showed, so a voice event
    /// builds the rail again only when the call moves.
    rail_call: Option<String>,
    /// The call to offer joining again after a restart, until joined or dismissed.
    reconnect: Option<String>,
    /// A call was on this run, so its ending means nothing to offer back.
    was_in_call: bool,
    /// A hash of what the friends picker's rows were built from, so they're
    /// built again only once that changes.
    picker_shown: Option<u64>,
    /// The same for the list of threads, and the minute it was built in,
    /// as its rows say how long ago each was active.
    threads_shown: Option<u64>,
    /// The same for the open forum's posts.
    forum_shown: Option<u64>,
    /// The topic the header shows, so it's styled again only once it changes.
    topic_shown: Option<Arc<obsidian_core::chat::Topic>>,
    /// The forum's guidelines as the form for a post last showed them, and
    /// the tags it offered and had.
    guidelines_shown: Option<Arc<obsidian_core::chat::Topic>>,
    post_tags_shown: Option<(Vec<obsidian_core::chat::ForumTag>, Vec<String>)>,
    /// Shows pictures that arrived, together with those that follow them closely.
    pictures_due: slint::Timer,
    /// Writes the layout once the window holds still after moving or resizing.
    placement_due: slint::Timer,
    /// Stream ticks without a new picture of a video that isn't playing,
    /// after which they stop until the video changes.
    video_quiet: Cell<u32>,
    /// Follows the voice message playing, while it plays.
    voice_timer: Rc<slint::Timer>,
    /// What the joining dialog showed, but its typed text; see `joining.rs`.
    #[cfg(feature = "discord")]
    joining_shown: Option<String>,
    /// The forum's tags that filter its posts, as last shown.
    forum_filters_shown: Option<Vec<PostTagChoice>>,
    /// Streamer Mode's notice over the window was dismissed while it's on.
    streamer_notice_dismissed: bool,
    /// Fires when the next reminder comes due, and the time it's armed for.
    reminder_timer: slint::Timer,
    reminder_armed: Option<u64>,
    /// Follows the voice message being recorded, while it records.
    recording_timer: Rc<slint::Timer>,
    recording_shown: Option<Arc<obsidian_core::voice_message::Recording>>,
    /// The size, in pixels, of the cell the video playing shows in when it
    /// isn't full screen.
    video_cell: Cell<(u32, u32)>,
    /// Server icons and avatars already handed to Slint, by address.
    pictures: HashMap<String, slint::Image>,
    /// The emoji the open card shows, so the card is built again as what
    /// Discord says of its server arrives.
    emoji_card: Option<emoji_text::Target>,
    /// The animated emoji on screen: the frames they need and the clock they
    /// draw from, which stops while the window is unfocused, idle or minimised.
    animations: emoji_animation::Animations,
    /// `AppState::picture_changes` when the message rows were last built.
    pictures_seen: u64,
    /// The last jump to a message the timeline made; see `AppState::jump`.
    jumped: Option<(String, u64)>,
    /// `AppState::unread_jump` when the timeline last brought the first
    /// unread message to its top.
    unread_jumped: u64,
    /// The newest messages are on their way in place of a window of older
    /// ones, and show at the end the moment they come. Following the
    /// window's end until then would load earlier pages as they go in.
    latest_due: bool,
    /// Spoilers clicked, and what was picked or shown on polls; see
    /// `message_row`.
    revealed: HashSet<String>,
    /// The minute the timeline was last checked for a poll's time left, and
    /// for a new day, which moves its messages' times to yesterday.
    clock_minute: u64,
    /// The preferences that shape message rows changed, so they're built again.
    restyle: bool,
    /// Appearance's theme editor, while it's open.
    theme_editor: Option<theme::Editor>,
    /// Where the `@` of the word being mentioned is in the composer text.
    mention_at: Option<usize>,
    /// What the composer's mentions were last coloured for.
    mentions_marked: [Option<refresh::MentionsMarked>; i_slint_core::obsidian_marks::SLOTS],
    /// Suggestions for the `@` here were closed with Escape; they stay closed until
    /// the cursor leaves the word.
    mention_dismissed: Option<usize>,
    /// The `:name` being typed in the composer: where its `:` is, and the name.
    emoji_word: Option<(usize, String)>,
    /// Like `mention_dismissed`, for the `:` here.
    emoji_dismissed: Option<usize>,
    /// The slash command or choice highlighted, among all the composer
    /// lists, and the first of the eight shown.
    command_index: usize,
    #[cfg_attr(not(feature = "discord"), allow(dead_code))]
    command_window: usize,
    /// The Apps submenu of the message's or person's menu showing.
    #[cfg(feature = "discord")]
    apps: Option<apps_menu::OpenApps>,
    /// The suggestions are for the composer of the thread beside the channel,
    /// typed in last, rather than the channel's.
    suggesting_aside: bool,
    /// The room whose composer last reported its cursor, and the cursor's byte
    /// offset, where the picker's emoji go.
    caret: Option<(String, usize)>,
    notifier: crate::notify::Notifier,
    /// The viewer's image, converted for Slint while it shows.
    viewer_image: Option<(Arc<Picture>, slint::Image)>,
    /// The size the viewer opened an image at, by item and attachment, kept
    /// so the full image replaces the preview without the image moving.
    viewer_size: Option<(String, usize, u32, u32)>,
    /// One open or save dialog at a time; dropping it cancels the dialog's task.
    dialog: Option<slint::JoinHandle<()>>,
    /// Reads the microphone while the input menu shows its level.
    meter: Option<InputMeter>,
    /// Films with the chosen camera while voice settings try it.
    camera_test: Option<(obsidian_core::camera::Camera, obsidian_core::picture::Feed)>,
    /// Films for a preview call with the camera on.
    preview_camera: Option<obsidian_core::camera::Camera>,
    /// Whose camera picture each place in the call's grid holds.
    frame_ids: Vec<String>,
    /// The soundboard's sounds as its rows show them, and the pictures'
    /// revision then, so the rows are made again only when either changes.
    soundboard_shown: Option<(Arc<[voice::SoundGroup]>, u64)>,
    /// The same for the entrance sounds Settings offers; the servers it
    /// offers them for, "All servers" first as none; and the soundboard
    /// volume shown, so the slider moves only when Discord's does.
    entrance_shown: Option<(Arc<[voice::SoundGroup]>, u64)>,
    entrance_servers: Vec<Option<String>>,
    soundboard_volume_shown: Option<f32>,
    /// Where the call's tiles are, as the grid last said.
    tiles: Option<Tiles>,
    /// The call's tile shown large, and whose stream was watched when the
    /// call last showed, so a stream starts large.
    call_focus: Option<tiles::Focus>,
    watched: Vec<String>,
    /// The watched stream the corner shows and whose viewers show: the large
    /// one, or else the first watched.
    watch_primary: Option<String>,
    /// Each stream's volume before its mute button muted it, by person.
    stream_unmuted: HashMap<String, f32>,
    /// Runs the microphone through Discord's processing while voice settings
    /// show the voice gate's sensitivity, or test the microphone, which
    /// plays it back too; see `refresh_gate_meter`.
    #[cfg(feature = "discord")]
    gate_meter: Option<obsidian_core::discord_audio::GateMeter>,
    #[cfg(feature = "discord")]
    gate_metered: bool,
    #[cfg(feature = "discord")]
    mic_testing: bool,
    /// Whether the gate meter running plays back, as a mic test.
    #[cfg(feature = "discord")]
    gate_meter_plays: bool,
    /// Watches the push-to-talk key while push to talk is on and it's set,
    /// with or without the window.
    talk_key: Option<crate::push_to_talk::Watcher>,
    /// Watches the mute and deafen shortcuts while either is set.
    shortcuts: Option<crate::hotkeys::Watcher>,
    /// Previews of the pictures waiting in the composer, by file; `None` while
    /// one is read, or when it can't be.
    thumbnails: HashMap<PathBuf, Option<pictures::Thumbnail>>,
    /// Where pasted pictures are saved until they're sent; removed as Discord Obsidian closes.
    pasted: Option<tempfile::TempDir>,
    /// Files are dragged over the window.
    drag_over: bool,
    /// Ringing for a DM call that rings this account.
    #[cfg(feature = "discord")]
    ringer: Option<obsidian_core::ring::Ringer>,
    /// Discord Obsidian's icon in the system tray, where the window can close to.
    tray: Option<crate::tray::Tray>,
    /// Linking a Discord account by QR code; dropping it stops the linking.
    #[cfg(feature = "discord")]
    linking: Option<obsidian_core::runtime::BackgroundTask<()>>,
    /// Counts linking runs, so a replaced run's last words are ignored.
    #[cfg(feature = "discord")]
    link_run: u64,
    /// The code shown for linking, by the address it carries.
    #[cfg(feature = "discord")]
    link_code: Option<(String, slint::Image)>,
    /// What the GIF picker's grid shows.
    gifs: gifs::Shown,
    /// A Discord link handed to this start before Discord is online.
    pending_link: Option<String>,
}

impl Adapter {
    /// What the channel's composer holds, or the thread's beside it with `aside`.
    fn composer_text(&self, aside: bool) -> String {
        let state = &self.app.state;
        if aside {
            state.aside_draft()
        } else {
            state.draft()
        }
        .to_owned()
    }

    /// Puts `text` in the channel's composer, or the thread's beside it.
    fn set_composer_text(&mut self, window: &ObsidianWindow, aside: bool, text: String) {
        let action = if aside {
            Action::SetAsideDraft(text)
        } else {
            Action::SetDraft(text)
        };
        self.action(window, action);
    }

    fn new(
        runtime: Arc<BackgroundRuntime>,
        root: PathBuf,
        window: &ObsidianWindow,
    ) -> Result<Rc<RefCell<Self>>> {
        let icons = Icons {
            dm: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/message-circle.svg"))?,
            chat: slint::Image::load_from_svg_data(include_bytes!(
                "../ui/icons/message-square-text.svg"
            ))?,
            text: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/hash.svg"))?,
            id: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/id-filled.svg"))?,
            thread: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/thread.svg"))?,
            forum: slint::Image::load_from_svg_data(include_bytes!(
                "../ui/icons/message-square-text.svg"
            ))?,
            voice: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/volume-2.svg"))?,
            lock: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/lock.svg"))?,
            read: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/check.svg"))?,
            call: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/phone.svg"))?,
            profile: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/user.svg"))?,
            copy: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/copy.svg"))?,
            send: slint::Image::load_from_svg_data(include_bytes!(
                "../ui/icons/send-horizontal.svg"
            ))?,
            apps: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/apps.svg"))?,
            check: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/check.svg"))?,
            befriend: slint::Image::load_from_svg_data(include_bytes!(
                "../ui/icons/user-plus.svg"
            ))?,
            cancel: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/x.svg"))?,
            pin: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/pin.svg"))?,
            move_up: slint::Image::load_from_svg_data(include_bytes!(
                "../ui/icons/chevron-up.svg"
            ))?,
            forth: slint::Image::load_from_svg_data(include_bytes!(
                "../ui/icons/chevron-right.svg"
            ))?,
            back: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/chevron-left.svg"))?,
            move_down: slint::Image::load_from_svg_data(include_bytes!(
                "../ui/icons/chevron-down.svg"
            ))?,
            unpin: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/pin-off.svg"))?,
            note: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/sticky-note.svg"))?,
            nickname: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/user-pen.svg"))?,
            unfriend: slint::Image::load_from_svg_data(include_bytes!(
                "../ui/icons/user-minus.svg"
            ))?,
            ignore: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/eye-off.svg"))?,
            show: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/eye.svg"))?,
            block: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/ban.svg"))?,
            mute: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/bell-off.svg"))?,
            unmute: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/bell.svg"))?,
            mention: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/at-sign.svg"))?,
            rename: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/pencil.svg"))?,
            roles: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/shield.svg"))?,
            timeout: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/clock.svg"))?,
            kick: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/user-x.svg"))?,
            ban: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/gavel.svg"))?,
            history: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/history.svg"))?,
            members: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/users.svg"))?,
            invites: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/link.svg"))?,
            emoji: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/smile.svg"))?,
            crown: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/crown.svg"))?,
            create: slint::Image::load_from_svg_data(include_bytes!(
                "../ui/icons/circle-plus.svg"
            ))?,
            create_category: slint::Image::load_from_svg_data(include_bytes!(
                "../ui/icons/folder-plus.svg"
            ))?,
            settings: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/settings.svg"))?,
            edit: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/pencil.svg"))?,
            duplicate: slint::Image::load_from_svg_data(include_bytes!(
                "../ui/icons/copy-plus.svg"
            ))?,
            delete: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/trash-2.svg"))?,
            leave: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/log-out.svg"))?,
            mic_off: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/mic-off.svg"))?,
            soundboard: slint::Image::load_from_svg_data(include_bytes!(
                "../ui/icons/soundboard.svg"
            ))?,
            deafen: slint::Image::load_from_svg_data(include_bytes!(
                "../ui/icons/headphone-off.svg"
            ))?,
            move_to: slint::Image::load_from_svg_data(include_bytes!("../ui/icons/forward.svg"))?,
            disconnect: slint::Image::load_from_svg_data(include_bytes!(
                "../ui/icons/phone-off.svg"
            ))?,
        };
        let models = Models::default();
        models.attach(window);
        let layout = Layout::read(&root);
        layout.apply(window);
        let mut app = Application::default();
        app.remember_reaction_uses(layout.reactions.clone());
        app.dispatch(Action::ShowHiddenChannels(layout.show_hidden_channels));
        app.dispatch(Action::ShowProfilePanel(!layout.profile_panel_hidden));
        app.dispatch(Action::SyncDiscordReads(
            layout.sync_discord_reads.unwrap_or(true),
        ));
        app.dispatch(Action::ReplyPing(layout.reply_ping.unwrap_or(true)));
        app.dispatch(Action::HideBlocked(layout.hide_blocked));
        app.dispatch(Action::SkipCallPrompt(layout.skip_call_prompt));
        app.dispatch(Action::ActivityCardsHidden(layout.activity_cards_hidden));
        app.dispatch(Action::StripTracking(layout.strip_tracking.unwrap_or(true)));
        app.dispatch(Action::Addons(Box::new(layout.addons.applied())));
        app.dispatch(Action::HideNameplates(!layout.nameplates.unwrap_or(true)));
        app.dispatch(Action::SetPinned(layout.pinned.clone()));
        app.dispatch(Action::SetServerOrder(layout.server_order.clone()));
        // The call left in last time, offered back once its channel is known.
        let reconnect = layout.last_voice.clone();
        Ok(Rc::new_cyclic(|weak| {
            RefCell::new(Self {
                events: None,
                backend: None,
                runtime,
                root,
                layout,
                emoji_rows_filled: (0, 0),
                app,
                models,
                icons,
                weak: weak.clone(),
                window: window.as_weak(),
                away: away::Away::default(),
                call_timer: call_timer::CallTimer::default(),
                spotify: spotify::SpotifyTicker::default(),
                activity_clock: slint::Timer::default(),
                navigation: Navigation::default(),
                forwarding: false,
                selection_version: 0,
                focus_when_ready: false,
                reset_version: 0,
                messages: Arc::new(Vec::new()),
                rows: Vec::new(),
                sidebar: None,
                switcher: None,
                places: Vec::new(),
                arranging: None,
                rail_call: None,
                reconnect,
                was_in_call: false,
                picker_shown: None,
                threads_shown: None,
                forum_shown: None,
                topic_shown: None,
                guidelines_shown: None,
                post_tags_shown: None,
                pictures_due: slint::Timer::default(),
                placement_due: slint::Timer::default(),
                video_quiet: Cell::new(0),
                voice_timer: Rc::new(slint::Timer::default()),
                streamer_notice_dismissed: false,
                forum_filters_shown: None,
                #[cfg(feature = "discord")]
                joining_shown: None,
                reminder_timer: slint::Timer::default(),
                reminder_armed: None,
                recording_timer: Rc::new(slint::Timer::default()),
                recording_shown: None,
                video_cell: Cell::new((0, 0)),
                pictures: HashMap::new(),
                emoji_card: None,
                animations: emoji_animation::Animations::new(),
                pictures_seen: 0,
                jumped: None,
                unread_jumped: 0,
                latest_due: false,
                revealed: HashSet::new(),
                clock_minute: 0,
                restyle: false,
                theme_editor: None,
                aside_messages: Arc::new(Vec::new()),
                aside_fit: 0,
                aside_rows: Vec::new(),
                aside_restyle: false,
                mention_at: None,
                mentions_marked: [None, None],
                mention_dismissed: None,
                emoji_word: None,
                emoji_dismissed: None,
                command_index: 0,
                command_window: 0,
                #[cfg(feature = "discord")]
                apps: None,
                suggesting_aside: false,
                caret: None,
                notifier: crate::notify::Notifier::start(open_from_notification),
                viewer_image: None,
                viewer_size: None,
                dialog: None,
                meter: None,
                camera_test: None,
                preview_camera: None,
                frame_ids: vec![],
                soundboard_shown: None,
                entrance_shown: None,
                entrance_servers: vec![],
                soundboard_volume_shown: None,
                tiles: None,
                call_focus: None,
                watched: Vec::new(),
                watch_primary: None,
                stream_unmuted: HashMap::new(),
                #[cfg(feature = "discord")]
                gate_meter: None,
                #[cfg(feature = "discord")]
                gate_metered: false,
                #[cfg(feature = "discord")]
                mic_testing: false,
                #[cfg(feature = "discord")]
                gate_meter_plays: false,
                talk_key: None,
                shortcuts: None,
                thumbnails: HashMap::new(),
                pasted: None,
                drag_over: false,
                #[cfg(feature = "discord")]
                ringer: None,
                tray: None,
                #[cfg(feature = "discord")]
                linking: None,
                #[cfg(feature = "discord")]
                link_run: 0,
                #[cfg(feature = "discord")]
                link_code: None,
                gifs: gifs::Shown::default(),
                pending_link: None,
            })
        }))
    }

    /// Starts, changes or stops watching the push-to-talk key as settings
    /// say, and shows where it works.
    fn watch_talk_key(&mut self, window: &ObsidianWindow) {
        let wanted = self
            .layout
            .push_to_talk_key
            .as_ref()
            .filter(|_| self.layout.input_mode == InputMode::PushToTalk);
        if self
            .talk_key
            .as_ref()
            .map(crate::push_to_talk::Watcher::key)
            != wanted
        {
            // The old one goes first, ending its portal session.
            self.talk_key = None;
            self.talk_key = wanted.cloned().map(|key| {
                let weak = window.as_weak();
                crate::push_to_talk::Watcher::start(key, &self.runtime, move |reach| {
                    let _ = weak.upgrade_in_event_loop(move |window| {
                        window.set_talk_note(reach.note().into());
                    });
                })
            });
        }
        let note = self.talk_key.as_ref().map(|watcher| watcher.reach().note());
        window.set_talk_note(note.unwrap_or_default().into());
    }

    /// Starts, changes or stops watching the mute and deafen shortcuts as
    /// settings say; nothing runs while neither is set.
    fn watch_shortcuts(&mut self, window: &ObsidianWindow) {
        let wanted = [
            self.layout.mute_shortcut.clone(),
            self.layout.deafen_shortcut.clone(),
        ];
        if self
            .shortcuts
            .as_ref()
            .map(crate::hotkeys::Watcher::shortcuts)
            == Some(&wanted)
            || (self.shortcuts.is_none() && wanted.iter().all(Option::is_none))
        {
            return;
        }
        self.shortcuts = None;
        let weak = window.as_weak();
        let [mute, deafen] = wanted;
        self.shortcuts = crate::hotkeys::Watcher::start(mute, deafen, move |toggle| {
            let _ = weak.upgrade_in_event_loop(move |window| match toggle {
                crate::hotkeys::Toggle::Mute => window.invoke_toggle_mute(),
                crate::hotkeys::Toggle::Deafen => window.invoke_toggle_deafen(),
            });
        });
    }

    /// Shows what changed in this version until it's dismissed.
    fn show_whats_new(&self, window: &ObsidianWindow) {
        if self.layout.seen_version.as_deref() != Some(env!("CARGO_PKG_VERSION")) {
            window.set_whats_new(WHATS_NEW.trim().into());
        }
    }

    /// Makes a recorded shortcut, or none, toggle mute (1) or deafen (2).
    fn set_shortcut(
        &mut self,
        window: &ObsidianWindow,
        which: i32,
        shortcut: Option<crate::hotkeys::Shortcut>,
    ) {
        let name = shortcut
            .as_ref()
            .map(crate::hotkeys::Shortcut::name)
            .unwrap_or_default();
        tracing::info!(which, shortcut = name, "mute or deafen shortcut set");
        if which == 1 {
            window.set_mute_key(name.into());
            self.layout.mute_shortcut = shortcut;
        } else {
            window.set_deafen_key(name.into());
            self.layout.deafen_shortcut = shortcut;
        }
        self.layout.write(&self.root);
        self.watch_shortcuts(window);
    }

    /// Makes a recorded key the push-to-talk key.
    fn set_talk_key(&mut self, window: &ObsidianWindow, key: crate::push_to_talk::Keybind) {
        tracing::info!(key = key.name, "push-to-talk key recorded");
        window.set_talk_key(key.name.as_str().into());
        self.layout.push_to_talk_key = Some(key);
        self.layout.write(&self.root);
        self.watch_talk_key(window);
    }

    /// Shows whether Discord protocol links open here, as the desktop
    /// has it rather than as a setting remembers it.
    fn show_protocol(&self, window: &ObsidianWindow) {
        let offered = PROTOCOL.get();
        window.set_discord_links_available(offered);
        window.set_discord_links(offered && crate::protocol::discord_enabled(&self.root));
    }

    /// Present the existing models and state in a new window.
    fn attach(&mut self, window: &ObsidianWindow) {
        self.models.attach(window);
        self.layout.apply(window);
        self.watch_talk_key(window);
        self.watch_shortcuts(window);
        self.show_protocol(window);
        self.show_streamer_mode(window);
        // The theme being edited goes unsaved with the old window, and rows
        // may carry its mention colour; the refresh after attaching builds
        // them again.
        if self.theme_editor.take().is_some() {
            self.restyle_mentions();
        }
        // These tell what the old window already showed, which the new one
        // doesn't: the sidebar's title and search placeholder, the topic and
        // the linking code are set only when they change.
        self.sidebar = None;
        self.topic_shown = None;
        #[cfg(feature = "discord")]
        {
            self.link_code = None;
        }
        self.window = window.as_weak();
    }

    /// Ctrl+V in the composer, or with `aside` the thread beside's: files and
    /// pictures on the clipboard wait to go with the message, and anything
    /// else is pasted as text.
    fn paste(&mut self, aside: bool) {
        if self.pasted.is_none() {
            self.pasted = tempfile::Builder::new()
                .prefix("obsidian-pasted-")
                .tempdir()
                .inspect_err(
                    |error| tracing::warn!(%error, "could not make a folder for pasted pictures"),
                )
                .ok();
        }
        let folder = self.pasted.as_ref().map(|dir| dir.path().to_owned());
        let reading = self
            .runtime
            .spawn_blocking(move || match crate::paste::read() {
                crate::paste::Clipboard::Files(files) => Some(files),
                crate::paste::Clipboard::Picture(bytes, extension) => {
                    // A folder for each paste, so each picture is image.png, as in Discord.
                    let folder = tempfile::Builder::new()
                        .prefix("")
                        .tempdir_in(folder?)
                        .ok()?
                        .keep();
                    let path = folder.join(format!("image.{extension}"));
                    std::fs::write(&path, bytes).ok()?;
                    Some(vec![path])
                }
                crate::paste::Clipboard::Other => None,
            });
        let weak = self.weak.clone();
        let task = slint::spawn_local(async move {
            let files = reading.await.ok().flatten();
            let Some(adapter) = weak.upgrade() else {
                return;
            };
            let window = adapter.borrow().window.upgrade();
            let Some(window) = window else {
                return;
            };
            match files {
                Some(files) if aside => adapter
                    .borrow_mut()
                    .action(&window, Action::StageAside(files)),
                Some(files) => adapter.borrow_mut().action(&window, Action::Stage(files)),
                None if aside => window.set_aside_paste_tick(window.get_aside_paste_tick() + 1),
                None => window.invoke_paste_composer_text(),
            }
        });
        if let Err(error) = task {
            tracing::error!(%error, "could not read the clipboard");
        }
    }

    /// Files dragged over the window go with the next message, as they do
    /// in Discord's client: all of them, or none and why. Those over the
    /// thread beside the channel go with its message.
    fn drag(&mut self, window: &ObsidianWindow, drag: Drag) {
        let state = &self.app.state;
        match drag {
            Drag::Entered => {
                self.drag_over = true;
                window.set_drop_refusal(SharedString::default());
                self.show_drop_target(window);
            }
            Drag::Moved { x, y } => {
                // From the platform's logical pixels to the zoomed window's.
                let platform = window
                    .window()
                    .with_winit_window(|winit| winit.scale_factor())
                    .unwrap_or(1.);
                let zoom = f64::from(window.window().scale_factor()) / platform;
                let aside = window.invoke_over_aside((x / zoom) as f32, (y / zoom) as f32);
                if aside != window.get_drop_aside() {
                    window.set_drop_aside(aside);
                    if self.drag_over {
                        self.show_drop_target(window);
                    }
                }
            }
            Drag::Left => {
                self.drag_over = false;
                window.set_dragging(false);
            }
            Drag::Dropped(paths) => {
                self.drag_over = false;
                window.set_dragging(false);
                let aside = window.get_drop_aside();
                let (can_attach, refusal) = if aside {
                    (state.aside_can_attach(), state.aside_drop_refusal(&paths))
                } else {
                    (state.can_attach(), state.drop_refusal(&paths))
                };
                let stage = if aside {
                    Action::StageAside
                } else {
                    Action::Stage
                };
                // Staging says why it can't, as in a message being edited.
                if !can_attach {
                    self.action(window, stage(paths));
                } else if let Some(refusal) = refusal {
                    window.set_drop_refusal(refusal.title().into());
                    window.set_drop_refusal_help(refusal.help().into());
                } else {
                    self.action(window, stage(paths));
                    if aside {
                        window.invoke_focus_aside_composer();
                    } else {
                        window.invoke_focus_composer();
                    }
                }
            }
        }
    }

    /// Where files dragged over the window would go, and whether they can.
    fn show_drop_target(&self, window: &ObsidianWindow) {
        let state = &self.app.state;
        if window.get_drop_aside() {
            let destination = state.aside_room().map(|room| state.destination(room));
            window.set_drop_destination(destination.unwrap_or_default().into());
            window.set_dragging(state.aside_can_attach());
        } else {
            window.set_drop_destination(state.upload_destination().into());
            window.set_dragging(state.can_attach());
        }
    }

    /// Run a native file dialog on Slint's executor, replacing any open one.
    fn dialog(&mut self, task: impl std::future::Future<Output = ()> + 'static) {
        if let Some(previous) = self.dialog.take() {
            previous.abort();
        }
        match slint::spawn_local(task) {
            Ok(handle) => self.dialog = Some(handle),
            Err(error) => {
                tracing::error!(%error, "could not open the file dialog");
                self.app.state.notice =
                    Some("Discord Obsidian could not open a file dialog.".into());
            }
        }
    }

    fn stop_backend(&mut self) {
        if let Some(events) = self.events.take() {
            events.abort();
        }
        self.backend = None;
    }

    /// As Discord Obsidian quits: the backend leaves its call and ends its
    /// Discord session, waiting a moment for it, so quitting takes this
    /// account out of the call at once.
    fn quit_backend(&mut self) {
        if let Some(events) = self.events.take() {
            events.abort();
        }
        if let Some(backend) = self.backend.take() {
            backend.shut_down(QUIT_WAIT);
        }
    }

    fn execute(&mut self, effects: Vec<Effect>) {
        for effect in effects {
            match effect {
                Effect::Start(start) => {
                    self.stop_backend();
                    self.app.remember_channels(self.layout.channels.clone());
                    let (backend, mut events) =
                        Backend::start(self.runtime.clone(), self.root.clone(), start);
                    self.backend = Some(backend);
                    let weak = self.weak.clone();
                    // Network work stays on Tokio. Only channel delivery runs on
                    // Slint's executor, which wakes on an event and never polls idle.
                    // Events still apply without a window, so the call and chat go on.
                    match slint::spawn_local(async move {
                        while let Some(event) = events.recv().await {
                            let Some(adapter) = weak.upgrade() else {
                                return;
                            };
                            let window = adapter.borrow().window.upgrade();
                            let mut adapter = adapter.borrow_mut();
                            let mut reach = adapter.apply(event);
                            // What else has arrived meanwhile applies too, before
                            // one refresh: a burst, such as a page of avatars,
                            // lays the window out once rather than per event.
                            for _ in 1..EVENT_BATCH {
                                match events.try_recv() {
                                    Ok(event) => reach = reach.and(adapter.apply(event)),
                                    Err(_) => break,
                                }
                            }
                            // Without a window, a call still rings, and the tray shows
                            // what's unread and offers Disconnect in a call.
                            match window {
                                Some(window) => {
                                    adapter.show(&window, reach);
                                    adapter.open_pending_link(&window);
                                }
                                None => adapter.ring(),
                            }
                            adapter.show_tray();
                        }
                        if let Some(adapter) = weak.upgrade() {
                            let window = adapter.borrow().window.upgrade();
                            let mut adapter = adapter.borrow_mut();
                            adapter.app.stopped();
                            adapter.backend = None;
                            if let Some(window) = window {
                                adapter.refresh(&window);
                            }
                        }
                    }) {
                        Ok(task) => self.events = Some(task),
                        Err(error) => {
                            tracing::error!(%error, "could not connect backend events to Slint");
                            self.backend = None;
                            self.app.stopped();
                        }
                    }
                }
                Effect::PreviewCamera(filming) => {
                    self.preview_camera = None;
                    if let Some((camera, feed)) = filming {
                        let sink = Box::new(feed.mirrored_sink());
                        match obsidian_core::camera::Camera::open(camera.as_deref(), sink) {
                            Ok(camera) => self.preview_camera = Some(camera),
                            Err(error) => self.app.state.voice.error = Some(error.to_string()),
                        }
                    }
                }
                Effect::ListDevices => {
                    let weak = self.weak.clone();
                    // Listing starts the platform's audio service, which can block.
                    let listing = self.runtime.spawn_blocking(|| {
                        voice::list_devices().map_err(|error| error.to_string())
                    });
                    let task = slint::spawn_local(async move {
                        let devices = listing
                            .await
                            .unwrap_or_else(|_| Err("Could not list audio devices.".into()));
                        if let Some(adapter) = weak.upgrade() {
                            let window = adapter.borrow().window.upgrade();
                            let mut adapter = adapter.borrow_mut();
                            adapter.app.preview_devices(devices);
                            if let Some(window) = window {
                                adapter.refresh(&window);
                            }
                        }
                    });
                    if let Err(error) = task {
                        tracing::error!(%error, "could not list audio devices for the preview");
                    }
                }
                Effect::LinkDiscord => {
                    #[cfg(feature = "discord")]
                    self.link_discord(None);
                }
                #[cfg_attr(not(feature = "discord"), allow(unused_variables))]
                Effect::LinkDiscordToken(token) => {
                    #[cfg(feature = "discord")]
                    self.link_discord(Some(token));
                }
                Effect::OpenPage(page) => browser::open(&page),
                Effect::CopyPicture(picture) => crate::copy::picture(picture),
                Effect::StopDiscordLink => {
                    #[cfg(feature = "discord")]
                    {
                        self.linking = None;
                        self.link_run += 1;
                    }
                }
                Effect::Notify(alert) => {
                    // In Game Mode only what's for this account gets through:
                    // calls, mentions and DMs.
                    if GAMING.get() && !alert.call && !alert.mention && !self.direct(&alert.room) {
                        continue;
                    }
                    // A message sounds unless it's in the conversation in front;
                    // a call rings instead.
                    let reading =
                        FOCUSED.get() && self.app.state.selected.as_ref() == Some(&alert.room);
                    if !alert.call && !reading {
                        self.sound(if alert.mention {
                            Sound::Mention
                        } else {
                            Sound::Message
                        });
                    }
                    // Only while Discord Obsidian isn't in front: there the lists show what's new.
                    if !FOCUSED.get()
                        && !alert.call
                        && self.layout.flash_taskbar.unwrap_or(true)
                        && let Some(window) = self.window.upgrade()
                    {
                        attention(&window, true);
                    }
                    // A reminder's notice shows even in front, as Discord's does.
                    if self.layout.notifications.unwrap_or(true)
                        && !streamer_mode::hiding().notifications
                        && (!FOCUSED.get() || alert.reminder)
                    {
                        let style = crate::notify::Style {
                            text: self.layout.notification_text.unwrap_or(true),
                        };
                        self.notifier.show(alert, style);
                    }
                }
                Effect::Sound(sound) => self.sound(sound),
                Effect::Backend(Command::Typing { .. })
                    if !self.layout.share_typing.unwrap_or(true) => {}
                Effect::Backend(command) => {
                    let result = match &self.backend {
                        Some(backend) => backend.send(command),
                        None => Err(command),
                    };
                    if let Err(command) = result {
                        self.app.backend_failed(&command);
                    }
                }
            }
        }
    }

    /// Starts linking a Discord account, by QR code or with a pasted token,
    /// replacing any linking under way. The work runs on Tokio; its progress
    /// reaches the app on Slint's executor.
    #[cfg(feature = "discord")]
    fn link_discord(&mut self, token: Option<String>) {
        self.link_run += 1;
        let run = self.link_run;
        let (task, mut progress) = obsidian_core::discord_link::start(&self.runtime, token);
        self.linking = Some(task);
        let weak = self.weak.clone();
        let task = slint::spawn_local(async move {
            while let Some(step) = progress.recv().await {
                let Some(adapter) = weak.upgrade() else {
                    return;
                };
                let window = adapter.borrow().window.upgrade();
                let mut adapter = adapter.borrow_mut();
                if adapter.link_run != run {
                    return;
                }
                let effects = adapter.app.linking(step);
                adapter.execute(effects);
                if let Some(window) = window {
                    adapter.refresh(&window);
                }
            }
        });
        if let Err(error) = task {
            tracing::error!(%error, "could not follow linking Discord");
            self.linking = None;
        }
    }

    /// Plays one of Discord Obsidian's sounds as the person set them. While deafened, only
    /// deafening's own sounds play.
    fn sound(&self, sound: Sound) {
        // Streamer Mode holds back every sound effect, as Discord's does.
        if streamer_mode::hiding().sounds {
            return;
        }
        let voice = &self.app.state.voice;
        if voice.active() && voice.deafened && !matches!(sound, Sound::Deafen | Sound::Undeafen) {
            return;
        }
        tracing::debug!(?sound, "playing a sound");
        self.play(sound);
    }

    /// Out of a call, mutes or deafens the next one, or stops doing so, with
    /// the sound it makes in a call. Unmuting undeafens, as in a call.
    fn toggle_on_join(&mut self, window: &ObsidianWindow, deafen: bool) {
        let layout = &mut self.layout;
        let sound = if deafen {
            layout.deafen_on_join = !layout.deafen_on_join;
            if layout.deafen_on_join {
                Sound::Deafen
            } else {
                Sound::Undeafen
            }
        } else if layout.deafen_on_join {
            (layout.deafen_on_join, layout.unmute_on_join) = (false, Some(true));
            Sound::Undeafen
        } else {
            let unmute = !layout.unmute_on_join.unwrap_or(true);
            layout.unmute_on_join = Some(unmute);
            if unmute { Sound::Unmute } else { Sound::Mute }
        };
        window.set_unmute_on_join(layout.unmute_on_join.unwrap_or(true));
        window.set_deafen_on_join(layout.deafen_on_join);
        layout.write(&self.root);
        self.play(sound);
    }

    /// Plays a sound on the call's speakers, at the volume set for it.
    fn play(&self, sound: Sound) {
        sounds::play(
            self.layout.sound_set,
            sound,
            self.layout.sound_gain(sound),
            self.app.state.voice.speaker.as_deref(),
        );
    }

    /// Opens a Discord link handed to this start once Discord is online
    /// and no dialog is open. Any app or web page can hand Discord Obsidian a
    /// link, so one never takes an open dialog's place: an Authorize or
    /// Join click meant for what the dialog showed would otherwise land
    /// on what the link opened instead. The opening is scheduled, as its
    /// callback borrows this adapter.
    fn open_pending_link(&mut self, window: &ObsidianWindow) {
        if !self.app.state.discord_online || self.app.state.dialog_open() {
            return;
        }
        let Some(link) = self.pending_link.take() else {
            return;
        };
        let window = window.as_weak();
        slint::Timer::single_shot(Duration::ZERO, move || {
            if let Some(window) = window.upgrade() {
                window.invoke_open_link(link.into());
            }
        });
    }

    fn action(&mut self, window: &ObsidianWindow, action: Action) {
        // A keystroke in the composer changes only the composer, and one in
        // the profile editor only the editor; the rest of the window
        // stays as it is.
        let composing = matches!(action, Action::SetDraft(_) | Action::MentionQuery(_));
        let profiling = matches!(action, Action::WriteProfile { .. });
        // A voice message's controls change only its bubble.
        let voice_message = matches!(
            action,
            Action::ToggleVoiceMessage { .. }
                | Action::SeekVoiceMessage { .. }
                | Action::VoiceMessageRate
                | Action::MuteVoiceMessages
                | Action::VoiceMessageVolume(_)
        );
        // Typing on Roles changes only the settings, too.
        let setting = matches!(
            action,
            Action::WriteServerSetting { .. }
                | Action::WriteMfa(_)
                | Action::Roles(
                    RoleInput::Name(_)
                        | RoleInput::Search(_)
                        | RoleInput::PermissionSearch(_)
                        | RoleInput::MemberSearch(_)
                        | RoleInput::FindCandidates(_)
                )
        );
        // As is typing in a channel's settings.
        let channel_setting = matches!(
            action,
            Action::ChannelSettings(
                ChannelInput::Name(_) | ChannelInput::Topic(_) | ChannelInput::FindMembers(_)
            )
        );
        // Typing in a server's membership form changes only the core's copy;
        // the field already shows it.
        #[cfg(feature = "discord")]
        let joining_text = matches!(
            action,
            Action::AnswerMembership(
                _,
                obsidian_core::obsidian_discord::joining::FormAnswer::Text(_)
            )
        );
        #[cfg(not(feature = "discord"))]
        let joining_text = false;
        // As do Folder Settings' name and colour, until Done.
        let foldering = matches!(
            action,
            Action::WriteFolderName(_) | Action::PickFolderColor(_)
        );
        // As do an app's select menu's, until they tell its app.
        let selecting = matches!(
            action,
            Action::OpenSelect { .. } | Action::PickSelect(_) | Action::SearchSelect(_)
        );
        let effects = self.app.dispatch(action);
        let selecting = selecting && effects.is_empty();
        self.execute(effects);
        if joining_text {
        } else if selecting {
            self.show_select(window);
        } else if foldering {
            self.show_folder_settings(window);
        } else if channel_setting {
            self.show_channel_settings(window);
        } else if voice_message {
            self.show_voice_message(window);
        } else if composing {
            self.show_composer(window);
        } else if profiling {
            self.show_profile_editor(window);
        } else if setting {
            self.show_server_settings(window);
            self.show_mfa(window);
        } else {
            self.refresh(window);
        }
        // A handed link may have waited for the dialog this closed.
        self.open_pending_link(window);
    }

    /// Applies a backend event; the caller shows what it can have changed after.
    fn apply(&mut self, event: Event) -> Reach {
        let reach = Reach::of(&event);
        let effects = self.app.apply(event);
        // What it set off, such as opening a DM that just started, can change
        // anything; a sound changes nothing on screen.
        let reach = if effects
            .iter()
            .all(|effect| matches!(effect, Effect::Sound(_)))
        {
            reach
        } else {
            Reach::EVERYTHING
        };
        self.execute(effects);
        reach
    }
}

impl Drop for Adapter {
    fn drop(&mut self) {
        self.stop_backend();
    }
}

/// The DM calls ringing this account: those it isn't in already.
fn ringing(
    state: &obsidian_core::application::AppState,
) -> impl Iterator<Item = &obsidian_core::chat::ChatRoom> {
    let voice = &state.voice;
    state
        .rooms
        .iter()
        .map(std::sync::Arc::as_ref)
        .filter(|room| room.incoming && !(voice.active() && voice.room.as_ref() == Some(&room.id)))
}

/// Shows a DM call ringing this account in another conversation over
/// everything.
fn show_incoming(
    window: &ObsidianWindow,
    state: &obsidian_core::application::AppState,
    pictures: &mut HashMap<String, slint::Image>,
) {
    // The open DM's own call answers in its panel.
    let shown = ringing(state).find(|room| state.selected.as_ref() != Some(&room.id));
    window.set_incoming_open(shown.is_some());
    if let Some(room) = shown {
        window.set_incoming_room(room.id.as_str().into());
        window.set_incoming_name(room.name.as_str().into());
        window.set_incoming_detail(
            if room.person.is_some() || room.people.is_empty() {
                "Incoming call".into()
            } else {
                format!("{} calling", who_is_here(&room.people))
            }
            .into(),
        );
        window.set_incoming_initial(initial(&room.name));
        window.set_incoming_tint(tint(&room.id));
        window.set_incoming_picture(cached_picture(pictures, state, room.avatar.as_deref()));
    }
}

fn who_is_here(people: &[obsidian_core::chat::VoicePerson]) -> String {
    let names: Vec<&str> = people.iter().map(|person| person.name.as_str()).collect();
    match names.as_slice() {
        [one] => format!("{one} is"),
        [first, second] => format!("{first} and {second} are"),
        [first, second, third] => format!("{first}, {second} and {third} are"),
        [first, second, rest @ ..] => format!("{first}, {second} and {} others are", rest.len()),
        [] => String::new(),
    }
}

fn mention_badge(room: &obsidian_core::chat::ChatRoom) -> SharedString {
    count_badge(room.mentions)
}

/// A count as a badge shows it: nothing for none, and at most "99+".
fn count_badge(count: u64) -> SharedString {
    match count {
        0 => SharedString::default(),
        count if count > 99 => "99+".into(),
        count => count.to_string().into(),
    }
}

/// Avatar tints: mid tones that keep a white initial legible.
const TINTS: [(u8, u8, u8); 8] = [
    (0xc2, 0x55, 0x4d),
    (0xb8, 0x6e, 0x22),
    (0x3a, 0x93, 0x57),
    (0x2b, 0x8a, 0x98),
    (0x4a, 0x74, 0xc9),
    (0x7a, 0x5f, 0xc9),
    (0xb3, 0x4f, 0x8c),
    (0x64, 0x6b, 0x7a),
];

/// The same name always gets the same tint. People are keyed by display name,
/// which is all a reply quote carries, so a quote matches its author's avatar.
fn tint(key: &str) -> slint::Color {
    let hash = key
        .to_lowercase()
        .bytes()
        .fold(0x811c_9dc5_u32, |hash, byte| {
            (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
        });
    // FNV-1a mixes its high bits far better than its low ones.
    let (red, green, blue) = TINTS[(hash >> 20) as usize % TINTS.len()];
    slint::Color::from_rgb_u8(red, green, blue)
}

fn display_part(name: &str) -> &str {
    name.strip_prefix('@')
        .and_then(|rest| rest.split_once(':'))
        .map_or(name, |(local, _)| local)
}

/// A server icon shows the first letter of up to three words, as in "Co-op crew" → "CC", in capitals like Discord.
fn initials(name: &str) -> SharedString {
    let mut words = name
        .split_whitespace()
        .filter_map(|word| word.chars().next());
    let mut text: String = words
        .next()
        .map(|first| first.to_uppercase().collect())
        .unwrap_or_else(|| "?".into());
    text.extend(words.take(2).flat_map(char::to_uppercase));
    text.into()
}

use obsidian_core::chat::file_size;

/// An attachment's place in a message, the attachment, and its preview once
/// it has arrived.
type Preview<'a> = (
    usize,
    &'a obsidian_core::chat::Attachment,
    Option<&'a Arc<Picture>>,
);

/// The size Discord shows stickers at, as their pictures are made.
const STICKER_SIZE: i32 = 160;

/// The line under a Discord DM in the list: the person's custom status or
/// what they're doing on one line, or a group's size; and the address of the
/// picture of the status's custom emoji.
fn dm_detail(room: &obsidian_core::chat::ChatRoom) -> (SharedString, SharedString) {
    if room.network != Network::Discord {
        return Default::default();
    }
    // A voice channel's status, under its name as Discord's list has it:
    // its first custom emoji as a picture, any after it by name.
    if room.voice && !room.direct {
        let (words, emoji) = activity_line(room.activity.as_deref());
        return (
            obsidian_core::discord::emoji_names(&words)
                .into_owned()
                .into(),
            emoji,
        );
    }
    if !room.direct {
        return Default::default();
    }
    if room.person.is_none() {
        return (
            format!("{} members", room.members).into(),
            SharedString::default(),
        );
    }
    activity_line(room.activity.as_deref())
}

/// A count with its noun, such as "1 member" or "12 members".
fn count_of(count: u64, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// `count` with its thousands marked, as Discord writes "3,999".
fn grouped(count: u64) -> String {
    let digits = count.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (at, digit) in digits.char_indices() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

/// A status on one line, as Discord shows it under a name; the profile keeps
/// its own line breaks.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// How the UI names a presence; empty when there's none.
/// `new`, unless it has the same rows as `old`, which then stays. Slint tells
/// lists apart by identity, so a row or profile holding an equal but new list
/// would count as changed and be laid out again, losing its hover and focus.
fn same_list<T: Clone + PartialEq + 'static>(old: &ModelRc<T>, new: ModelRc<T>) -> ModelRc<T> {
    let equal = old.row_count() == new.row_count() && old.iter().eq(new.iter());
    if equal { old.clone() } else { new }
}

/// The width role chips fill in the profile card and the full profile: the
/// cards' widths less their padding.
const PROFILE_CARD_WIDTH: f32 = 300. - 2. * 16.;
const PROFILE_LARGE_WIDTH: f32 = 600. - 2. * 24.;

/// How many emoji the composer suggests for a `:name` word.
const EMOJI_SUGGESTIONS: usize = 10;
/// How many slash commands or choices the composer shows at a time.
#[cfg(feature = "discord")]
const COMMAND_ROWS: usize = 8;

/// The link that shows a blocked message, followed by its item.
const BLOCKED_LINK: &str = "obsidian:blocked/";

fn initial(text: &str) -> SharedString {
    text.chars()
        .next()
        .unwrap_or('?')
        .to_uppercase()
        .to_string()
        .into()
}

/// WebRTC names its default entry "default: Device"; show it as "Default (Device)".
/// How a PulseAudio device list's default entry's id starts: the default
/// device's name, as WebRTC lists it, after `default: `.
const DEFAULT_DEVICE: &str = "name:default: ";

fn device_label(name: &str) -> SharedString {
    match name.strip_prefix("default: ") {
        Some(device) => format!("Default ({device})").into(),
        None => name.into(),
    }
}

/// The row a microphone or speaker picker lists first: the system's default
/// device, whichever it is at the time, as Discord's own "Default".
const DEFAULT_ROW: &str = "Default";

/// Whether a picker of `devices` lists [`DEFAULT_ROW`] first: microphones and
/// speakers do, unless the system lists its default itself, as PulseAudio's
/// "default: Device" entry.
fn lists_default(devices: &[voice::Device], with_default: bool) -> bool {
    with_default
        && !devices
            .iter()
            .any(|device| device.id.starts_with(DEFAULT_DEVICE))
}

/// A device picker's rows, and the chosen one's index. With `with_default`,
/// the first row is the system's default device, which voice uses without a
/// choice; without, as for cameras, the first device is. A chosen device
/// that isn't connected, such as Bluetooth headphones that went away, shows
/// last as not connected, by the name it was last listed with, rather than
/// as no device or as another one. `names` keeps those names. The default
/// entry's id names the device that was the default, and the default it
/// plays on may have changed since, so it stays the default entry.
fn device_rows(
    devices: &[voice::Device],
    chosen: Option<&str>,
    names: &mut HashMap<String, SharedString>,
    with_default: bool,
) -> (Vec<SharedString>, i32) {
    let default = lists_default(devices, with_default);
    let mut rows: Vec<SharedString> = default
        .then(|| SharedString::from(DEFAULT_ROW))
        .into_iter()
        .chain(devices.iter().map(|device| device_label(&device.name)))
        .collect();
    let first = usize::from(default);
    for (device, row) in devices.iter().zip(&rows[first..]) {
        if names.get(&device.id) != Some(row) {
            names.insert(device.id.clone(), row.clone());
        }
    }
    let index = match chosen {
        None => (!rows.is_empty()).then_some(0),
        Some(chosen) => Some(
            devices
                .iter()
                .position(|device| device.id == chosen)
                .or_else(|| {
                    let default = |id: &str| id.starts_with(DEFAULT_DEVICE);
                    default(chosen)
                        .then(|| devices.iter().position(|device| default(&device.id)))
                        .flatten()
                })
                .map(|index| index + first)
                .unwrap_or_else(|| {
                    let name = names
                        .get(chosen)
                        .cloned()
                        .or_else(|| chosen.strip_prefix(voice::NAMED).map(device_label))
                        .unwrap_or_else(|| "Chosen device".into());
                    rows.push(format!("{name} (not connected)").into());
                    rows.len() - 1
                }),
        ),
    };
    let index = index
        .and_then(|index| i32::try_from(index).ok())
        .unwrap_or(-1);
    (rows, index)
}

/// What picking the row at `index` of a microphone or speaker picker chose:
/// the system's default, as none, or a device by its id. None for a row
/// that's no choice, such as a device that isn't connected.
fn device_choice(devices: &[voice::Device], index: i32) -> Option<Option<String>> {
    let index = usize::try_from(index).ok()?;
    if lists_default(devices, true) {
        match index.checked_sub(1) {
            None => Some(None),
            Some(index) => devices.get(index).map(|device| Some(device.id.clone())),
        }
    } else {
        devices.get(index).map(|device| Some(device.id.clone()))
    }
}

/// Repaints the popup on top and the shadow around it, telling Slint they're
/// dirty: it repaints the regions it is told of otherwise, which a popup's
/// contents moving or resizing leaves short of the shadow they draw outside
/// it. A popup in a window of its own repaints the window whole.
fn repaint_popup(window: &ObsidianWindow) {
    use i_slint_core::lengths::{LogicalPoint, LogicalRect, LogicalSize};
    use i_slint_core::window::{PopupWindowLocation, WindowInner};
    /// How far a popup's shadow reaches past it: its 24px blur and 8px drop.
    const SHADOW: f32 = 32.;
    let native = window.window();
    let inner = WindowInner::from_pub(native);
    let size = native.size().to_logical(native.scale_factor());
    let whole = LogicalRect::new(
        LogicalPoint::new(0., 0.),
        LogicalSize::new(size.width, size.height),
    );
    let dirty = inner
        .active_popups()
        .last()
        .and_then(|popup| match &popup.location {
            PopupWindowLocation::ChildWindow(place) => {
                let geometry = i_slint_core::item_tree::ItemTreeRc::borrow_pin(&popup.component)
                    .as_ref()
                    .item_geometry(0);
                Some(LogicalRect::new(*place, geometry.size).inflate(SHADOW, SHADOW))
            }
            PopupWindowLocation::TopLevel(_) => None,
        })
        .and_then(|popup| popup.intersection(&whole))
        .unwrap_or(whole);
    inner
        .window_adapter()
        .renderer()
        .mark_dirty_region(i_slint_core::partial_renderer::DirtyRegion::from(dirty));
    native.request_redraw();
}

fn update_model<T: Clone + PartialEq + 'static>(model: &VecModel<T>, rows: Vec<T>) {
    let common = model.row_count().min(rows.len());
    for (index, row) in rows.iter().take(common).enumerate() {
        if model.row_data(index).as_ref() != Some(row) {
            model.set_row_data(index, row.clone());
        }
    }
    while model.row_count() > rows.len() {
        model.remove(model.row_count() - 1);
    }
    for row in rows.into_iter().skip(common) {
        model.push(row);
    }
}

/// Updates a list of rows that have ids, keeping each row in its place:
/// rows that came or went before or after the rest are inserted or removed,
/// so loading older messages above leaves the rows below untouched, and the
/// rest are set only where they changed.
fn update_model_by_id<T: Clone + PartialEq + 'static>(
    model: &VecModel<T>,
    rows: Vec<T>,
    id: impl Fn(&T) -> SharedString,
) {
    let shown: Vec<SharedString> = model.iter().map(|row| id(&row)).collect();
    let same = |old: usize, new: usize| shown[old] == id(&rows[new]);
    let common = shown.len().min(rows.len());
    let before = (0..common).take_while(|&index| same(index, index)).count();
    let after = (0..common - before)
        .take_while(|&back| same(shown.len() - 1 - back, rows.len() - 1 - back))
        .count();
    for _ in before..shown.len() - after {
        model.remove(before);
    }
    let added = rows.len() - after;
    for (index, row) in rows.into_iter().enumerate() {
        if (before..added).contains(&index) {
            model.insert(index, row);
        } else if model.row_data(index).as_ref() != Some(&row) {
            model.set_row_data(index, row);
        }
    }
}

#[cfg(test)]
mod tests;

/// The add-ons that change what's sent, as the layout keeps them: each off
/// until switched on, keeping its settings while off.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct Addons {
    text_replace: bool,
    replace_rules: String,
    replace_edits: bool,
    send_timestamps: bool,
    unindent: bool,
    silent: bool,
    anonymise: bool,
    /// 0 random letters, 1 always the same name, 2 the time.
    anonymise_method: i32,
    anonymise_name: String,
    translate: bool,
    /// A language code; English when empty.
    translate_language: String,
    image_search: bool,
    /// An index into [`obsidian_core::addons::Engine::ALL`].
    image_engine: i32,
    always_trust: bool,
    show_usernames: bool,
    typing_indicator: bool,
    nsfw_tag: bool,
    spotify_controls: bool,
    speak_messages: bool,
}

impl Addons {
    fn show(&self, window: &ObsidianWindow) {
        window.set_addon_text_replace(self.text_replace);
        window.set_addon_replace_rules(self.replace_rules.as_str().into());
        window.set_addon_replace_edits(self.replace_edits);
        window.set_addon_send_timestamps(self.send_timestamps);
        window.set_addon_unindent(self.unindent);
        window.set_addon_silent(self.silent);
        window.set_addon_anonymise(self.anonymise);
        window.set_addon_anonymise_method(self.anonymise_method.clamp(0, 2));
        window.set_addon_anonymise_name(self.anonymise_name.as_str().into());
        window.set_addon_translate(self.translate);
        window.set_addon_translate_language(self.translate_language.as_str().into());
        window.set_addon_image_search(self.image_search);
        window.set_addon_image_engine(self.image_engine.clamp(0, 5));
        window.set_addon_always_trust(self.always_trust);
        window.set_addon_show_usernames(self.show_usernames);
        window.set_addon_typing_indicator(self.typing_indicator);
        window.set_addon_nsfw_tag(self.nsfw_tag);
        window.set_addon_spotify_controls(self.spotify_controls);
        window.set_addon_speak_messages(self.speak_messages);
    }

    /// The add-ons as Settings shows them now.
    fn chosen(window: &ObsidianWindow) -> Self {
        Self {
            text_replace: window.get_addon_text_replace(),
            replace_rules: window.get_addon_replace_rules().into(),
            replace_edits: window.get_addon_replace_edits(),
            send_timestamps: window.get_addon_send_timestamps(),
            unindent: window.get_addon_unindent(),
            silent: window.get_addon_silent(),
            anonymise: window.get_addon_anonymise(),
            anonymise_method: window.get_addon_anonymise_method(),
            anonymise_name: window.get_addon_anonymise_name().into(),
            translate: window.get_addon_translate(),
            translate_language: window.get_addon_translate_language().into(),
            image_search: window.get_addon_image_search(),
            image_engine: window.get_addon_image_engine(),
            always_trust: window.get_addon_always_trust(),
            show_usernames: window.get_addon_show_usernames(),
            typing_indicator: window.get_addon_typing_indicator(),
            nsfw_tag: window.get_addon_nsfw_tag(),
            spotify_controls: window.get_addon_spotify_controls(),
            speak_messages: window.get_addon_speak_messages(),
        }
    }

    /// What the application runs by them.
    fn applied(&self) -> obsidian_core::addons::Addons {
        use obsidian_core::addons::{Anonymise, Engine};
        obsidian_core::addons::Addons {
            text_replace: self.text_replace.then(|| self.replace_rules.clone()),
            replace_edits: self.replace_edits,
            send_timestamps: self.send_timestamps,
            unindent: self.unindent,
            silent: self.silent,
            anonymise: self.anonymise.then(|| match self.anonymise_method {
                1 => Anonymise::Same(self.anonymise_name.clone()),
                2 => Anonymise::Time,
                _ => Anonymise::Random,
            }),
            translate: self.translate.then(|| {
                Some(self.translate_language.trim())
                    .filter(|language| !language.is_empty())
                    .unwrap_or("en")
                    .to_owned()
            }),
            image_search: self.image_search.then(|| {
                usize::try_from(self.image_engine)
                    .ok()
                    .and_then(|index| Engine::ALL.get(index).copied())
                    .unwrap_or_default()
            }),
            always_trust: self.always_trust,
            show_usernames: self.show_usernames,
            typing_indicator: self.typing_indicator,
            nsfw_tag: self.nsfw_tag,
            spotify_controls: self.spotify_controls,
        }
    }
}

/// The Message Logger add-on's switches as the layout keeps them: on, with
/// everything but ignoring bots, until changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct MessageLogger {
    on: bool,
    deletions: bool,
    edits: bool,
    ignore_bots: bool,
    ghost_pings: bool,
}

impl Default for MessageLogger {
    fn default() -> Self {
        let switches = obsidian_core::message_logger::Switches::default();
        Self {
            on: switches.on,
            deletions: switches.deletions,
            edits: switches.edits,
            ignore_bots: switches.ignore_bots,
            ghost_pings: switches.ghost_pings,
        }
    }
}

impl MessageLogger {
    /// Shows the switches in Settings and sets the add-on going by them.
    fn show(self, window: &ObsidianWindow) {
        window.set_logger_on(self.on);
        window.set_logger_deletions(self.deletions);
        window.set_logger_edits(self.edits);
        window.set_logger_ignore_bots(self.ignore_bots);
        window.set_logger_ghost_pings(self.ghost_pings);
        self.apply();
    }

    /// The switches as Settings shows them now.
    fn chosen(window: &ObsidianWindow) -> Self {
        Self {
            on: window.get_logger_on(),
            deletions: window.get_logger_deletions(),
            edits: window.get_logger_edits(),
            ignore_bots: window.get_logger_ignore_bots(),
            ghost_pings: window.get_logger_ghost_pings(),
        }
    }

    fn apply(self) {
        obsidian_core::message_logger::set(obsidian_core::message_logger::Switches {
            on: self.on,
            deletions: self.deletions,
            edits: self.edits,
            ignore_bots: self.ignore_bots,
            ghost_pings: self.ghost_pings,
        });
    }
}
