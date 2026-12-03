mod output;
mod uart;
mod ws;

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::http::{StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use discopult_protocol::{ServerMsg, UNIVERSE};
use tokio::sync::broadcast;

/// Shared by the web side and the output thread. The server owns all state.
pub struct AppState {
    pub universe: Mutex<[u8; UNIVERSE]>,
    /// (sending client id, message); each client skips its own messages.
    pub tx: broadcast::Sender<(u64, ServerMsg)>,
}

impl AppState {
    pub fn new() -> Self {
        Self { universe: Mutex::new([0; UNIVERSE]), tx: broadcast::channel(1024).0 }
    }
}

/// The Leptos UI, built by `trunk build --release` in ../ui.
#[derive(rust_embed::Embed)]
#[folder = "../ui/dist"]
struct Ui;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    let addr: SocketAddr = std::env::var("DISCOPULT_ADDR")
        .unwrap_or_else(|_| "0.0.0.0:8080".into())
        .parse()?;
    let port: Box<dyn output::DmxPort> = match std::env::var("DISCOPULT_UART") {
        Ok(path) => Box::new(uart::UartDmxPort::open(path)?),
        Err(_) => Box::new(output::Offline),
    };
    log::info!("DMX output: {port}");

    let state = Arc::new(AppState::new());
    output::spawn(port, state.clone());

    let app = Router::new()
        .route("/ws", get(ws::handler))
        .fallback(static_file)
        .with_state(state);
    let listener = tokio::net::TcpListener::bind(addr).await?;
    log::info!("listening on http://{addr}");
    axum::serve(listener, app).await?;
    Ok(())
}

async fn static_file(uri: Uri) -> Response {
    let path = match uri.path().trim_start_matches('/') {
        "" => "index.html",
        p => p,
    };
    match Ui::get(path) {
        Some(file) => (
            [(header::CONTENT_TYPE, file.metadata.mimetype().to_owned())],
            file.data.into_owned(),
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}
