//! Build Tauri configuration and the app manifest that declares the Agents
//! page commands, so the ACL knows exactly which `allow-*` permissions exist.
use tauri_build::{AppManifest, Attributes};

include!("src/commands.rs");

fn main() {
    println!("cargo:rerun-if-changed=src/commands.rs");
    let attributes = Attributes::new().app_manifest(AppManifest::new().commands(COMMANDS));
    if let Err(error) = tauri_build::try_build(attributes) {
        panic!("tauri-build failed: {error:#}");
    }
}
