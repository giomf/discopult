use std::cell::RefCell;

use discopult_protocol::{ClientMsg, ServerMsg, UNIVERSE};
use leptos::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use web_sys::{MessageEvent, WebSocket};

thread_local! {
    static SOCKET: RefCell<Option<WebSocket>> = const { RefCell::new(None) };
}

fn main() {
    console_error_panic_hook::set_once();
    leptos::mount::mount_to_body(App);
}

// shortcut: sends on every input event, no requestAnimationFrame throttle; add one if a busy Pi lags
fn send(msg: &ClientMsg) {
    SOCKET.with_borrow(|socket| {
        if let Some(ws) = socket {
            let _ = ws.send_with_str(&serde_json::to_string(msg).unwrap());
        }
    });
}

// shortcut: no auto-reconnect, the status shows "offline" and the user reloads; add backoff reconnect later
fn connect(chans: Vec<RwSignal<u8>>, online: RwSignal<bool>) {
    let loc = web_sys::window().expect("window").location();
    let scheme = if loc.protocol().is_ok_and(|p| p == "https:") { "wss" } else { "ws" };
    let url = format!("{scheme}://{}/ws", loc.host().expect("location host"));
    let ws = WebSocket::new(&url).expect("valid WebSocket URL");

    let on_message = Closure::<dyn FnMut(MessageEvent)>::new(move |e: MessageEvent| {
        let Some(text) = e.data().as_string() else { return };
        match serde_json::from_str(&text) {
            Ok(ServerMsg::Full { values }) => {
                for (sig, v) in chans.iter().zip(values) {
                    sig.set(v);
                }
            }
            Ok(ServerMsg::Ch { ch, v }) => {
                if let Some(sig) = chans.get(usize::from(ch)) {
                    sig.set(v);
                }
            }
            Err(e) => leptos::logging::warn!("bad server message: {e}"),
        }
    });
    let on_open = Closure::<dyn FnMut()>::new(move || online.set(true));
    let on_close = Closure::<dyn FnMut()>::new(move || online.set(false));
    ws.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
    ws.set_onopen(Some(on_open.as_ref().unchecked_ref()));
    ws.set_onclose(Some(on_close.as_ref().unchecked_ref()));
    // the socket lives as long as the page
    on_message.forget();
    on_open.forget();
    on_close.forget();
    SOCKET.set(Some(ws));
}

#[component]
fn App() -> impl IntoView {
    // one signal per channel: a change re-renders only that fader
    let chans: Vec<RwSignal<u8>> = (0..UNIVERSE).map(|_| RwSignal::new(0)).collect();
    let online = RwSignal::new(false);
    connect(chans.clone(), online);

    view! {
        <header>
            <h1>"discopult"</h1>
            <span class="status" class:online=move || online.get()>
                {move || if online.get() { "online" } else { "offline – reload to reconnect" }}
            </span>
        </header>
        <main class="desk">
            {chans
                .into_iter()
                .enumerate()
                .map(|(ch, value)| view! { <Fader ch={ch as u16} value=value /> })
                .collect_view()}
        </main>
    }
}

#[component]
fn Fader(ch: u16, value: RwSignal<u8>) -> impl IntoView {
    view! {
        <label class="fader">
            <span class="val">{move || value.get()}</span>
            <input
                type="range"
                min="0"
                max="255"
                prop:value=move || value.get().to_string()
                on:input=move |ev| {
                    let v = event_target_value(&ev).parse().unwrap_or(0);
                    value.set(v);
                    send(&ClientMsg::Set { ch, v });
                }
            />
            <span class="ch">{ch + 1}</span>
        </label>
    }
}
