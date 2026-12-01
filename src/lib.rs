// A desktop launcher may close its log pipe while the application is running.
macro_rules! diagnostic {
    ($($arg:tt)*) => {{
        use std::io::Write;
        let _ = writeln!(std::io::stderr().lock(), $($arg)*);
    }};
}

mod capture;
mod doctor;
mod game_page;
mod gamescope;
mod gnome;
mod gpu;
mod input;
mod kwin;
mod locale;
mod native;
mod preview;
mod probe;
mod render_client;
mod render_device;
mod render_worker;
mod session;
mod settings;
mod shortcut;
mod standalone;
mod upscale;
mod viewport;

pub(crate) fn lock_or_recover<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(crate) fn wait_timeout_or_recover<'a, T>(
    condvar: &std::sync::Condvar,
    guard: std::sync::MutexGuard<'a, T>,
    duration: std::time::Duration,
) -> (std::sync::MutexGuard<'a, T>, std::sync::WaitTimeoutResult) {
    condvar
        .wait_timeout(guard, duration)
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub use probe::run as run_probe;
pub use render_worker::run as run_render_worker;
pub use standalone::run;
