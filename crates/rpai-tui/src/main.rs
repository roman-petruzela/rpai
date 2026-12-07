//! J.A.R.V.I.S. terminal client.
//!
//! A separate process from the server, so the server can keep running as a
//! service without a terminal. Talks to the backend over its HTTP API.

mod api;
mod app;
mod audio;
mod face;
mod system;
mod ui;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = api::Client::new(api::ClientConfig::from_env())?;

    // `init` enables raw mode and the alternate screen and installs a panic
    // hook that restores the terminal before the panic message is printed.
    let mut terminal = ratatui::init();
    let result = app::run(&mut terminal, client).await;
    ratatui::restore();
    result.map_err(Into::into)
}
