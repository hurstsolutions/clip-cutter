//! The Tauri-independent part of a ClipCutter job: request checks, the job
//! runner and its progress events, the real cc-download + cc-core pipeline,
//! and sidecar/work-folder paths. Used by the desktop app and by `cc-cli`.
pub mod activity;
pub mod disk;
pub mod job;
pub mod log;
mod parts;
pub mod paths;
pub mod pipeline;
pub mod recent;

pub use disk::sweep_stale;
