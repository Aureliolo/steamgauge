// A console program on Windows opens a console window beside the app.
// Debug builds keep the console, for `cargo run`.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

fn main() -> anyhow::Result<()> {
    steamgauge_app::run()
}
