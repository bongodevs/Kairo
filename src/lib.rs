#![forbid(unsafe_code)]

pub mod config;
pub mod telemetry;

mod app;
mod error;
mod players;
mod rest;
mod route_planner;
mod session;
mod sources;
mod stats;
mod tracks;
mod utils;
mod ws;

pub use app::{serve, serve_with_shutdown};

#[cfg(test)]
#[path = "tests/mod.rs"]
mod tests;
