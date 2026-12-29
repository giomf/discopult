mod live;
mod output;
mod project;
mod uart;
mod ws;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::Router;
use axum::extract::State;
use axum::http::{StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use discopult_protocol::ServerMsg;
use tokio::sync::broadcast;

use crate::live::Live;

/// Shared by the web side and the output thread. The server owns all state.
pub struct AppState {
    pub live: Mutex<Live>,
    /// Holds fixtures/ and projects/.
    pub data: PathBuf,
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

    pub fn new(live: Live, data: PathBuf, project_path: PathBuf) -> Self {
        Self { live: Mutex::new(live), data, project_path, save_lock: Mutex::new(()), tx: broadcast::channel(1024).0 }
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
        project.live.name,
        project.path.display(),
        project.live.fixtures.len(),
        project.live.functions().len(),
        project.live.panel.widgets.len()
    );

    let state = Arc::new(AppState::new(project.live, data, project.path));
    output::spawn(port, state.clone());
    tokio::spawn(ws::output_feed(state.clone()));

    let app = Router::new()
        .route("/ws", get(ws::handler))
        .route("/project", get(export_project).put(import_project))
        .fallback(static_file)
        .with_state(state);
    let listener = tokio::net::TcpListener::bind(addr).await?;
    log::info!("listening on http://{addr}");
    axum::serve(listener, app).await?;
    Ok(())
}

/// The project file; the UI's link downloads it under the project's name.
async fn export_project(State(state): State<Arc<AppState>>) -> Response {
    match std::fs::read(&state.project_path) {
        Ok(text) => {
            let headers = [(header::CONTENT_TYPE, "application/toml"), (header::CACHE_CONTROL, "no-store")];
            (headers, text).into_response()
        }
        Err(e) => {
            log::error!("export: read {}: {e}", state.project_path.display());
            (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
        }
    }
}

/// Replace the project with the uploaded file; if refused, the body says why. PUT, not POST: browsers don't let
/// other websites send one here.
async fn import_project(State(state): State<Arc<AppState>>, text: String) -> Response {
    match import(&state, &text) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => {
            log::warn!("import refused: {e:#}");
            (StatusCode::UNPROCESSABLE_ENTITY, format!("{e:#}")).into_response()
        }
    }
}

/// Check, write, then run the project in `text` and show it on every desk. On an error the old one stays.
fn import(state: &AppState, text: &str) -> anyhow::Result<()> {
    // held until the new project runs, so no save puts the old functions into the new file
    let _guard = state.save_lock.lock().unwrap_or_else(PoisonError::into_inner);
    let file_name = state.project_path.file_stem().unwrap_or_default().to_string_lossy();
    let new = project::from_text(&state.data, text, &file_name)?;
    project::write(&state.project_path, text)?;
    let mut live = state.live();
    live.replace(new);
    let _ = state.tx.send((None, live.full())); // Err = nobody listening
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_replaces_the_project_or_changes_nothing() {
        let data = std::env::temp_dir().join(format!("discopult-import-{}", std::process::id()));
        std::fs::create_dir_all(data.join("fixtures")).unwrap();
        std::fs::write(data.join("fixtures/dim.toml"), "name = \"Dim\"\n[[channel]]\nname = \"Dimmer\"\ntype = \"intensity\"\n").unwrap();
        let path = data.join("p.toml");
        let project = |lamp: &str, fixture: &str| {
            format!(
                "# {lamp}\n[show]\ncolumns = 5\nrows = 4\n[[patch]]\nname = \"{lamp}\"\nfixture = \"{fixture}\"\naddress = 1\n\
                 [[function]]\ntype = \"scene\"\nname = \"On\"\n[function.values]\n\"{lamp}\" = {{ Dimmer = 255 }}\n"
            )
        };
        let old = project("Old", "dim");
        std::fs::write(&path, &old).unwrap();
        let state = AppState::new(project::from_text(&data, &old, "p").unwrap(), data.clone(), path.clone());
        {
            let mut live = state.live();
            live.set_level("On", 255);
            live.set(0, 9);
            live.master = 100;
            live.blackout = true;
        }
        let mut rx = state.tx.subscribe();

        // refused: file, running project and desks stay as they were
        let e = format!("{:#}", import(&state, &project("New", "nope")).unwrap_err());
        assert!(e.contains("unknown fixture 'nope'"), "{e}");
        assert!(import(&state, "not a project").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), old);
        assert_eq!(state.live().name, "p"); // no name in the text: the file's
        assert_eq!(state.live().fixtures[0].name, "Old");
        assert_eq!(state.live().levels.len(), 1);
        assert!(rx.try_recv().is_err());

        let new = format!("name = \"Party\"\n{}", project("New", "dim"));
        import(&state, &new).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), new);
        let live = state.live();
        assert_eq!(live.name, "Party");
        assert_eq!((live.fixtures[0].name.as_str(), live.levels.len(), live.faders[0]), ("New", 0, 0));
        assert_eq!((live.panel.columns, live.master, live.blackout), (5, 100, true));
        assert_eq!(rx.try_recv().unwrap(), (None, live.full()));
        std::fs::remove_dir_all(&data).unwrap();
    }
}
