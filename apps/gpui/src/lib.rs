//! srelens 1.5 on GPUI Kit (#1172): a native window that calls the crates
//! directly, built beside the Tauri app until every screen on the epic's list
//! works here.

pub mod access;
pub mod backend;
pub mod components;
#[cfg(test)]
mod fixtures;
pub mod kinds;
pub mod logs;
pub mod manifest;
pub mod marks;
pub mod nav;
pub mod overview;
pub mod problems;
pub mod resources;
pub mod settings;
pub mod shell;
pub mod status;
pub mod theme;
