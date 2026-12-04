use std::cell::RefCell;
use std::collections::BTreeSet;

use discopult_protocol::{ClientMsg, Fixture, Function, Levels, ServerMsg, UNIVERSE};
use leptos::callback::{Callable, Callback};
use leptos::ev::MouseEvent;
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

fn confirm(question: &str) -> bool {
    web_sys::window().and_then(|w| w.confirm_with_message(question).ok()).unwrap_or(false)
}

/// Everything the server tells us; one signal per channel so a change re-renders only that fader.
#[derive(Clone)]
struct Store {
    chans: Vec<RwSignal<u8>>,
    fixtures: RwSignal<Vec<Fixture>>,
    functions: RwSignal<Vec<Function>>,
    levels: RwSignal<Levels>,
    /// What the server sends out (faders + playing functions), for the output bars.
    output: RwSignal<Vec<u8>>,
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
            Ok(ServerMsg::Full { values, output, fixtures, functions, levels }) => {
                set_all(values);
                store.output.set(output);
                store.fixtures.set(fixtures);
                store.functions.set(functions);
                store.levels.set(levels);
            }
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

/// A function being made or changed, live on the faders. While nothing is edited (`None`) the faders just
/// play and fixtures can't be selected.
#[derive(Clone)]
struct Edit {
    /// The stored function being changed; `None` while it is new.
    original: Option<String>,
    /// Name to save under; fixed for an existing function.
    name: String,
    draft: Draft,
}

/// The type-specific part of an edit, one variant per function type.
#[derive(Clone)]
enum Draft {
    /// The fixtures whose faders go into the scene.
    Scene { fixtures: BTreeSet<String> },
}

impl Draft {
    fn kind(&self) -> &'static str {
        match self {
            Draft::Scene { .. } => "Scene",
        }
    }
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
}

#[component]
fn App() -> impl IntoView {
    let store = Store {
        chans: (0..UNIVERSE).map(|_| RwSignal::new(0)).collect(),
        fixtures: RwSignal::new(Vec::new()),
        functions: RwSignal::new(Vec::new()),
        levels: RwSignal::new(Levels::new()),
        output: RwSignal::new(vec![0; UNIVERSE]),
    };
    let online = RwSignal::new(false);
    let mode = RwSignal::new(Mode::Program);
    let programmer = RwSignal::new(Programmer::Fixtures);
    let edit = RwSignal::new(None::<Edit>);
    connect(store.clone(), online);

    let output = store.output;

    let mode_button = move |m: Mode, label: &'static str| {
        view! {
            <button class:active=move || mode.get() == m on:click=move |_| mode.set(m)>
                {label}
            </button>
        }
    };
    // "⋯" menu: a native <details>, closed by a click outside it or by choosing an entry
    let menu = NodeRef::<leptos::html::Details>::new();
    let close_menu = move || {
        if let Some(menu) = menu.get_untracked() {
            menu.set_open(false);
        }
    };
    let outside_click = window_event_listener(leptos::ev::click, move |e| {
        let inside = menu.get_untracked().is_some_and(|menu| {
            e.target().and_then(|t| t.dyn_into::<web_sys::Node>().ok()).is_some_and(|n| menu.contains(Some(&n)))
        });
        if !inside {
            close_menu();
        }
    });
    std::mem::forget(outside_click); // the app lives as long as the page
    let toggle_dmx = move |_: MouseEvent| {
        programmer.update(|p| *p = if *p == Programmer::Dmx { Programmer::Fixtures } else { Programmer::Dmx });
        close_menu();
    };

    view! {
        <header>
            <h1>"discopult"</h1>
            <nav>{mode_button(Mode::Program, "Program")} {mode_button(Mode::Show, "Show")}</nav>
            <span class="spacer"></span>
            <button class="btn" title="All faders to 0" on:click=move |_| send(&ClientMsg::Clear)>
                "Clear"
            </button>
            <span class="status" class:online=move || online.get()>
                {move || if online.get() { "online" } else { "offline – reload to reconnect" }}
            </span>
            <details class="menu" node_ref=menu>
                <summary title="More">"⋯"</summary>
                <div class="menu-items">
                    <button class="btn" on:click=toggle_dmx>
                        {move || if programmer.get() == Programmer::Dmx { "Fixture view" } else { "DMX view" }}
                    </button>
                </div>
            </details>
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
                                        view! { <FixtureView store=store.clone() edit=edit output=output /> }
                                            .into_any()
                                    }
                                    Programmer::Dmx => {
                                        view! { <DmxView chans=store.chans.clone() output=output /> }.into_any()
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
                view! {
                    <main class="show">
                        <p class="hint">"The virtual console will live here."</p>
                    </main>
                }
                    .into_any()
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

/// Faders grouped per patched fixture; while a scene is edited, tapping a fixture's name adds it or takes it out.
#[component]
fn FixtureView(store: Store, edit: RwSignal<Option<Edit>>, output: RwSignal<Vec<u8>>) -> impl IntoView {
    let selecting = Memo::new(move |_| edit.with(|e| matches!(e, Some(Edit { draft: Draft::Scene { .. }, .. }))));
    let Store { chans, fixtures, .. } = store;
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
                                chans.get(ch).map(|&value| {
                                    let set = channel(ch, value);
                                    let name = name.clone();
                                    // editing a scene: moving a fader puts its fixture in the scene (tap the name to take it out)
                                    let on_change = Callback::new(move |v| {
                                        set.run(v);
                                        let missing = edit.with_untracked(|e| {
                                            matches!(e, Some(Edit { draft: Draft::Scene { fixtures }, .. }) if !fixtures.contains(&name))
                                        });
                                        if missing {
                                            edit.update(|e| {
                                                if let Some(Edit { draft: Draft::Scene { fixtures }, .. }) = e {
                                                    fixtures.insert(name.clone());
                                                }
                                            });
                                        }
                                    });
                                    view! {
                                        <Fader
                                            value=value
                                            on_change=on_change
                                            label=label
                                            title=format!("DMX {}", ch + 1)
                                            output=output_of(output, ch)
                                        />
                                    }
                                })
                            })
                            .collect_view();
                        // view! builds children before attributes, so every closure is made up front
                        let is_selected = {
                            let name = name.clone();
                            move || {
                                edit.with(|e| {
                                    matches!(e, Some(Edit { draft: Draft::Scene { fixtures }, .. }) if fixtures.contains(&name))
                                })
                            }
                        };
                        let pressed = {
                            let is_selected = is_selected.clone();
                            move || is_selected().to_string()
                        };
                        let toggle = {
                            let name = name.clone();
                            move |_: MouseEvent| {
                                edit.update(|e| {
                                    if let Some(Edit { draft: Draft::Scene { fixtures }, .. }) = e
                                        && !fixtures.remove(&name)
                                    {
                                        fixtures.insert(name.clone());
                                    }
                                })
                            }
                        };
                        view! {
                            <section class="fixture" class:selected=is_selected>
                                <button
                                    class="fixture-head"
                                    title=move || if selecting.get() { "In the scene" } else { "" }
                                    disabled=move || !selecting.get()
                                    aria-pressed=pressed
                                    on:click=toggle
                                >
                                    {name}
                                    <small>{format!("{model} · {address}")}</small>
                                </button>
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

/// Per-device setting: is the function bar folded?
const BAR_HIDDEN: &str = "discopult.functionBarHidden";

/// A per-device on/off setting. Storage can be missing or blocked (private window); then it isn't remembered.
fn load_flag(key: &str) -> bool {
    web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .and_then(|s| s.get_item(key).ok().flatten())
        .is_some_and(|v| v == "1")
}

fn save_flag(key: &str, on: bool) {
    if let Some(s) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
        let _ = s.set_item(key, if on { "1" } else { "0" });
    }
}

/// The functions under the faders, like a desk's playback faders: play any of them, "+" makes a new one, ✎ changes
/// one (one edit at a time; the editor then takes the bar's place). Folds into its head line, which still says how
/// many play; remembered per device.
#[component]
fn FunctionBar(store: Store, edit: RwSignal<Option<Edit>>) -> impl IntoView {
    let Store { fixtures, functions, levels, .. } = store;
    let editing = Memo::new(move |_| edit.with(Option::is_some));
    let hidden = RwSignal::new(load_flag(BAR_HIDDEN));
    let toggle = move |_: MouseEvent| {
        let h = !hidden.get_untracked();
        hidden.set(h);
        save_flag(BAR_HIDDEN, h);
    };
    // shortcut: scenes are the only type, so "+" starts one; with more types, "+" opens a menu to pick the type
    let add = move |_: MouseEvent| {
        send(&ClientMsg::EditStart { function: None });
        edit.set(Some(Edit { original: None, name: String::new(), draft: Draft::Scene { fixtures: BTreeSet::new() } }));
    };
    let summary = move || {
        let (total, playing) = functions.with(|f| {
            let playing = levels.with(|l| f.iter().filter(|f| l.get(f.name()).is_some_and(|&v| v > 0)).count());
            (f.len(), playing)
        });
        match (total, playing) {
            (0, _) => String::new(),
            (n, 0) => format!("{n} functions"),
            (n, p) => format!("{n} functions · {p} playing"),
        }
    };

    view! {
        <section class="function-bar" aria-label="Functions">
            <div class="function-bar-head">
                <button class="link bar-toggle" aria-expanded=move || (!hidden.get()).to_string() on:click=toggle>
                    {move || if hidden.get() { "▸ Functions" } else { "▾ Functions" }}
                </button>
                <span class="bar-summary">{summary}</span>
                <button
                    class="btn"
                    title="New function"
                    aria-label="New function"
                    disabled=move || editing.get()
                    on:click=add
                >
                    "+"
                </button>
            </div>
            // the strips always give the bar its height, so nothing jumps and nothing scrolls whatever the font;
            // while editing they stay in place invisibly and the editor lies on top (also when the bar is folded)
            {move || {
                (editing.get() || !hidden.get())
                    .then(|| {
                        view! {
                            <div class="function-bar-body" class:editing=move || editing.get()>
                                <div class="function-strips" aria-hidden=move || editing.get().to_string()>
                                    {move || {
                                        functions
                                            .get()
                                            .into_iter()
                                            .map(|function| {
                                                view! { <FunctionStrip function=function levels=levels edit=edit /> }
                                            })
                                            .collect_view()
                                    }}
                                    {move || {
                                        functions
                                            .with(Vec::is_empty)
                                            .then(|| view! { <p class="hint">"No functions yet: \"+\" makes one."</p> })
                                    }}
                                </div>
                                {move || {
                                    editing.get().then(|| view! { <Editor edit=edit fixtures=fixtures functions=functions /> })
                                }}
                            </div>
                        }
                    })
            }}
        </section>
    }
}

/// The function being made or changed: name (only while new), its fixtures, cancel and save.
/// Both end the edit and the server puts the faders back to before it started.
#[component]
fn Editor(edit: RwSignal<Option<Edit>>, fixtures: RwSignal<Vec<Fixture>>, functions: RwSignal<Vec<Function>>) -> impl IntoView {
    // fixed for the editor's life: it is rebuilt for every new edit
    let (original, kind) = edit.with_untracked(|e| {
        let e = e.as_ref().expect("editor only shows while editing");
        (e.original.clone(), e.draft.kind())
    });
    let name = move || edit.with(|e| e.as_ref().map(|e| e.name.clone()).unwrap_or_default());
    let set_name = move |n: String| {
        edit.update(|e| {
            if let Some(e) = e {
                e.name = n;
            }
        })
    };
    let set_fixtures = move |all: bool| {
        let names = if all { fixtures.with_untracked(|f| f.iter().map(|f| f.name.clone()).collect()) } else { BTreeSet::new() };
        edit.update(|e| match e {
            Some(Edit { draft: Draft::Scene { fixtures }, .. }) => *fixtures = names,
            None => {}
        })
    };
    let count = move || {
        edit.with(|e| match e {
            Some(Edit { draft: Draft::Scene { fixtures }, .. }) => fixtures.len(),
            None => 0,
        })
    };
    let valid = move || !name().trim().is_empty() && count() > 0;

    let save = {
        let original = original.clone();
        move |_: MouseEvent| {
            let Some(Edit { name, draft, .. }) = edit.get_untracked() else { return };
            let name = name.trim().to_owned();
            let taken = functions.with_untracked(|f| f.iter().any(|x| x.name() == name));
            if original.is_none() && taken && !confirm(&format!("Overwrite '{name}'?")) {
                return;
            }
            match draft {
                Draft::Scene { fixtures } => {
                    send(&ClientMsg::SceneRecord { name, fixtures: fixtures.into_iter().collect() })
                }
            }
            send(&ClientMsg::EditEnd); // after the record: one socket keeps the order
            edit.set(None);
        }
    };
    let cancel = move |_: MouseEvent| {
        send(&ClientMsg::EditEnd);
        edit.set(None);
    };

    // the fixtures in the scene, in patch order
    let included = move || {
        edit.with(|e| match e {
            Some(Edit { draft: Draft::Scene { fixtures: chosen }, .. }) => {
                fixtures.with(|f| f.iter().filter(|f| chosen.contains(&f.name)).map(|f| f.name.clone()).collect())
            }
            _ => Vec::new(),
        })
    };
    let remove = move |name: String| {
        edit.update(|e| {
            if let Some(Edit { draft: Draft::Scene { fixtures }, .. }) = e {
                fixtures.remove(&name);
            }
        })
    };

    let fixed_name = original.is_some();
    view! {
        // left: what it is, its name, cancel/save; right, after a separator: the fixtures in the scene
        <div class="editor">
            <div class="editor-meta">
                <div class="editor-title">
                    <h2>{format!("{} {}", if original.is_some() { "Edit" } else { "New" }, kind.to_lowercase())}</h2>
                </div>
                <label class="field">
                    <span>"Name"</span>
                    <input
                        type="text"
                        prop:value=name
                        disabled=fixed_name
                        on:input=move |ev| set_name(event_target_value(&ev))
                    />
                </label>
                <div class="editor-actions">
                    <button class="btn" on:click=cancel>"Cancel"</button>
                    <button class="btn primary" disabled=move || !valid() on:click=save>"Save"</button>
                </div>
            </div>
            <div class="editor-body">
                <div class="side-head">
                    <h3>"Fixtures in this scene"</h3>
                    <span class="count">{move || included().len()}</span>
                    <span class="spacer"></span>
                    <button class="link" on:click=move |_| set_fixtures(true)>"All"</button>
                    <button class="link" on:click=move |_| set_fixtures(false)>"None"</button>
                </div>
                <div class="chips">
                    {move || {
                        included()
                            .into_iter()
                            .map(|name| {
                                let label = format!("Take {name} out");
                                let n = name.clone();
                                view! {
                                    <span class="chip">
                                        {name}
                                        <button
                                            class="link danger"
                                            title="Take out"
                                            aria-label=label
                                            on:click=move |_| remove(n.clone())
                                        >
                                            "✕"
                                        </button>
                                    </span>
                                }
                            })
                            .collect_view()
                    }}
                </div>
                <p class="hint">
                    {move || {
                        if included().is_empty() {
                            "No fixtures yet: move a fader or tap a fixture name above."
                        } else {
                            "Move a fader or tap a fixture name above to add one."
                        }
                    }}
                </p>
            </div>
        </div>
    }
}

/// One function in the bar, the same for every type: type tag, name, edit and delete on top, then the same
/// vertical fader as the channels. Edit and delete wait while anything is being edited.
#[component]
fn FunctionStrip(function: Function, levels: RwSignal<Levels>, edit: RwSignal<Option<Edit>>) -> impl IntoView {
    let name = function.name().to_owned();
    let kind = function.kind();
    let draft = match &function {
        Function::Scene { values, .. } => Draft::Scene { fixtures: values.keys().cloned().collect() },
    };
    let details = match &draft {
        Draft::Scene { fixtures } => format!("Fixtures: {}", fixtures.iter().cloned().collect::<Vec<_>>().join(", ")),
    };
    // Memo is Copy: view! builds children before attributes, so a plain closure would be moved too early
    let busy = Memo::new(move |_| edit.with(Option::is_some));
    let is_editing = {
        let name = name.clone();
        Memo::new(move |_| edit.with(|e| e.as_ref().is_some_and(|e| e.original.as_deref() == Some(name.as_str()))))
    };
    // its values onto the faders (live) and into the editor
    let start_edit = {
        let name = name.clone();
        move |_: MouseEvent| {
            send(&ClientMsg::EditStart { function: Some(name.clone()) });
            edit.set(Some(Edit { original: Some(name.clone()), name: name.clone(), draft: draft.clone() }));
        }
    };
    let level = {
        let name = name.clone();
        Signal::derive(move || levels.with(|l| l.get(&name).copied().unwrap_or(0)))
    };
    let on_change = {
        let name = name.clone();
        Callback::new(move |v: u8| {
            levels.update(|l| {
                l.insert(name.clone(), v);
            });
            send(&ClientMsg::FunctionLevel { name: name.clone(), level: v });
        })
    };
    let delete = {
        let name = name.clone();
        move |_: MouseEvent| {
            if confirm(&format!("Delete {} '{name}'?", kind.to_lowercase())) {
                send(&ClientMsg::FunctionDelete { name: name.clone() });
            }
        }
    };

    view! {
        <div class="function-strip" class:editing=move || is_editing.get() title=details>
            <span class="kind">{kind}</span>
            <span class="function-name">{name.clone()}</span>
            <div class="strip-actions">
                <button
                    class="link"
                    title="Edit"
                    disabled=move || busy.get()
                    aria-label=format!("Edit {name}")
                    on:click=start_edit
                >
                    "✎"
                </button>
                <button
                    class="link danger"
                    title="Delete"
                    disabled=move || busy.get()
                    aria-label=format!("Delete {name}")
                    on:click=delete
                >
                    "🗑"
                </button>
            </div>
            // label = name for the accessible names; the strip shows the name on top instead of under the fader
            <Fader value=level on_change=on_change label=name.clone() title=details.clone() />
        </div>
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
) -> impl IntoView {
    let set = move |v: u8| on_change.run(v);
    view! {
        <div class="fader" class:h=horizontal>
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
