//! Sculta View: a low-footprint Windows viewer for 3D models, built on the sculta engine.
//!
//! One window, in its own small process, per model. Drag to rotate, scroll to zoom,
//! Esc to close. sculta loads every format and renders every frame on the CPU, so the
//! viewer needs no GPU, no runtime and nothing beyond this one executable.
#![windows_subsystem = "windows"]

#[cfg(windows)]
mod register;

#[cfg(windows)]
use sculta_view::{viewer, win};
#[cfg(windows)]
use std::path::PathBuf;

#[cfg(windows)]
const USAGE: &str = "sculta-view [model ...]\n\n\
Opens each model in its own window: .glb .gltf .obj .stl .3mf .ply .off and .sculta scripts.\n\
With no model, asks for one.\n\n\
In a window:\n\
  drag            rotate\n\
  wheel, + / -    zoom (toward the cursor)\n\
  arrow keys      rotate in 15 degree steps\n\
  double-click, Home, R    reset the view\n\
  Esc             close\n\
  drop files      open each in a new window\n\n\
sculta-view --register      add Sculta View to Explorer: \"Open with\", thumbnails, previews\n\
sculta-view --unregister    remove it again";

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("sculta-view runs on Windows only");
    std::process::ExitCode::FAILURE
}

#[cfg(windows)]
fn main() {
    win::enable_dpi_awareness();
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    match args.first().and_then(|a| a.to_str()) {
        Some("--register") => return register::install(),
        Some("--unregister") => return register::uninstall(),
        Some("--help" | "-h" | "/?") => return win::message_box(USAGE, false),
        _ => {}
    }

    let mut files: Vec<PathBuf> = args.into_iter().map(PathBuf::from).collect();
    if files.is_empty() {
        files = win::pick_files();
    }
    let files: Vec<PathBuf> = files
        .into_iter()
        .map(|p| std::path::absolute(&p).unwrap_or(p))
        .collect();
    let Some((first, rest)) = files.split_first() else {
        return;
    };
    // One window per model: every other model gets a process of its own.
    for path in rest {
        viewer::open_in_new_window(path);
    }
    viewer::run(first);
}
