//! nvitop-rs: a Rust port of nvitop (https://github.com/XuehaiPan/nvitop), GPL-3.0.
//! The binary is a thin CLI over these modules; [`api`] is the library entry point.
pub mod api;
pub mod collect;
pub mod exporter;
pub mod fmt;
pub mod graph;
pub mod host;
pub mod monitor;
pub mod nvml;
pub mod screens;
pub mod select;
pub mod term;
pub mod ui;
