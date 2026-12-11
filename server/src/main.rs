mod live;
mod output;
mod project;
mod uart;
mod ws;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::Router;
use axum::http::{StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use discopult_protocol::ServerMsg;
use tokio::sync::broadcast;

use crate::live::Live;

/// Shared by the web side and the output thread. The server owns all state.
pub struct AppState {
    pub live: Mutex<Live>,
    /// Project file the functions are saved to.
    pub project_path: PathBuf,
    /// Serialises saves so an older snapshot never overwrites a newer one.
    pub save_lock: Mutex<()>,
    /// (sending client id, message): that client skips it; None goes to everyone.
    pub tx: broadcast::Sender<(Option<u64>, ServerMsg)>,
}

impl AppState {
    /// The live state. A panic elsewhere while it was locked must not stop the output and every desk with it, so
    /// a poisoned lock is taken as it is.
    pub fn live(&self) -> MutexGuard<'_, Live> {
        self.live.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn new(live: Live, project_path: PathBuf) -> Self {
        Self { live: Mutex::new(live), project_path, save_lock: Mutex::new(()), tx: broadcast::channel(1024).0 }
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

    let data = PathBuf::from(std::env::var_os("DISCOPULT_DATA").unwrap_or_else(|| ".".into()));
    let project = project::load(&data, std::env::var("DISCOPULT_PROJECT").ok().as_deref())?;
    log::info!(
        "project '{}' from {}: {} fixtures, {} functions, {} widgets",
        project.name,
        project.path.display(),
        project.fixtures.len(),
        project.functions.len(),
        project.panel.widgets.len()
    );

    let mut live = Live::new(project.fixtures, project.functions);
    live.panel = project.panel;
    let state = Arc::new(AppState::new(live, project.path));
    output::spawn(port, state.clone());
    tokio::spawn(ws::output_feed(state.clone()));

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
