#![forbid(unsafe_code)]
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(windows)]
mod app;
#[cfg(windows)]
mod coordinator;
#[cfg(windows)]
mod render_image;
#[cfg(windows)]
mod tray;
#[cfg(windows)]
mod ui;

#[cfg(windows)]
fn main() {
    if let Err(error) = app::run() {
        snapmob_platform::show_error(&format!("Could not start SnapMOB:\n{error:#}"));
    }
}

#[cfg(not(windows))]
fn main() {}
