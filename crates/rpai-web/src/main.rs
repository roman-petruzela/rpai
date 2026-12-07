//! Browser entry point. On native targets this binary only prints a hint; the
//! real client is built for `wasm32-unknown-unknown` with `trunk`.

#[cfg(target_arch = "wasm32")]
mod web;

fn main() {
    #[cfg(target_arch = "wasm32")]
    web::run();
    #[cfg(not(target_arch = "wasm32"))]
    eprintln!("rpai-web is a browser client: build it with `trunk build` (target wasm32-unknown-unknown).");
}
