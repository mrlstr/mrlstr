//! Mr. Lister desktop shell. No plugins or domain IPC commands are exposed in M0.

/// Open the local desktop window.
///
/// # Errors
/// Returns a Tauri error if the application cannot initialize or run.
pub fn run() -> Result<(), tauri::Error> {
    tauri::Builder::default().run(tauri::generate_context!())
}
