//! What the viewer (`src/main.rs`) and its File Explorer add-in (`shell/`) share: loading models
//! through sculta, drawing them on the CPU, and the model view you can turn and zoom.
//!
//! Only the modules that talk to Windows are limited to it. Everything that calls sculta-core
//! builds and is tested on every system.

pub mod addin;
pub mod camera;
pub mod model;
pub mod png;
pub mod render;
pub mod tasks;
pub mod thumbnail;
#[cfg(windows)]
pub mod viewer;
#[cfg(windows)]
pub mod win;
