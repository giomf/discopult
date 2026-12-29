//! One WebSocket per browser: full snapshot on connect, then changes from other clients.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::response::Response;
use discopult_protocol::{ClientMsg, ServerMsg};
use futures_util::stream::SplitSink;
use futures_util::{SinkExt, StreamExt};
use tokio::sync::broadcast::error::RecvError;

use crate::AppState;

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

pub async fn handler(ws: WebSocketUpgrade, State(state): State<Arc<AppState>>) -> Response {
    ws.on_upgrade(move |socket| client(socket, state))
}

async fn client(socket: WebSocket, state: Arc<AppState>) {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let (mut sink, mut stream) = socket.split();
    let mut rx = state.tx.subscribe(); // before the snapshot, so no change falls in between
    if send(&mut sink, &full(&state)).await.is_err() {
        return;
    }
    loop {
        tokio::select! {
            update = rx.recv() => {
                let msg = match update {
                    // no echo: it would make the sender's fader jump back while dragging
                    Ok((Some(from), _)) if from == id => continue,
                    Ok((_, msg)) => msg,
                    Err(RecvError::Lagged(_)) => full(&state),
                    Err(RecvError::Closed) => break,
                };
                if send(&mut sink, &msg).await.is_err() {
                    break;
                }
            }
            incoming = stream.next() => match incoming {
                Some(Ok(Message::Text(text))) => match serde_json::from_str(text.as_str()) {
                    Ok(msg) => apply(&state, id, msg),
                    Err(e) => log::warn!("client {id}: bad message: {e}"),
                },
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                Some(Ok(_)) => {}
            }
        }
    }
    // a desk that left mid-edit (reload, Wi-Fi gone) never sends EditEnd: put the faders back for it
    let mut live = state.live();
    if live.edit_end(id) {
        let _ = state.tx.send((None, ServerMsg::Values { values: live.faders.to_vec() }));
    }
}

fn full(state: &AppState) -> ServerMsg {
    state.live().full()
}

async fn send(sink: &mut SplitSink<WebSocket, Message>, msg: &ServerMsg) -> Result<(), axum::Error> {
    let json = serde_json::to_string(msg).expect("ServerMsg always serializes");
    sink.send(Message::Text(json.into())).await
}

fn apply(state: &AppState, from: u64, msg: ClientMsg) {
    // Err from send = nobody listening
    let broadcast = |to_sender: bool, msg| {
        let _ = state.tx.send((if to_sender { None } else { Some(from) }, msg));
    };
    // a refused change is only logged
    let done = |result: Result<(), String>| result.inspect_err(|e| log::warn!("client {from}: {e}")).is_ok();
    // what the message changed in the project file: all are saved, the function list also goes to every desk
    let (mut functions, mut panel, mut renamed) = (false, false, false);
    let mut live = state.live();
    match msg {
        ClientMsg::Set { ch, v } => {
            if live.set(ch, v) {
                broadcast(false, ServerMsg::Ch { ch, v });
            } else {
                log::warn!("client {from}: channel {ch} out of range");
            }
        }
        ClientMsg::Clear => {
            live.clear();
            broadcast(true, ServerMsg::Values { values: live.faders.to_vec() });
        }
        ClientMsg::FunctionLevel { name, level } => {
            if live.set_level(&name, level) {
                broadcast(false, ServerMsg::Level { name, level });
            } else {
                log::warn!("client {from}: no function '{name}'");
            }
        }
        ClientMsg::EditStart { function } => {
            if live.edit_start(function.as_deref(), from) {
                broadcast(true, ServerMsg::Values { values: live.faders.to_vec() });
            } else {
                log::warn!("client {from}: no function '{}'", function.unwrap_or_default());
            }
        }
        ClientMsg::EditEnd => {
            if live.edit_end(from) {
                broadcast(true, ServerMsg::Values { values: live.faders.to_vec() });
            }
        }
        ClientMsg::SceneRecord { name, fixtures } => functions = done(live.record(&name, &fixtures)),
        ClientMsg::ChaserRecord { name, steps, speed } => functions = done(live.record_chaser(&name, steps, speed)),
        ClientMsg::PatternRecord { name, pattern } => functions = done(live.record_pattern(&name, pattern)),
        ClientMsg::Master { level } => {
            live.master = level;
            broadcast(false, ServerMsg::Master { level });
        }
        ClientMsg::Blackout { on } => {
            live.blackout = on;
            broadcast(false, ServerMsg::Blackout { on });
        }
        ClientMsg::PanelSet { panel: new } => match new.check() {
            Ok(()) => {
                live.panel = new.clone();
                broadcast(false, ServerMsg::Panel { panel: new });
                panel = true;
            }
            // the sender gets the stored panel back, so its screen shows what is really there
            Err(e) => {
                log::warn!("client {from}: show not taken: {e}");
                broadcast(true, ServerMsg::Panel { panel: live.panel.clone() });
            }
        },
        ClientMsg::ProjectName { name } => match name.trim() {
            "" => log::warn!("client {from}: project name is empty"),
            name => {
                live.name = name.to_owned();
                broadcast(true, ServerMsg::ProjectName { name: live.name.clone() });
                renamed = true;
            }
        },
        ClientMsg::FunctionDelete { name } => functions = live.delete(&name),
        ClientMsg::FunctionsClear => {
            live.clear_functions();
            functions = true;
        }
        ClientMsg::FunctionRename { from: old, to } => {
            functions = done(live.rename(&old, &to));
            if functions {
                broadcast(true, ServerMsg::Panel { panel: live.panel.clone() }); // its widgets followed
            }
        }
    }
    if functions {
        broadcast(true, live.functions_msg());
    }
    if functions || panel || renamed {
        drop(live);
        save(state);
    }
}

/// Write the name, the functions and the panel to the project file. Takes the snapshot under `save_lock`, so the last save
/// always has the latest functions even when two clients record at once.
fn save(state: &AppState) {
    let _guard = state.save_lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (name, functions, panel, fixtures) = {
        let live = state.live();
        (live.name.clone(), live.functions().to_vec(), live.panel.clone(), live.fixtures.clone())
    };
    if let Err(e) = crate::project::save(&state.project_path, &name, &functions, &panel, &fixtures) {
        // shortcut: only logged, the browser isn't told; functions stay in memory until the next save works
        log::error!("saving the project failed: {e:#}");
    }
}

/// How often browsers get the output while it changes (~15 per second).
const OUTPUT_PERIOD: std::time::Duration = std::time::Duration::from_millis(66);

/// Send the output to all browsers whenever it changed, so their output bars show exactly what
/// goes out, whatever is playing.
pub async fn output_feed(state: Arc<AppState>) {
    let mut last = state.live().output();
    let mut tick = tokio::time::interval(OUTPUT_PERIOD);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        let out = state.live().output();
        if out != last {
            last = out;
            let _ = state.tx.send((None, ServerMsg::Output { values: out.to_vec() }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live::Live;

    #[test]
    fn set_updates_and_broadcasts_and_rejects_out_of_range() {
        let state = AppState::new(Live::new(vec![], vec![]), Default::default(), Default::default());
        let mut rx = state.tx.subscribe();
        apply(&state, 1, ClientMsg::Set { ch: 511, v: 42 });
        assert_eq!(state.live().faders[511], 42);
        assert_eq!(rx.try_recv().unwrap(), (Some(1), ServerMsg::Ch { ch: 511, v: 42 }));

        apply(&state, 1, ClientMsg::Set { ch: 512, v: 1 });
        assert!(rx.try_recv().is_err());

        apply(&state, 1, ClientMsg::Clear);
        assert_eq!(state.live().faders[511], 0);
        assert!(matches!(rx.try_recv().unwrap(), (None, ServerMsg::Values { .. })));
    }
}
