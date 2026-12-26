// No console window in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod ai;
mod covers;
mod crash;
mod file_types;
mod free_books;
mod library_ui;
mod logging;
mod pdfium;
mod quote;
mod reader;
mod stats;
mod system;
mod update;
mod voices;

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use anyhow::Context;
use chrono::Timelike;
use livre_core::{AppPaths, Settings, ThemeMode as CoreTheme};
use slint::winit_030::{EventResult, WinitWindowAccessor, winit};
use slint::{ComponentHandle, Timer, TimerMode};

slint::include_modules!();

fn main() -> anyhow::Result<()> {
    #[cfg(target_os = "linux")]
    {
        raise_stack_limit();
        work_around_amd_textures();
    }
    let paths = AppPaths::resolve().context("resolving app data folder")?;
    let _log_guard = logging::init(&paths)?;
    tracing::info!(version = env!("CARGO_PKG_VERSION"), root = ?paths.root(), "starting Livre");

    // Before the library starts: imports render PDF covers with it.
    pdfium::load(paths.root());
    let settings = Settings::load(&paths.settings_file());

    #[cfg(target_os = "linux")]
    select_linux_backend().context("starting the windowing backend")?;
    let ui = AppWindow::new().context("creating main window")?;
    ui.global::<Theme>().set_mode(to_ui_theme(settings.theme));
    ui.set_greeting(greeting(chrono::Local::now().hour()).into());
    // Debug builds: `LIVRE_PAGE=4` opens on a sidebar page (screenshots in
    // UI checks; synthetic clicks don't reach Slint).
    #[cfg(debug_assertions)]
    if let Some(page) = std::env::var("LIVRE_PAGE")
        .ok()
        .and_then(|p| p.parse().ok())
    {
        ui.set_page(page);
    }
    // `LIVRE_SLOW=8` plays opening and closing a book 8 times slower.
    #[cfg(debug_assertions)]
    if let Some(slow) = std::env::var("LIVRE_SLOW")
        .ok()
        .and_then(|s| s.parse().ok())
    {
        ui.set_slow_motion(slow);
    }

    let settings_file = paths.settings_file();
    ui.on_theme_selected(move |mode| {
        let mut settings = Settings::load(&settings_file);
        settings.theme = from_ui_theme(mode);
        match settings.save(&settings_file) {
            Ok(()) => tracing::info!(theme = ?settings.theme, "theme changed"),
            Err(err) => tracing::error!(%err, "could not save settings"),
        }
    });

    install_toast(&ui);
    ai::install(&ui, &paths);
    system::install(&ui, &paths);
    update::install(&ui, &paths);
    let _midnight = stats::install(&ui, &paths);
    quote::install(&ui, &paths);
    voices::install(&ui, &paths);
    covers::install(&ui, &paths);
    free_books::install(&ui, &paths);
    let reader = reader::install(&ui, &paths);
    let _library = library_ui::install(&ui, &paths, reader).context("opening the library")?;
    install_drag_and_drop(&ui, &paths);

    // Files passed on the command line (or via "Open with") are imported;
    // a single book opens straight away.
    let args: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    if !args.is_empty() {
        library_ui::import_in_background(ui.as_weak(), paths.clone(), args, true);
    }

    ui.show().context("showing main window")?;
    // The native window only exists once the event loop runs.
    let weak = ui.as_weak();
    let _ = slint::spawn_local(async move {
        let Some(ui) = weak.upgrade() else { return };
        match ui.window().winit_window().await {
            // Give Windows a moment to finish showing the window first;
            // moving it mid-creation can leave it minimized.
            Ok(w) => Timer::single_shot(Duration::from_millis(250), move || {
                if !w.is_minimized().unwrap_or(false) {
                    fit_to_screen(&w);
                }
            }),
            Err(err) => tracing::debug!(%err, "no winit window to fit"),
        }
    });
    slint::run_event_loop().context("running event loop")?;
    reader::save_on_exit();
    ui.hide().ok();
    tracing::info!("Livre closed");
    update::restart_if_asked();
    Ok(())
}

/// The app id that ties Livre's window to `livre.desktop` (Wayland `app_id`,
/// X11 `WM_CLASS`), so docks and taskbars show the right name and icon.
#[cfg(target_os = "linux")]
const LINUX_APP_ID: &str = "livre";

#[cfg(target_os = "linux")]
fn select_linux_backend() -> Result<(), slint::PlatformError> {
    use winit::platform::wayland::WindowAttributesExtWayland;
    slint::BackendSelector::new()
        .backend_name("winit".into())
        // Sets the same field winit uses for both Wayland and X11.
        .with_winit_window_attributes_hook(|attrs| attrs.with_name(LINUX_APP_ID, LINUX_APP_ID))
        .select()
}

/// The code Slint generates for the main window needs over 8 MB of stack in
/// debug builds, which is all Linux gives by default. The main thread's stack
/// grows on demand up to the current limit, so raising it here is enough.
/// (Windows: `/STACK` in build.rs.)
#[cfg(target_os = "linux")]
fn raise_stack_limit() {
    use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
    const STACK: u64 = 64 * 1024 * 1024;
    let limit = getrlimit(Resource::Stack);
    // `None` means unlimited.
    let wanted = limit.maximum.map_or(STACK, |max| max.min(STACK));
    if limit.current.is_some_and(|now| now < wanted) {
        let raised = Rlimit {
            current: Some(wanted),
            maximum: limit.maximum,
        };
        if let Err(err) = setrlimit(Resource::Stack, raised) {
            eprintln!("could not raise the stack limit: {err}");
        }
    }
}

/// Mesa's radeonsi driver (seen on Vega graphics, Mesa 26.3) can leave a small
/// texture half drawn when it reuses compressed memory: Slint tints icons
/// that way, so icons lost pieces when their colour changed. Other drivers
/// ignore the variable; one set by the user is kept.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn work_around_amd_textures() {
    if std::env::var_os("AMD_DEBUG").is_none() {
        // SAFETY: first thing in main, before any other thread exists.
        unsafe { std::env::set_var("AMD_DEBUG", "nodcc") };
    }
}

/// Center the window on its monitor, shrinking it if it wouldn't fit
/// (Windows' default placement can push the bottom under the taskbar).
/// Wayland doesn't let apps position windows, so there it only resizes; the
/// compositor places (or tiles) the window.
fn fit_to_screen(w: &winit::window::Window) {
    let Some(monitor) = w.current_monitor() else {
        return;
    };
    let screen = monitor.size();
    let origin = monitor.position();
    let frame = w.outer_size();
    let inner = w.inner_size();
    let chrome_h = frame.height.saturating_sub(inner.height);
    // Leave room for the taskbar and some breathing space.
    let max_w = screen.width * 92 / 100;
    let max_h = screen.height * 86 / 100;
    let mut frame_w = frame.width;
    let mut frame_h = frame.height;
    if frame.width > max_w || frame.height > max_h {
        let width = inner.width.min(max_w);
        let height = inner.height.min(max_h.saturating_sub(chrome_h));
        let _ = w.request_inner_size(winit::dpi::PhysicalSize::new(width, height));
        frame_w = width + frame.width.saturating_sub(inner.width);
        frame_h = height + chrome_h;
    }
    let x = origin.x + (screen.width.saturating_sub(frame_w) / 2) as i32;
    let y = origin.y + (screen.height.saturating_sub(frame_h) * 2 / 5) as i32;
    tracing::debug!(?screen, ?frame, frame_w, frame_h, x, y, "fit to screen");
    w.set_outer_position(winit::dpi::PhysicalPosition::new(x, y));
}

/// A short message at the bottom of the window that fades after a few seconds.
fn install_toast(ui: &AppWindow) {
    let timer = Rc::new(Timer::default());
    let weak = ui.as_weak();
    let present = Rc::new(move |text: slint::SharedString, undo: i32| {
        let Some(ui) = weak.upgrade() else { return };
        // Longer messages stay longer: about 15 characters a second.
        let least = if undo > 0 { 8000 } else { 3200 };
        let shown = (text.chars().count() as u64 * 65).clamp(least, 12_000);
        ui.set_toast(text);
        ui.set_toast_undo(undo);
        ui.set_toast_visible(true);
        let weak = weak.clone();
        timer.start(
            TimerMode::SingleShot,
            Duration::from_millis(shown),
            move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_toast_visible(false);
                }
            },
        );
    });
    let show = present.clone();
    ui.on_show_toast(move |text| show(text, 0));
    ui.on_show_undo(move |text, book| present(text, book));
}

/// Files dragged from the file manager onto the window are imported. winit delivers one
/// event per file, so collect them briefly and import them as one batch.
fn install_drag_and_drop(ui: &AppWindow, paths: &AppPaths) {
    let pending: Rc<RefCell<Vec<PathBuf>>> = Rc::default();
    let batch_timer = Rc::new(Timer::default());
    let weak = ui.as_weak();
    let paths = paths.clone();

    ui.window().on_winit_window_event(move |_window, event| {
        let Some(ui) = weak.upgrade() else {
            return EventResult::Propagate;
        };
        match event {
            winit::event::WindowEvent::HoveredFile(_) => ui.set_drop_active(true),
            winit::event::WindowEvent::HoveredFileCancelled => ui.set_drop_active(false),
            winit::event::WindowEvent::DroppedFile(path) => {
                ui.set_drop_active(false);
                pending.borrow_mut().push(path.clone());
                let pending = pending.clone();
                let weak = weak.clone();
                let paths = paths.clone();
                batch_timer.start(
                    TimerMode::SingleShot,
                    Duration::from_millis(150),
                    move || {
                        let files = std::mem::take(&mut *pending.borrow_mut());
                        tracing::info!(count = files.len(), "files dropped");
                        library_ui::import_in_background(weak.clone(), paths.clone(), files, false);
                    },
                );
            }
            _ => {}
        }
        EventResult::Propagate
    });
}

fn greeting(hour: u32) -> &'static str {
    match hour {
        5..=11 => "Good morning",
        12..=17 => "Good afternoon",
        _ => "Good evening",
    }
}

fn to_ui_theme(mode: CoreTheme) -> ThemeMode {
    match mode {
        CoreTheme::Auto => ThemeMode::Auto,
        CoreTheme::Original => ThemeMode::Original,
        CoreTheme::Paper => ThemeMode::Paper,
        CoreTheme::Night => ThemeMode::Night,
        CoreTheme::Contrast => ThemeMode::Contrast,
    }
}

fn from_ui_theme(mode: ThemeMode) -> CoreTheme {
    match mode {
        ThemeMode::Auto => CoreTheme::Auto,
        ThemeMode::Original => CoreTheme::Original,
        ThemeMode::Paper => CoreTheme::Paper,
        ThemeMode::Night => CoreTheme::Night,
        ThemeMode::Contrast => CoreTheme::Contrast,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn greeting_by_hour() {
        assert_eq!(greeting(8), "Good morning");
        assert_eq!(greeting(14), "Good afternoon");
        assert_eq!(greeting(22), "Good evening");
        assert_eq!(greeting(2), "Good evening");
    }

    #[test]
    fn theme_mapping_round_trips() {
        for m in [
            CoreTheme::Auto,
            CoreTheme::Original,
            CoreTheme::Paper,
            CoreTheme::Night,
            CoreTheme::Contrast,
        ] {
            assert_eq!(from_ui_theme(to_ui_theme(m)), m);
        }
    }
}
