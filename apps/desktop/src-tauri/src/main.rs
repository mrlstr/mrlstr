//! Desktop executable entry point.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() -> Result<(), tauri::Error> {
    mrlstr_desktop_lib::run()
}
