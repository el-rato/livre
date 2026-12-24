//! The Files and Problem reports sections of Settings.

use livre_core::AppPaths;
use slint::{ComponentHandle, Weak};

use crate::file_types::{self, Kind};
use crate::{AppWindow, SystemState, crash};

fn show_reports(ui: &AppWindow, paths: &AppPaths) {
    ui.global::<SystemState>()
        .set_reports(crash::reports(paths.root()).len() as i32);
}

/// Ask the system what opens books (it runs a program: off the UI thread).
fn check_defaults(weak: Weak<AppWindow>, status: Option<String>) {
    let epub = file_types::is_default(Kind::Epub).unwrap_or(false);
    let pdf = file_types::is_default(Kind::Pdf).unwrap_or(false);
    let _ = weak.upgrade_in_event_loop(move |ui| {
        let state = ui.global::<SystemState>();
        state.set_opens_epub(epub);
        state.set_opens_pdf(pdf);
        if let Some(status) = status {
            state.set_open_status(status.into());
        }
    });
}

fn in_background(work: impl FnOnce() + Send + 'static) {
    let spawned = std::thread::Builder::new()
        .name("system".into())
        .spawn(work);
    if let Err(err) = spawned {
        tracing::error!(%err, "could not start the system thread");
    }
}

/// Wire the controls. Call once, after the toast is installed.
pub fn install(ui: &AppWindow, paths: &AppPaths) {
    let state = ui.global::<SystemState>();
    state.set_version(env!("CARGO_PKG_VERSION").into());
    show_reports(ui, paths);
    let weak = ui.as_weak();
    in_background(move || check_defaults(weak, None));

    let weak = ui.as_weak();
    state.on_make_default(move |which| {
        let kind = if which == 1 { Kind::Pdf } else { Kind::Epub };
        let weak = weak.clone();
        in_background(move || {
            let status = file_types::make_default(kind).unwrap_or_else(|err| {
                tracing::warn!(%err, ?kind, "could not become the default");
                err
            });
            check_defaults(weak, Some(status));
        });
    });

    let (weak, p) = (ui.as_weak(), paths.clone());
    state.on_copy_report(move || {
        let Some(ui) = weak.upgrade() else { return };
        let copied = crash::reports(p.root())
            .first()
            .and_then(|file| std::fs::read_to_string(file).ok())
            .is_some_and(|text| crate::reader::copy_text(&text));
        ui.invoke_show_toast(if copied {
            "Report copied.".into()
        } else {
            "Couldn't copy the report.".into()
        });
    });
    let p = paths.clone();
    state.on_show_reports(move || {
        let dir = crash::dir(p.root());
        let open = if cfg!(windows) {
            "explorer.exe"
        } else {
            "xdg-open"
        };
        if let Err(err) = std::process::Command::new(open).arg(dir).spawn() {
            tracing::warn!(%err, "could not open the reports folder");
        }
    });
    let (weak, p) = (ui.as_weak(), paths.clone());
    state.on_clear_reports(move || {
        crash::clear(p.root());
        if let Some(ui) = weak.upgrade() {
            show_reports(&ui, &p);
        }
    });

    if crash::take_unseen(paths.root()) {
        ui.invoke_show_toast(
            "Something went wrong last time. A report is in Settings, on this computer only."
                .into(),
        );
    }
}
