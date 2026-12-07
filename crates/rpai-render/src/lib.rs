//! Shared scene renderer: a 3D neural network, HUD and chat over ratatui buffers.
#![allow(clippy::needless_range_loop)]
//!
//! Pure and deterministic: no clocks, no OS randomness, no threads, so it
//! compiles for `wasm32` and renders identically in tests.

pub mod app;
pub mod canvas;
pub mod category;
pub mod chat;
pub mod color;
pub mod director;
pub mod fixture;
pub mod graph;
pub mod head;
pub mod hud;
pub mod i18n;
pub mod rng;
pub mod scene;

pub use scene::Scene;
