#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod ansi;
mod accounts;
mod apex;
mod app;
mod app_links;
mod backup;
mod battery;
mod box_map;
mod cache;
mod channels;
mod clipboard;
mod i18n;
mod keybinds;
mod music_rich_presence;
mod quest_video;
mod quiet;
mod registry;
mod release_notes;
mod rgb;
mod role_changes;
mod rpc;
mod rtc_regions;
mod soundcloud;
mod saved;
mod screens_on;
mod sensitive;
mod social_watch;
mod tray;
mod typing_signal;
mod voice_call;
mod voice_message;
mod camera;
mod golive;
mod share_picker;
mod gpu_use;
mod audio;
mod autostart;
mod backdrop;
mod backend;
mod better_sessions;
mod browser_locale;
mod compress;
mod dates;
mod decompress;
mod bad_domains;
mod deep_links;
mod safe_mode;
mod demo;
mod desktop_icon;
mod diagnostics;
mod discord_fonts;
mod emoji;
mod emoji_data;
mod features;
mod full_screen;
mod file_dialog;
mod games;
mod live_picture;
mod login_view;
mod captcha_view;
#[cfg(feature = "memprof")]
mod memprof;
mod embed_view;
mod video_player;
mod net_images;
mod open_page;
mod overlay;
mod lottie;
mod narrator;
mod palette;
mod passkey;
mod paths;
mod play_time;
mod picture_text;
mod presence;
mod shortcodes;
mod spellcheck;
mod hibernate;
mod highlight;
mod gifts;
mod invites;
mod hotkey;
#[cfg(target_os = "linux")]
mod linux;
mod markdown;
mod media_copy;
mod store;
mod streamer;
mod style;
mod svg;
mod system_fonts;
mod theme_files;
mod time_query;
mod translate;
mod ui;
mod updater;
mod video;
mod wallpaper_filter;
mod window_frame;
mod window_buttons;
mod window_place;
#[cfg(windows)]
mod window_resize;

const MIN_WINDOW_SIZE: [f32; 2] = [940.0, 560.0];

use eframe::egui;

/// mimalloc hands freed memory back to Windows (the default heap mostly
/// keeps it), so the big burst while loading 100+ servers doesn't stay
/// resident for the rest of the session.
#[cfg(not(feature = "memprof"))]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;
#[cfg(feature = "memprof")]
#[global_allocator]
static GLOBAL: memprof::Prof = memprof::Prof;

/// Window / taskbar icon: the one picked in Settings (the .exe gets the blurple "R" from rustcord.rc).
#[cfg(not(any(windows, target_os = "macos")))]
fn app_icon() -> egui::IconData {
    features::saved_app_icon(paths::config_dir().as_deref()).icon_data()
}

/// The name the app goes by, wherever it shows it: the Discord Obsidian it
/// replaced through that app's own updater, so its users see no new name.
pub const APP_NAME: &str = "Discord Obsidian";

// Keep the bundle's RustCord.icns in the Dock; on Windows `set_app_icon`
// has the right sizes ready-made, where eframe takes 60 ms of every start to
// scale one down. An empty icon tells eframe to leave it alone, while omitting
// the icon installs eframe's default.
#[cfg(any(windows, target_os = "macos"))]
fn app_icon() -> egui::IconData {
    egui::IconData::default()
}

fn main() -> eframe::Result<()> {
    // Before anything (the log, the saved accounts) is written there.
    cache::make_folders_private();
    #[cfg(target_os = "linux")]
    linux::prefer_x11();
    // The uninstaller's "delete my saved login": end every saved session at
    // Discord and forget it, with no window.
    if deep_links::flag("--logout-all") {
        accounts::log_out_all();
        return Ok(());
    }
    // What Discord Obsidian's uninstaller asks of the program it removes;
    // this one takes no discord:// links, so there's nothing to give back.
    if std::env::args().any(|a| a == "--release-discord-links") {
        return Ok(());
    }
    // Launched again while Discord Obsidian runs (a pinned taskbar shortcut while
    // it sits in the tray, or during a call): the running one shows its
    // window and this launch ends, as Discord does, before it starts a log
    // of its own over the running one's (#343). A restart, an update, sign-in
    // or a demo, test window or developer build replaces it or runs beside
    // it as before (see `app::single_instance` and
    // `diagnostics::close_other_instances`).
    // (A `discord://` link this launch was made for goes with it: left for
    // the one running, or for this one if none is.)
    if let Some(Some(link)) = deep_links::of_this_launch() {
        deep_links::leave(&link);
    }
    #[cfg(windows)]
    if app::single_instance()
        && !deep_links::flag(app::REPLACE_RUNNING)
        && !autostart::started_minimized()
        && tray::ask_other_to_show()
    {
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    if app::single_instance()
        && !deep_links::flag(app::REPLACE_RUNNING)
        && !autostart::started_minimized()
        && linux::ask_other_to_show()
    {
        return Ok(());
    }
    diagnostics::tune_allocator();
    diagnostics::init();
    // An update downloaded last time goes in now; its installer starts the
    // new version.
    if updater::install_pending_at_start() {
        return Ok(());
    }
    // (Beside the start, which it would hold up by a few ms.)
    #[cfg(windows)]
    std::thread::spawn(voice::note_what_started_this);
    #[cfg(target_os = "linux")]
    linux::init();
    diagnostics::close_other_instances();
    // (Now that nothing else writes them, and before anything reads them.)
    backup::put_back();
    diagnostics::idle::start();
    i18n::init();
    #[cfg(target_os = "macos")]
    deep_links::mac::listen();
    // (Asked for now, while the key that asks for it is still held.)
    let safe = safe_mode::on();
    let demo = deep_links::flag("--demo");
    let saved = features::WindowPrefs::load(paths::config_dir().as_deref());
    if deep_links::flag(app::OPENGL) || saved.opengl() {
        eframe::OPENGL.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    // The graphics card, the network thread and the saved login's session
    // start now, while the window and the fonts are being set up.
    eframe::prepare();
    let backend = backend::Backend::spawn(demo);
    let launch = app::Launch::begin(&backend, demo);

    let viewport = egui::ViewportBuilder::default()
        .with_title(if demo { "Discord Obsidian (demo)" } else { APP_NAME })
        // Linux: matches rustcord.desktop, so the dock shows RustCord's icon.
        .with_app_id("rustcord")
        .with_inner_size([1280.0, 800.0])
        .with_min_inner_size(MIN_WINDOW_SIZE)
        .with_icon(app_icon())
        // Started at sign-in minimized (`--background`): shown without
        // taking the focus, on its way to the tray (see `RustCord::update`).
        // (A test window never takes the keyboard from what is being used.)
        .with_active(!autostart::started_minimized() && diagnostics::dev_var_os("RUSTCORD_DEV_INPUT").is_none());
    // Discord's desktop app draws its own title bar. On macOS it keeps the
    // window's traffic lights, over the left end of that bar. On Windows it
    // can be Windows' own instead (see window_frame.rs).
    #[cfg(not(target_os = "macos"))]
    let viewport = viewport.with_decorations(saved.windows_title_bar());
    #[cfg(target_os = "macos")]
    let viewport = viewport.with_fullsize_content_view(true).with_titlebar_shown(false).with_title_shown(false);
    // (Windows' can turn see-through at any time, see backdrop.rs.)
    #[cfg(not(windows))]
    let viewport = {
        let clear = !safe && features::window_transparency_on(paths::config_dir().as_deref());
        backdrop::MADE_TRANSPARENT.store(clear, std::sync::atomic::Ordering::Relaxed);
        viewport.with_transparent(clear)
    };
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    // Dev aid: RUSTCORD_DEV_DISPLAY_HZ=200 paces frames as on a 200 Hz
    // screen, whatever screen the (test) window is on.
    if let Some(hz) = diagnostics::dev_var("RUSTCORD_DEV_DISPLAY_HZ").ok().and_then(|v| v.parse().ok()) {
        eframe::DISPLAY_HZ.store(hz, std::sync::atomic::Ordering::Relaxed);
    }
    // Dev aid: RUSTCORD_DEV_CPU_SHAPES=1 builds every shape's edges on the CPU,
    // as egui does, for comparing looks and speed with the GPU's.
    if diagnostics::dev_var_os("RUSTCORD_DEV_CPU_SHAPES").is_some() {
        eframe::egui_glow::painter::CPU_SHAPES.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    let started = std::time::Instant::now();
    let result = eframe::run_native(
        APP_NAME,
        options,
        Box::new(move |cc| {
            #[cfg(target_os = "linux")]
            {
                linux::keep_x_errors_apart(cc);
                linux::use_desktop_pointers(cc);
                linux::wake_on_quit_request(&cc.egui_ctx);
            }
            #[cfg(target_os = "macos")]
            {
                tray::add_edit_menu();
                deep_links::mac::wake(&cc.egui_ctx);
            }
            Ok(Box::new(app::RustCord::new(cc, demo, backend, launch)))
        }),
    );
    // No icon left behind in the notification area.
    tray::remove();
    match &result {
        Ok(()) => log::info!("Discord Obsidian exited normally (window closed)"),
        Err(e) => log::error!("Discord Obsidian exited with an error: {e}"),
    }
    // The graphics driver was updated or restarted: a new RustCord starts with
    // the new one. Twice in a minute, and OpenGL gets to try.
    if matches!(result, Err(eframe::Error::GraphicsCardLost)) {
        let again = started.elapsed() < std::time::Duration::from_secs(60);
        let mut more = Vec::new();
        more.extend(again.then_some(app::OPENGL));
        more.extend(safe.then_some(safe_mode::FLAG));
        match std::env::current_exe().and_then(|exe| app::start_successor(exe, &more)) {
            Ok(()) => return Ok(()),
            Err(e) => log::error!("couldn't start again: {e}"),
        }
    }
    result
}
