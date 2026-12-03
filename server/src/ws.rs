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
                    Ok((from, _)) if from == id => continue,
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
}

fn full(state: &AppState) -> ServerMsg {
    ServerMsg::Full { values: state.universe.lock().unwrap().to_vec(), fixtures: state.fixtures.clone() }
}

async fn send(sink: &mut SplitSink<WebSocket, Message>, msg: &ServerMsg) -> Result<(), axum::Error> {
    let json = serde_json::to_string(msg).expect("ServerMsg always serializes");
    sink.send(Message::Text(json.into())).await
}

fn apply(state: &AppState, from: u64, msg: ClientMsg) {
    match msg {
        ClientMsg::Set { ch, v } => {
            let mut universe = state.universe.lock().unwrap();
            let Some(slot) = universe.get_mut(usize::from(ch)) else {
                log::warn!("client {from}: channel {ch} out of range");
                return;
            };
            *slot = v;
            drop(universe);
            let _ = state.tx.send((from, ServerMsg::Ch { ch, v })); // Err = nobody listening
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_updates_and_broadcasts_and_rejects_out_of_range() {
        let state = AppState::new(vec![]);
        let mut rx = state.tx.subscribe();
        apply(&state, 1, ClientMsg::Set { ch: 511, v: 42 });
        assert_eq!(state.universe.lock().unwrap()[511], 42);
        assert_eq!(rx.try_recv().unwrap(), (1, ServerMsg::Ch { ch: 511, v: 42 }));

        apply(&state, 1, ClientMsg::Set { ch: 512, v: 1 });
        assert!(rx.try_recv().is_err());
    }
}
