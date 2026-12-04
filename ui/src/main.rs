use std::cell::RefCell;

use discopult_protocol::{ClientMsg, Fixture, ServerMsg, UNIVERSE};
use leptos::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use web_sys::{HtmlInputElement, MessageEvent, WebSocket};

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
fn connect(chans: Vec<RwSignal<u8>>, fixtures: RwSignal<Vec<Fixture>>, online: RwSignal<bool>) {
    let loc = web_sys::window().expect("window").location();
    let scheme = if loc.protocol().is_ok_and(|p| p == "https:") { "wss" } else { "ws" };
    let url = format!("{scheme}://{}/ws", loc.host().expect("location host"));
    let ws = WebSocket::new(&url).expect("valid WebSocket URL");

    let on_message = Closure::<dyn FnMut(MessageEvent)>::new(move |e: MessageEvent| {
        let Some(text) = e.data().as_string() else { return };
        match serde_json::from_str(&text) {
            Ok(ServerMsg::Full { values, fixtures: patch }) => {
                for (sig, v) in chans.iter().zip(values) {
                    sig.set(v);
                }
                fixtures.set(patch);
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

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Fixtures,
    Dmx,
}

#[component]
fn App() -> impl IntoView {
    // one signal per channel: a change re-renders only that fader; both tabs share them
    let chans: Vec<RwSignal<u8>> = (0..UNIVERSE).map(|_| RwSignal::new(0)).collect();
    let fixtures = RwSignal::new(Vec::<Fixture>::new());
    let online = RwSignal::new(false);
    let tab = RwSignal::new(Tab::Fixtures);
    connect(chans.clone(), fixtures, online);

    view! {
        <header>
            <h1>"discopult"</h1>
            <nav>
                <button class:active=move || tab.get() == Tab::Fixtures on:click=move |_| tab.set(Tab::Fixtures)>
                    "Fixtures"
                </button>
                <button class:active=move || tab.get() == Tab::Dmx on:click=move |_| tab.set(Tab::Dmx)>
                    "DMX"
                </button>
            </nav>
            <span class="status" class:online=move || online.get()>
                {move || if online.get() { "online" } else { "offline – reload to reconnect" }}
            </span>
        </header>
        {move || match tab.get() {
            Tab::Fixtures => view! { <FixtureView fixtures=fixtures chans=chans.clone() /> }.into_any(),
            Tab::Dmx => view! { <DmxView chans=chans.clone() /> }.into_any(),
        }}
    }
}

/// Faders grouped per patched fixture, labelled with the channel names.
#[component]
fn FixtureView(fixtures: RwSignal<Vec<Fixture>>, chans: Vec<RwSignal<u8>>) -> impl IntoView {
    view! {
        <main class="fixtures">
            {move || {
                fixtures
                    .get()
                    .into_iter()
                    .map(|Fixture { name, model, address, channels }| {
                        let first = usize::from(address) - 1;
                        let faders = channels
                            .into_iter()
                            .enumerate()
                            .filter_map(|(i, label)| {
                                let ch = first + i;
                                chans.get(ch).map(|&value| view! { <Fader ch={ch as u16} value=value label=label /> })
                            })
                            .collect_view();
                        view! {
                            <section class="fixture">
                                <h2>{name} <small>{format!("{model} · {address}")}</small></h2>
                                <div class="faders">{faders}</div>
                            </section>
                        }
                    })
                    .collect_view()
            }}
        </main>
    }
}

/// All 512 channels, labelled with their DMX address.
#[component]
fn DmxView(chans: Vec<RwSignal<u8>>) -> impl IntoView {
    view! {
        <main class="desk">
            {chans
                .into_iter()
                .enumerate()
                .map(|(ch, value)| view! { <Fader ch={ch as u16} value=value label={(ch + 1).to_string()} /> })
                .collect_view()}
        </main>
    }
}

#[component]
fn Fader(ch: u16, value: RwSignal<u8>, label: String) -> impl IntoView {
    let set = move |v: u8| {
        value.set(v);
        send(&ClientMsg::Set { ch, v });
    };
    view! {
        <div class="fader">
            <div class="track">
                // scale marks every 25 %, behind the native input
                <div class="ticks" aria-hidden="true">
                    {[0, 25, 50, 75, 100]
                        .into_iter()
                        .map(|p| view! { <span class="tick" style:bottom=format!("{p}%")></span> })
                        .collect_view()}
                </div>
                <input
                    type="range"
                    min="0"
                    max="255"
                    aria-label=label.clone()
                    prop:value=move || value.get().to_string()
                    on:input=move |ev| set(event_target_value(&ev).parse().unwrap_or(0))
                />
            </div>
            <input
                class="val"
                type="number"
                min="0"
                max="255"
                inputmode="numeric"
                aria-label=format!("{label}: value")
                prop:value=move || value.get().to_string()
                // select on focus so typing replaces the value
                on:focus={|ev| event_target::<HtmlInputElement>(&ev).select()}
                // applied on Enter or leaving the field
                on:change={move |ev| match event_target_value(&ev).trim().parse::<i64>() {
                    Ok(n) => set(n.clamp(0, 255) as u8),
                    // not a number: show the current value again
                    Err(_) => value.set(value.get_untracked()),
                }}
            />
            <button
                class="kill"
                // braces: a bare `>` would end the tag inside view!
                class:live={move || value.get() > 0}
                title="Kill (to 0)"
                aria-label=format!("{label}: kill")
                on:click=move |_| set(0)
            >
                "✕"
            </button>
            <span class="ch" title={format!("DMX {}", ch + 1)}>{label}</span>
        </div>
    }
}
