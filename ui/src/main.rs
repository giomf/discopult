mod functions;
mod show;

use std::cell::RefCell;

use discopult_protocol::{ChannelKind, ClientMsg, Fixture, Function, Levels, Panel, ServerMsg, UNIVERSE};
use leptos::callback::{Callable, Callback};
use leptos::ev::MouseEvent;
use leptos::prelude::*;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{File, HtmlInputElement, MessageEvent, RequestInit, Response, WebSocket};

use crate::functions::{Edit, FunctionBar, FunctionsView};
use crate::show::Show;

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

fn confirm(question: &str) -> bool {
    web_sys::window().and_then(|w| w.confirm_with_message(question).ok()).unwrap_or(false)
}

/// The text typed, trimmed; None if cancelled or left empty.
fn prompt(question: &str, default: &str) -> Option<String> {
    let text = web_sys::window()?.prompt_with_message_and_default(question, default).ok()??;
    Some(text.trim().to_owned()).filter(|t| !t.is_empty())
}

fn alert(message: &str) {
    if let Some(w) = web_sys::window() {
        let _ = w.alert_with_message(message);
    }
}

/// Upload a project file. Err: why the server refused it. On success every desk gets the new project over the socket.
async fn upload_project(file: &File) -> Result<(), String> {
    let failed = |e: JsValue| format!("The server can't be reached: {e:?}");
    let init = RequestInit::new();
    init.set_method("PUT");
    init.set_body(file);
    let request = web_sys::window().expect("window").fetch_with_str_and_init("/project", &init);
    let response: Response = JsFuture::from(request).await.map_err(failed)?.unchecked_into();
    if response.ok() {
        return Ok(());
    }
    let reason = JsFuture::from(response.text().map_err(failed)?).await.map_err(failed)?;
    Err(reason.as_string().unwrap_or_default())
}

/// The app's and the project's name, which open the project menu.
/// New: start over with the same patch. Export: download the project file. Import: replace the project with such a file.
#[component]
fn ProjectMenu(name: RwSignal<String>, panel: RwSignal<Panel>) -> impl IntoView {
    let new_project = move |_| {
        // the patch stays: it can't be made in the UI, and without it there is nothing to control
        let question = "Name of the new project:\n\nIt replaces the current one: all functions and the show are deleted, \
                        and lost unless you exported them. The faders reset. The patched fixtures stay.";
        if let Some(name) = prompt(question, "") {
            send(&ClientMsg::ProjectName { name });
            send(&ClientMsg::FunctionsClear);
            send(&ClientMsg::Clear);
            panel.set(Panel::new()); // the server doesn't echo it to the sender
            send(&ClientMsg::PanelSet { panel: Panel::new() });
        }
    };
    let rename = move |_| {
        if let Some(name) = prompt("Project name:", &name.get_untracked()) {
            send(&ClientMsg::ProjectName { name });
        }
    };
    let menu = NodeRef::<leptos::html::Div>::new();
    let close = move |_| {
        if let Some(menu) = menu.get_untracked() {
            let _ = menu.hide_popover();
        }
    };
    let picker = NodeRef::<leptos::html::Input>::new();
    let picked = move |_| {
        let Some(input) = picker.get_untracked() else { return };
        let Some(file) = input.files().and_then(|f| f.get(0)) else { return };
        input.set_value(""); // so picking the same file again counts as a change
        let question = format!(
            "Replace the current project with \"{}\"?\n\nThe current one is lost unless you exported it. \
             Playing functions stop and the faders reset.",
            file.name()
        );
        if confirm(&question) {
            leptos::task::spawn_local(async move {
                if let Err(e) = upload_project(&file).await {
                    alert(&format!("Import failed.\n\n{e}"));
                }
            });
        }
    };
    view! {
        <div>
            <h1>
                <button class="app-name" popovertarget="project-menu" title="Project: new, rename, import, export">
                    "discopult"
                    <span class="project-name">{move || name.get()}</span>
                    <span aria-hidden="true">"▾"</span>
                </button>
            </h1>
            // a native popover: a tap outside or Esc closes it; so does choosing something
            <div id="project-menu" class="menu" popover="auto" node_ref=menu on:click=close>
                <button on:click=new_project>"New project…"</button>
                <button on:click=rename>"Rename project…"</button>
                <button on:click=move |_| {
                    if let Some(input) = picker.get_untracked() {
                        input.click();
                    }
                }>"Import project…"</button>
                <a href="/project" download=move || format!("{}.toml", name.get())>"Export project"</a>
            </div>
            // outside the menu, whose clicks close it; no `accept`: iPads may grey out .toml files with it, and the
            // server checks the content anyway
            <input type="file" hidden node_ref=picker on:change=picked />
        </div>
    }
}

/// Everything the server tells us; one signal per channel so a change re-renders only that fader.
#[derive(Clone)]
struct Store {
    /// The project's name.
    name: RwSignal<String>,
    chans: Vec<RwSignal<u8>>,
    fixtures: RwSignal<Vec<Fixture>>,
    functions: RwSignal<Vec<Function>>,
    levels: RwSignal<Levels>,
    /// What the server sends out (faders + playing functions), for the output bars.
    output: RwSignal<Vec<u8>>,
    /// Grand master 0-255 and blackout, shared by all desks.
    master: RwSignal<u8>,
    blackout: RwSignal<bool>,
    /// The Show panel.
    panel: RwSignal<Panel>,
}

// shortcut: no auto-reconnect, the status shows "offline" and the user reloads; add backoff reconnect later
fn connect(store: Store, online: RwSignal<bool>) {
    let loc = web_sys::window().expect("window").location();
    let scheme = if loc.protocol().is_ok_and(|p| p == "https:") { "wss" } else { "ws" };
    let url = format!("{scheme}://{}/ws", loc.host().expect("location host"));
    let ws = WebSocket::new(&url).expect("valid WebSocket URL");

    let on_message = Closure::<dyn FnMut(MessageEvent)>::new(move |e: MessageEvent| {
        let Some(text) = e.data().as_string() else { return };
        let set_all = |values: Vec<u8>| {
            for (sig, v) in store.chans.iter().zip(values) {
                sig.set(v);
            }
        };
        match serde_json::from_str(&text) {
            Ok(ServerMsg::Full { name, values, output, fixtures, functions, levels, master, blackout, panel }) => {
                store.name.set(name);
                set_all(values);
                store.output.set(output);
                store.fixtures.set(fixtures);
                store.functions.set(functions);
                store.levels.set(levels);
                store.master.set(master);
                store.blackout.set(blackout);
                store.panel.set(panel);
            }
            Ok(ServerMsg::Master { level }) => store.master.set(level),
            Ok(ServerMsg::Blackout { on }) => store.blackout.set(on),
            Ok(ServerMsg::Panel { panel }) => store.panel.set(panel),
            Ok(ServerMsg::ProjectName { name }) => store.name.set(name),
            Ok(ServerMsg::Ch { ch, v }) => {
                if let Some(sig) = store.chans.get(usize::from(ch)) {
                    sig.set(v);
                }
            }
            Ok(ServerMsg::Values { values }) => set_all(values),
            Ok(ServerMsg::Output { values }) => store.output.set(values),
            Ok(ServerMsg::Functions { functions, levels }) => {
                store.functions.set(functions);
                store.levels.set(levels);
            }
            Ok(ServerMsg::Level { name, level }) => store.levels.update(|l| {
                l.insert(name, level);
            }),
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

/// Program: build looks and functions. Show: play them (virtual console, later).
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Program,
    Show,
}

/// What the left side of Program mode shows.
#[derive(Clone, Copy, PartialEq)]
enum Programmer {
    Fixtures,
    Dmx,
    /// All functions and the editor.
    Functions,
}

#[component]
fn App() -> impl IntoView {
    let store = Store {
        name: RwSignal::new(String::new()),
        chans: (0..UNIVERSE).map(|_| RwSignal::new(0)).collect(),
        fixtures: RwSignal::new(Vec::new()),
        functions: RwSignal::new(Vec::new()),
        levels: RwSignal::new(Levels::new()),
        output: RwSignal::new(vec![0; UNIVERSE]),
        master: RwSignal::new(255),
        blackout: RwSignal::new(false),
        panel: RwSignal::new(Panel::new()),
    };
    let online = RwSignal::new(false);
    let mode = RwSignal::new(Mode::Program);
    let programmer = RwSignal::new(Programmer::Fixtures);
    let edit = RwSignal::new(None::<Edit>);
    // Show mode: is the panel being edited (its toggle sits in the header)
    let panel_editing = RwSignal::new(false);
    connect(store.clone(), online);
    // starting an edit anywhere (the bar's "+" or ✎) opens the editor; switching views while editing is still fine
    let editing = Memo::new(move |_| edit.with(Option::is_some));
    Effect::new(move |_| {
        if editing.get() {
            mode.set(Mode::Program);
            programmer.set(Programmer::Functions);
        }
    });

    let output = store.output;
    let (master, blackout, panel) = (store.master, store.blackout, store.panel);

    let mode_button = move |m: Mode, label: &'static str| {
        view! {
            <button class:active=move || mode.get() == m on:click=move |_| mode.set(m)>
                {label}
            </button>
        }
    };
    // the page connects at once; only a connection that is still missing after a moment counts as offline
    let grace_over = RwSignal::new(false);
    set_timeout(move || grace_over.set(true), std::time::Duration::from_millis(1500));
    let reload = move |_: MouseEvent| {
        if let Some(w) = web_sys::window() {
            let _ = w.location().reload();
        }
    };
    let view_button = move |p: Programmer, label: &'static str| {
        view! {
            <button class:active=move || programmer.get() == p on:click=move |_| programmer.set(p)>
                {label}
            </button>
        }
    };

    view! {
        {move || {
            (grace_over.get() && !online.get())
                .then(|| {
                    view! {
                        <div class="offline" role="alert">
                            "Offline: changes aren't reaching the lights."
                            <button class="btn" on:click=reload>"Reload"</button>
                        </div>
                    }
                })
        }}
        <header>
            <span
                class="status-dot"
                class:online=move || online.get()
                title=move || if online.get() { "Connected" } else { "Offline" }
            ></span>
            <ProjectMenu name=store.name panel=panel />
            <nav aria-label="Mode">{mode_button(Mode::Program, "Program")} {mode_button(Mode::Show, "Show")}</nav>
            // the current mode's own tools; everything else in the header is the same in every mode
            <div class="mode-tools">
                {move || match mode.get() {
                    Mode::Program => {
                        view! {
                            <nav aria-label="View">
                                {view_button(Programmer::Fixtures, "Fixtures")}
                                {view_button(Programmer::Functions, "Functions")} {view_button(Programmer::Dmx, "DMX")}
                            </nav>
                            <button
                                class="btn"
                                title="All faders to 0; playing functions go on"
                                on:click=move |_| send(&ClientMsg::Clear)
                            >
                                "Clear faders"
                            </button>
                        }
                            .into_any()
                    }
                    Mode::Show => {
                        view! {
                            <button
                                class="btn"
                                class:primary=move || panel_editing.get()
                                on:click=move |_| panel_editing.update(|e| *e = !*e)
                            >
                                {move || if panel_editing.get() { "Done" } else { "Edit show" }}
                            </button>
                        }
                            .into_any()
                    }
                }}
            </div>
            <span class="spacer"></span>
            // the whole output, in every mode
            <div class="output-controls">
                <div class="master">
                    "Master"
                    <Fader
                        value=master
                        on_change=Callback::new(move |v| {
                            master.set(v);
                            send(&ClientMsg::Master { level: v });
                        })
                        label="Master".to_string()
                        title="Grand master: scales the whole output"
                        horizontal=true
                    />
                </div>
                <button
                    class="btn blackout"
                    class:active=move || blackout.get()
                    title="Output dark; press again for the same look"
                    aria-pressed=move || blackout.get().to_string()
                    on:click=move |_| {
                        let on = !blackout.get_untracked();
                        blackout.set(on);
                        send(&ClientMsg::Blackout { on });
                    }
                >
                    "Blackout"
                </button>
            </div>
        </header>
        {move || match mode.get() {
            Mode::Program => {
                let store = store.clone();
                view! {
                    <div class="program">
                        <div class="programmer">
                            {
                                let store = store.clone();
                                move || match programmer.get() {
                                    Programmer::Fixtures => {
                                        view! { <FixtureView store=store.clone() output=output /> }.into_any()
                                    }
                                    Programmer::Dmx => {
                                        view! { <DmxView chans=store.chans.clone() output=output /> }.into_any()
                                    }
                                    Programmer::Functions => {
                                        view! { <FunctionsView store=store.clone() edit=edit /> }.into_any()
                                    }
                                }
                            }
                            <FunctionBar store=store edit=edit />
                        </div>
                    </div>
                }
                    .into_any()
            }
            Mode::Show => {
                view! { <Show store=store.clone() editing=panel_editing /> }.into_any()
            }
        }}
    }
}

/// Fader callback for DMX channel `ch` (0-based).
fn channel(ch: usize, value: RwSignal<u8>) -> Callback<u8> {
    Callback::new(move |v| {
        value.set(v);
        send(&ClientMsg::Set { ch: ch as u16, v });
    })
}

fn output_of(output: RwSignal<Vec<u8>>, ch: usize) -> Signal<u8> {
    Signal::derive(move || output.with(|o| o.get(ch).copied().unwrap_or(0)))
}

/// Faders grouped per patched fixture: the desk.
#[component]
fn FixtureView(store: Store, output: RwSignal<Vec<u8>>) -> impl IntoView {
    let Store { chans, fixtures, .. } = store;
    view! {
        <main class="fixtures">
            {move || {
                fixtures
                    .get()
                    .into_iter()
                    .map(|fixture| view! { <FixtureGroup fixture=fixture chans=chans.clone() output=output /> })
                    .collect_view()
            }}
        </main>
    }
}

/// One fixture's faders under its name, tinted per colour channel.
#[component]
fn FixtureGroup(fixture: Fixture, chans: Vec<RwSignal<u8>>, output: RwSignal<Vec<u8>>) -> impl IntoView {
    let Fixture { name, model, address, channels } = fixture;
    let first = usize::from(address) - 1;
    let faders = channels
        .into_iter()
        .enumerate()
        .filter_map(|(i, channel_def)| {
            let ch = first + i;
            let tint = match &channel_def.kind {
                ChannelKind::Color { color } => Some(color.clone()),
                _ => None,
            };
            chans.get(ch).map(|&value| {
                view! {
                    <Fader
                        value=value
                        on_change=channel(ch, value)
                        label=channel_def.name
                        title=format!("DMX {}", ch + 1)
                        output=output_of(output, ch)
                        tint=tint
                    />
                }
            })
        })
        .collect_view();
    view! {
        <section class="fixture">
            <div class="fixture-head">
                {name}
                <small>{format!("{model} · {address}")}</small>
            </div>
            <div class="faders">{faders}</div>
        </section>
    }
}

/// All 512 channels, labelled with their DMX address.
#[component]
fn DmxView(chans: Vec<RwSignal<u8>>, output: RwSignal<Vec<u8>>) -> impl IntoView {
    view! {
        <main class="desk">
            {chans
                .into_iter()
                .enumerate()
                .map(|(ch, value)| {
                    view! {
                        <Fader
                            value=value
                            on_change=channel(ch, value)
                            label=(ch + 1).to_string()
                            title=format!("DMX {}", ch + 1)
                            output=output_of(output, ch)
                        />
                    }
                })
                .collect_view()}
        </main>
    }
}

#[component]
fn Fader(
    #[prop(into)] value: Signal<u8>,
    on_change: Callback<u8>,
    label: String,
    #[prop(into)] title: String,
    /// What actually goes out, drawn as a bar next to the groove.
    #[prop(optional, into)]
    output: Option<Signal<u8>>,
    /// Lying fader with value and kill on the right, for lists; no visible label.
    #[prop(optional)]
    horizontal: bool,
    /// The light a colour channel gives, "#rrggbb": cap stripe and label in that colour.
    #[prop(default = None)]
    tint: Option<String>,
) -> impl IntoView {
    let set = move |v: u8| on_change.run(v);
    let style = tint.as_ref().map(|c| format!("--tint: {c}"));
    view! {
        <div class="fader" class:h=horizontal class:tinted=tint.is_some() style=style>
            <div class="track">
                // scale marks every 25 % and the output bar, behind the native input;
                // positions go through CSS variables so the stylesheet decides the direction
                <div class="ticks" aria-hidden="true">
                    {[0, 25, 50, 75, 100]
                        .into_iter()
                        .map(|p| view! { <span class="tick" style=format!("--p: {p}%")></span> })
                        .collect_view()}
                    {output.map(|out| {
                        view! {
                            <span
                                class="out"
                                style=move || format!("--o: {:.1}%", f32::from(out.get()) * 100.0 / 255.0)
                            ></span>
                        }
                    })}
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
                    Err(_) => event_target::<HtmlInputElement>(&ev).set_value(&value.get_untracked().to_string()),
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
            <span class="ch" title=title>{label}</span>
        </div>
    }
}
