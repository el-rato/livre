//! Logging: daily rolling file in `<data>/logs`, plus stderr in debug builds.
//! Filter with `RUST_LOG` (default `info`).

use livre_core::AppPaths;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::{EnvFilter, fmt, prelude::*};

/// Keep the returned guard alive for the whole program so logs are flushed.
pub fn init(paths: &AppPaths) -> anyhow::Result<WorkerGuard> {
    let file_appender = tracing_appender::rolling::daily(paths.logs(), "livre.log");
    let (file_writer, guard) = tracing_appender::non_blocking(file_appender);

    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let file_layer = fmt::layer().with_writer(file_writer).with_ansi(false);
    let stderr_layer = cfg!(debug_assertions).then(|| fmt::layer().with_writer(std::io::stderr));

    tracing_subscriber::registry()
        .with(filter)
        .with(file_layer)
        .with(stderr_layer)
        .try_init()?;

    // A panic on a worker thread otherwise vanishes silently (the release
    // build has no console): put it in the log with where it happened, and in
    // a report the reader can find in Settings.
    let root = paths.root().to_path_buf();
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let thread = thread.name().unwrap_or("unnamed");
        let backtrace = std::backtrace::Backtrace::force_capture();
        tracing::error!(%thread, "panic: {info}\n{backtrace}");
        crate::crash::write(&root, thread, &info.to_string(), &backtrace.to_string());
        default_hook(info);
    }));
    Ok(guard)
}
