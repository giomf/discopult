use std::cell::RefCell;
use std::collections::BTreeSet;

use discopult_protocol::{ChannelKind, ClientMsg, Fixture, Function, Levels, ServerMsg, SoloButton, Step, UNIVERSE, Widget};
use leptos::callback::{Callable, Callback};
use leptos::ev::{MouseEvent, PointerEvent};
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

fn alert(message: &str) {
    if let Some(w) = web_sys::window() {
        let _ = w.alert_with_message(message);
    }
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
    /// Grand master 0-255 and blackout, shared by all desks.
    master: RwSignal<u8>,
    blackout: RwSignal<bool>,
    /// The Show panel.
    panel: RwSignal<Vec<Widget>>,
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
            Ok(ServerMsg::Full { values, output, fixtures, functions, levels, master, blackout, panel }) => {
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
            Ok(ServerMsg::Panel { widgets }) => store.panel.set(widgets),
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
    /// Name to save under; a different one renames an existing function.
    name: String,
    draft: Draft,
}

/// The type-specific part of an edit, one variant per function type.
#[derive(Clone)]
enum Draft {
    /// The fixtures whose faders go into the scene.
    Scene { fixtures: BTreeSet<String> },
    Chaser { steps: Vec<Step> },
}

impl Draft {
    /// Same labels as `Function::kind`.
    const KINDS: [&'static str; 2] = ["Scene", "Chaser"];

    /// An empty draft of a type from `KINDS`.
    fn new(kind: &str) -> Self {
        match kind {
            "Chaser" => Draft::Chaser { steps: Vec::new() },
            _ => Draft::Scene { fixtures: BTreeSet::new() },
        }
    }

    fn of(function: &Function) -> Self {
        match function {
            Function::Scene { values, .. } => Draft::Scene { fixtures: values.keys().cloned().collect() },
            Function::Chaser { steps, .. } => Draft::Chaser { steps: steps.clone() },
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            Draft::Scene { .. } => "Scene",
            Draft::Chaser { .. } => "Chaser",
        }
    }

    /// Ready to save: what the server would accept, given the scene names there are.
    fn valid(&self, scenes: &[String]) -> bool {
        match self {
            Draft::Scene { fixtures } => !fixtures.is_empty(),
            Draft::Chaser { steps } => {
                !steps.is_empty()
                    && steps.iter().all(|s| scenes.contains(&s.scene) && [s.fade_in, s.hold, s.fade_out].iter().all(|t| *t >= 0.0))
                    && steps.iter().map(|s| s.fade_in + s.hold).sum::<f64>() > 0.0
            }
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
        master: RwSignal::new(255),
        blackout: RwSignal::new(false),
        panel: RwSignal::new(Vec::new()),
    };
    let online = RwSignal::new(false);
    let mode = RwSignal::new(Mode::Program);
    let programmer = RwSignal::new(Programmer::Fixtures);
    let edit = RwSignal::new(None::<Edit>);
    // Show mode: is the panel being edited (its toggle sits in the header)
    let panel_editing = RwSignal::new(false);
    connect(store.clone(), online);

    let output = store.output;
    let (master, blackout) = (store.master, store.blackout);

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
            <h1>"discopult"</h1>
            <nav aria-label="Mode">{mode_button(Mode::Program, "Program")} {mode_button(Mode::Show, "Show")}</nav>
            // the current mode's own tools; everything else in the header is the same in every mode
            <div class="mode-tools">
                {move || match mode.get() {
                    Mode::Program => {
                        view! {
                            <nav aria-label="View">
                                {view_button(Programmer::Fixtures, "Fixtures")} {view_button(Programmer::Dmx, "DMX")}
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
                            .filter_map(|(i, channel_def)| {
                                let ch = first + i;
                                let tint = match &channel_def.kind {
                                    ChannelKind::Color { color } => Some(color.clone()),
                                    _ => None,
                                };
                                let label = channel_def.name;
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
                                            tint=tint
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
    // a new function starts as a scene; the editor lets you pick the type
    let add = move |_: MouseEvent| {
        send(&ClientMsg::EditStart { function: None });
        edit.set(Some(Edit { original: None, name: String::new(), draft: Draft::new("Scene") }));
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
                    class="btn delete"
                    title="Delete every function"
                    disabled=move || editing.get() || functions.with(Vec::is_empty)
                    on:click=move |_| {
                        if confirm("Delete all functions?") {
                            send(&ClientMsg::FunctionsClear);
                        }
                    }
                >
                    "Clear"
                </button>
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

/// The function being made or changed: type (only while new), name (renames an existing one), type-specific
/// controls, cancel and save.
/// Both end the edit and the server puts the faders back to before it started.
#[component]
fn Editor(edit: RwSignal<Option<Edit>>, fixtures: RwSignal<Vec<Fixture>>, functions: RwSignal<Vec<Function>>) -> impl IntoView {
    // fixed for the editor's life: it is rebuilt for every new edit
    let original = edit.with_untracked(|e| e.as_ref().expect("editor only shows while editing").original.clone());
    // Memo: the type-specific part is rebuilt only when the type changes
    let kind = Memo::new(move |_| edit.with(|e| e.as_ref().map_or("Scene", |e| e.draft.kind())));
    let scenes = Memo::new(move |_| {
        functions.with(|f| {
            f.iter().filter(|f| matches!(f, Function::Scene { .. })).map(|f| f.name().to_owned()).collect::<Vec<_>>()
        })
    });
    let name = move || edit.with(|e| e.as_ref().map(|e| e.name.clone()).unwrap_or_default());
    let set_name = move |n: String| {
        edit.update(|e| {
            if let Some(e) = e {
                e.name = n;
            }
        })
    };
    let set_kind = move |k: &'static str| {
        edit.update(|e| {
            if let Some(e) = e
                && e.draft.kind() != k
            {
                e.draft = Draft::new(k);
            }
        })
    };
    let valid = move || {
        !name().trim().is_empty() && scenes.with(|s| edit.with(|e| e.as_ref().is_some_and(|e| e.draft.valid(s))))
    };

    let save = {
        let original = original.clone();
        move |_: MouseEvent| {
            let Some(Edit { name, draft, .. }) = edit.get_untracked() else { return };
            let name = name.trim().to_owned();
            let renamed = original.as_ref().filter(|o| **o != name);
            let taken = functions.with_untracked(|f| f.iter().find(|x| x.name() == name).map(Function::kind));
            match taken {
                Some(k) if k != draft.kind() => return alert(&format!("'{name}' is already a {}.", k.to_lowercase())),
                Some(_) if renamed.is_some() => return alert(&format!("'{name}' already exists.")),
                Some(_) if original.is_none() && !confirm(&format!("Overwrite '{name}'?")) => return,
                _ => {}
            }
            // rename first, so chaser steps and panel widgets follow, then store the new content under the new name
            if let Some(old) = renamed {
                send(&ClientMsg::FunctionRename { from: old.clone(), to: name.clone() });
            }
            send(&match draft {
                Draft::Scene { fixtures } => ClientMsg::SceneRecord { name, fixtures: fixtures.into_iter().collect() },
                Draft::Chaser { steps } => ClientMsg::ChaserRecord { name, steps },
            });
            send(&ClientMsg::EditEnd); // after the record: one socket keeps the order
            edit.set(None);
        }
    };
    let cancel = move |_: MouseEvent| {
        send(&ClientMsg::EditEnd);
        edit.set(None);
    };

    view! {
        // left: the same for every type (what it is, its name, cancel/save), so switching type moves nothing there;
        // right, after a separator: what belongs to the type
        <div class="editor">
            <div class="editor-meta">
                <div class="editor-title">
                    {match original {
                        Some(_) => view! { <h2>{move || format!("Edit {}", kind.get().to_lowercase())}</h2> }.into_any(),
                        None => {
                            view! {
                                <h2>"New"</h2>
                                <nav class="kinds" aria-label="Type">
                                    {Draft::KINDS
                                        .into_iter()
                                        .map(|k| {
                                            view! {
                                                <button class:active=move || kind.get() == k on:click=move |_| set_kind(k)>
                                                    {k}
                                                </button>
                                            }
                                        })
                                        .collect_view()}
                                </nav>
                            }
                                .into_any()
                        }
                    }}
                </div>
                <label class="field">
                    <span>"Name"</span>
                    <input type="text" prop:value=name on:input=move |ev| set_name(event_target_value(&ev)) />
                </label>
                <div class="editor-actions">
                    <button class="btn" on:click=cancel>"Cancel"</button>
                    <button class="btn primary" disabled=move || !valid() on:click=save>"Save"</button>
                </div>
            </div>
            <div class="editor-body">
                {move || match kind.get() {
                    "Chaser" => view! { <StepsEditor edit=edit scenes=scenes /> }.into_any(),
                    _ => view! { <SceneSelection edit=edit fixtures=fixtures /> }.into_any(),
                }}
            </div>
        </div>
    }
}

/// Scene editor part: the fixtures in the scene, in patch order, each with ✕ to take it out; all or none.
/// Fixtures are added on the faders above (moving one, or tapping its name).
#[component]
fn SceneSelection(edit: RwSignal<Option<Edit>>, fixtures: RwSignal<Vec<Fixture>>) -> impl IntoView {
    let set_fixtures = move |all: bool| {
        let names = if all { fixtures.with_untracked(|f| f.iter().map(|f| f.name.clone()).collect()) } else { BTreeSet::new() };
        edit.update(|e| {
            if let Some(Edit { draft: Draft::Scene { fixtures }, .. }) = e {
                *fixtures = names;
            }
        })
    };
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
    view! {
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
                                <button class="link danger" title="Take out" aria-label=label on:click=move |_| remove(n.clone())>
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
    }
}

/// Change the steps of the chaser being edited; nothing if it isn't one.
fn update_steps(edit: RwSignal<Option<Edit>>, f: impl FnOnce(&mut Vec<Step>)) {
    edit.update(|e| {
        if let Some(Edit { draft: Draft::Chaser { steps }, .. }) = e {
            f(steps);
        }
    })
}

/// Read step `i` of the chaser being edited, or the default if there is none.
fn step_value<T: Default>(edit: RwSignal<Option<Edit>>, i: usize, f: impl FnOnce(&Step) -> T) -> T {
    edit.with(|e| match e {
        Some(Edit { draft: Draft::Chaser { steps }, .. }) => steps.get(i).map(f).unwrap_or_default(),
        _ => T::default(),
    })
}

/// Chaser editor part: the steps as cards side by side in play order (scene, times in seconds, move, remove); add at the end.
#[component]
fn StepsEditor(edit: RwSignal<Option<Edit>>, scenes: Memo<Vec<String>>) -> impl IntoView {
    // Memo: rows are rebuilt only when steps are added or removed, so a field keeps focus while typing
    let count = Memo::new(move |_| {
        edit.with(|e| match e {
            Some(Edit { draft: Draft::Chaser { steps }, .. }) => steps.len(),
            _ => 0,
        })
    });
    // a new step repeats the last one's times, so a chase of equal steps is quick to build
    let add = move |_: MouseEvent| {
        let Some(scene) = scenes.with_untracked(|s| s.first().cloned()) else { return };
        update_steps(edit, |steps| {
            let (fade_in, hold, fade_out) = steps.last().map_or((0.0, 1.0, 0.0), |s| (s.fade_in, s.hold, s.fade_out));
            steps.push(Step { scene, fade_in, hold, fade_out });
        })
    };
    let row = move |i: usize| {
        let scene = move || step_value(edit, i, |s| s.scene.clone());
        let options = move || {
            let current = scene();
            let mut names = scenes.get();
            if !names.contains(&current) {
                names.insert(0, current.clone()); // a deleted scene, shown so the step can be changed
            }
            names
                .into_iter()
                .map(|n| {
                    let missing = !scenes.with(|s| s.contains(&n));
                    let label = if missing { format!("{n} (missing)") } else { n.clone() };
                    view! {
                        <option value=n.clone() selected=n == current disabled=missing>
                            {label}
                        </option>
                    }
                })
                .collect_view()
        };
        let time = move |label: &'static str, get: fn(&Step) -> f64, set: fn(&mut Step, f64)| {
            view! {
                <label>
                    {label}
                    <input
                        type="number"
                        min="0"
                        step="0.1"
                        inputmode="decimal"
                        prop:value=move || step_value(edit, i, get).to_string()
                        on:focus={|ev| event_target::<HtmlInputElement>(&ev).select()}
                        // applied on Enter or leaving the field; not a time: show the old value again
                        on:change={move |ev| match event_target_value(&ev).trim().parse::<f64>() {
                            Ok(t) if t.is_finite() => update_steps(edit, |steps| set(&mut steps[i], t.max(0.0))),
                            _ => event_target::<HtmlInputElement>(&ev).set_value(&step_value(edit, i, get).to_string()),
                        }}
                    />
                </label>
            }
        };
        view! {
            <div class="step">
                <div class="step-head">
                    <span class="step-no">{i + 1}</span>
                    <span class="spacer"></span>
                    <button
                        class="link"
                        title="Move left"
                        aria-label=format!("Step {}: move left", i + 1)
                        disabled=i == 0
                        on:click=move |_| update_steps(edit, |steps| steps.swap(i - 1, i))
                    >
                        "←"
                    </button>
                    <button
                        class="link"
                        title="Move right"
                        aria-label=format!("Step {}: move right", i + 1)
                        // braces: a bare `>` would end the tag inside view!
                        disabled={move || i + 1 >= count.get()}
                        on:click=move |_| update_steps(edit, |steps| steps.swap(i, i + 1))
                    >
                        "→"
                    </button>
                    <button
                        class="link danger"
                        title="Remove"
                        aria-label=format!("Step {}: remove", i + 1)
                        on:click=move |_| update_steps(edit, |steps| {
                            steps.remove(i);
                        })
                    >
                        "✕"
                    </button>
                </div>
                <select
                    aria-label=format!("Step {}: scene", i + 1)
                    on:change=move |ev| {
                        let n = event_target_value(&ev);
                        update_steps(edit, |steps| steps[i].scene = n);
                    }
                >
                    {options}
                </select>
                <div class="step-times">
                    {time("in", |s| s.fade_in, |s, t| s.fade_in = t)}
                    {time("hold", |s| s.hold, |s, t| s.hold = t)}
                    {time("out", |s| s.fade_out, |s, t| s.fade_out = t)}
                </div>
            </div>
        }
    };

    view! {
        <div class="side-head">
            <h3>"Steps"</h3>
            <span class="count">{move || count.get()}</span>
        </div>
        <div class="steps-wrap">
            // steps side by side, left to right in play order, like a timeline
            <div class="steps">
                {move || (0..count.get()).map(row).collect_view()}
                {move || {
                    if scenes.with(Vec::is_empty) {
                        view! { <p class="hint">"Record a scene first: steps play scenes."</p> }.into_any()
                    } else {
                        view! {
                            <button class="step step-add" on:click=add>
                                "+ step"
                            </button>
                        }
                            .into_any()
                    }
                }}
            </div>
            <p class="hint">"Seconds. A step fades in, holds, then fades out while the next one runs."</p>
        </div>
    }
}

/// One function in the bar, the same for every type: type tag, name, edit and delete on top, then the same
/// vertical fader as the channels. Edit and delete wait while anything is being edited.
#[component]
fn FunctionStrip(function: Function, levels: RwSignal<Levels>, edit: RwSignal<Option<Edit>>) -> impl IntoView {
    let name = function.name().to_owned();
    let kind = function.kind();
    let draft = Draft::of(&function);
    let details = match &draft {
        Draft::Scene { fixtures } => format!("Fixtures: {}", fixtures.iter().cloned().collect::<Vec<_>>().join(", ")),
        Draft::Chaser { steps } => format!("Steps: {}", steps.iter().map(|s| s.scene.as_str()).collect::<Vec<_>>().join(" → ")),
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

/// Play `function` at `level`, here and on the server.
fn set_level(levels: RwSignal<Levels>, function: &str, level: u8) {
    levels.update(|l| {
        l.insert(function.to_owned(), level);
    });
    send(&ClientMsg::FunctionLevel { name: function.to_owned(), level });
}

/// Change widget `i` of the panel, here and on the server (which saves it).
fn edit_widget(panel: RwSignal<Vec<Widget>>, i: usize, f: impl FnOnce(&mut Vec<Widget>, usize)) {
    panel.update(|p| f(p, i));
    send(&ClientMsg::PanelSet { widgets: panel.get_untracked() });
}

/// What a widget shows: its label, or the function's name when it has none.
fn shown(label: &str, function: &str) -> String {
    if label.trim().is_empty() { function.to_owned() } else { label.to_owned() }
}

/// `--c: <color>` for a widget's colour; empty keeps the stylesheet's default.
fn color_style(color: &str) -> String {
    if color.is_empty() { String::new() } else { format!("--c: {color}") }
}

const DEFAULT_COLOR: &str = "#f5a623";

/// A change to one widget, applied by the panel editor.
type WidgetChange = Box<dyn FnOnce(&mut Widget)>;

/// Show mode: a panel of buttons, faders and solo groups to play functions live.
/// While `editing` ("Edit show" in the header) every widget turns into its settings and a row to add widgets
/// appears; edits are saved right away.
#[component]
fn Show(store: Store, editing: RwSignal<bool>) -> impl IntoView {
    let Store { functions, levels, panel, .. } = store;
    let first = move || functions.with_untracked(|f| f.first().map(|f| f.name().to_owned()).unwrap_or_default());
    let add = move |w: Widget| edit_widget(panel, 0, |p, _| p.push(w));

    view! {
        <main class="show">
            {move || {
                editing
                    .get()
                    .then(|| {
                        view! {
                            <div class="show-bar">
                                <button
                                    class="btn"
                                    on:click=move |_| add(Widget::Button {
                                        label: String::new(),
                                        function: first(),
                                        flash: false,
                                        color: DEFAULT_COLOR.into(),
                                    })
                                >
                                    "+ Button"
                                </button>
                                <button
                                    class="btn"
                                    on:click=move |_| add(Widget::Fader { label: String::new(), function: first() })
                                >
                                    "+ Fader"
                                </button>
                                <button
                                    class="btn"
                                    on:click=move |_| add(Widget::Solo { label: String::new(), buttons: Vec::new() })
                                >
                                    "+ Solo group"
                                </button>
                                <span class="spacer"></span>
                                <button
                                    class="btn delete"
                                    title="Remove every widget from the show"
                                    disabled=move || panel.with(Vec::is_empty)
                                    on:click=move |_| {
                                        if confirm("Remove the whole show?") {
                                            edit_widget(panel, 0, |p, _| p.clear());
                                        }
                                    }
                                >
                                    "Clear show"
                                </button>
                            </div>
                        }
                    })
            }}
            <div class="panel">
                {move || {
                    let editing = editing.get();
                    panel
                        .get()
                        .into_iter()
                        .enumerate()
                        .map(|(i, widget)| {
                            if editing {
                                view! { <WidgetEditor i=i widget=widget panel=panel functions=functions /> }.into_any()
                            } else {
                                view! { <WidgetView widget=widget levels=levels functions=functions /> }.into_any()
                            }
                        })
                        .collect_view()
                }}
            </div>
            {move || {
                panel
                    .with(Vec::is_empty)
                    .then(|| view! { <p class="hint">"The show is empty: \"Edit show\" adds buttons and faders."</p> })
            }}
        </main>
    }
}

/// A widget to play with.
#[component]
fn WidgetView(widget: Widget, levels: RwSignal<Levels>, functions: RwSignal<Vec<Function>>) -> impl IntoView {
    match widget {
        Widget::Button { label, function, flash, color } => {
            view! { <PlayButton label=label function=function flash=flash color=color levels=levels functions=functions /> }
                .into_any()
        }
        Widget::Fader { label, function } => {
            let name = shown(&label, &function);
            let level = {
                let function = function.clone();
                Signal::derive(move || levels.with(|l| l.get(&function).copied().unwrap_or(0)))
            };
            let on_change = {
                let function = function.clone();
                Callback::new(move |v| set_level(levels, &function, v))
            };
            view! {
                <div class="widget fader-widget">
                    <span class="widget-label">{name.clone()}</span>
                    <Fader value=level on_change=on_change label=name title=function />
                </div>
            }
                .into_any()
        }
        Widget::Solo { label, buttons } => {
            let group: Vec<String> = buttons.iter().map(|b| b.function.clone()).collect();
            view! {
                <div class="widget solo">
                    <span class="widget-label">{label}</span>
                    <div class="solo-buttons">
                        {buttons
                            .into_iter()
                            .map(|b| {
                                view! {
                                    <PlayButton
                                        label=b.label
                                        function=b.function
                                        flash=false
                                        color=b.color
                                        levels=levels
                                        functions=functions
                                        solo=group.clone()
                                    />
                                }
                            })
                            .collect_view()}
                        {group.is_empty().then(|| view! { <p class="hint">"No buttons yet."</p> })}
                    </div>
                </div>
            }
                .into_any()
        }
    }
}

/// Plays `function` at full: tap on and off, or with `flash` only while pressed. Lit while the function plays,
/// whoever started it. `solo`: the functions of its group, which it turns off when it turns on.
#[component]
fn PlayButton(
    label: String,
    function: String,
    flash: bool,
    color: String,
    levels: RwSignal<Levels>,
    functions: RwSignal<Vec<Function>>,
    #[prop(optional)] solo: Vec<String>,
) -> impl IntoView {
    let on = {
        let function = function.clone();
        Memo::new(move |_| levels.with(|l| l.get(&function).is_some_and(|&v| v > 0)))
    };
    let exists = {
        let function = function.clone();
        Memo::new(move |_| functions.with(|f| f.iter().any(|x| x.name() == function)))
    };
    let toggle = {
        let function = function.clone();
        move |_: MouseEvent| {
            if flash {
                return;
            }
            if on.get_untracked() {
                return set_level(levels, &function, 0);
            }
            for other in solo.iter().filter(|o| **o != function) {
                if levels.with_untracked(|l| l.get(other).is_some_and(|&v| v > 0)) {
                    set_level(levels, other, 0);
                }
            }
            set_level(levels, &function, 255);
        }
    };
    // flash: pointer events cover mouse, pen and touch; leaving or a cancelled touch also lets go
    let press = {
        let function = function.clone();
        move |_: PointerEvent| {
            if flash {
                set_level(levels, &function, 255);
            }
        }
    };
    let release = {
        let function = function.clone();
        move |_: PointerEvent| {
            if flash && on.get_untracked() {
                set_level(levels, &function, 0);
            }
        }
    };
    let title = if function.is_empty() { "No function".to_owned() } else { format!("Plays '{function}'") };
    view! {
        <button
            class="widget play"
            class:on=move || on.get()
            class:flash=flash
            style=color_style(&color)
            title=move || if exists.get() { title.clone() } else { format!("{title}, which doesn't exist") }
            aria-pressed=move || on.get().to_string()
            disabled=move || !exists.get()
            on:click=toggle
            on:pointerdown=press
            on:pointerup=release.clone()
            on:pointerleave=release.clone()
            on:pointercancel=release
            // a long press on a tablet would open the context menu instead of flashing
            on:contextmenu=move |e| {
                if flash {
                    e.prevent_default();
                }
            }
        >
            {shown(&label, &function)}
            {flash.then(|| view! { <small>"flash"</small> })}
        </button>
    }
}

/// Function picker for the panel editor; a function that is gone stays shown as missing.
#[component]
fn FunctionSelect(functions: RwSignal<Vec<Function>>, current: String, on_change: Callback<String>) -> impl IntoView {
    view! {
        <select aria-label="Function" on:change=move |ev| on_change.run(event_target_value(&ev))>
            {move || {
                let names: Vec<String> = functions.with(|f| f.iter().map(|f| f.name().to_owned()).collect());
                let placeholder = (!names.contains(&current))
                    .then(|| {
                        let text = if current.is_empty() { "Pick a function".to_owned() } else { format!("{current} (missing)") };
                        view! {
                            <option value=current.clone() selected=true disabled=true>
                                {text}
                            </option>
                        }
                    });
                let options = names
                    .into_iter()
                    .map(|n| {
                        let (selected, value) = (n == current, n.clone());
                        view! {
                            <option value=value selected=selected>
                                {n}
                            </option>
                        }
                    })
                    .collect_view();
                (placeholder, options)
            }}
        </select>
    }
}

/// A widget's settings while editing the panel: move, remove, label, function and the type's own options.
#[component]
fn WidgetEditor(i: usize, widget: Widget, panel: RwSignal<Vec<Widget>>, functions: RwSignal<Vec<Function>>) -> impl IntoView {
    let change = move |f: WidgetChange| {
        edit_widget(panel, i, |p, i| {
            if let Some(w) = p.get_mut(i) {
                f(w);
            }
        })
    };
    let last = move || panel.with(|p| i + 1 >= p.len());
    let (kind, label) = match &widget {
        Widget::Button { label, .. } => ("Button", label.clone()),
        Widget::Fader { label, .. } => ("Fader", label.clone()),
        Widget::Solo { label, .. } => ("Solo group", label.clone()),
    };
    let set_label = move |v: String| {
        change(Box::new(move |w| match w {
            Widget::Button { label, .. } | Widget::Fader { label, .. } | Widget::Solo { label, .. } => *label = v,
        }))
    };
    let set_function = Callback::new(move |v: String| {
        change(Box::new(move |w| {
            if let Widget::Button { function, .. } | Widget::Fader { function, .. } = w {
                *function = v;
            }
        }))
    });

    let body = match widget {
        Widget::Button { function, flash, color, .. } => view! {
            <FunctionSelect functions=functions current=function on_change=set_function />
            <div class="widget-options">
                <label>
                    <input
                        type="checkbox"
                        prop:checked=flash
                        on:change=move |ev| {
                            let on = event_target::<HtmlInputElement>(&ev).checked();
                            change(Box::new(move |w| {
                                if let Widget::Button { flash, .. } = w {
                                    *flash = on;
                                }
                            }))
                        }
                    />
                    "Flash (only while held)"
                </label>
                <input
                    type="color"
                    aria-label="Colour"
                    value=if color.is_empty() { DEFAULT_COLOR.to_owned() } else { color }
                    on:change=move |ev| {
                        let v = event_target_value(&ev);
                        change(Box::new(move |w| {
                            if let Widget::Button { color, .. } = w {
                                *color = v;
                            }
                        }))
                    }
                />
            </div>
        }
            .into_any(),
        Widget::Fader { function, .. } => {
            view! { <FunctionSelect functions=functions current=function on_change=set_function /> }.into_any()
        }
        Widget::Solo { buttons, .. } => {
            view! { <SoloEditor buttons=buttons change=Callback::new(move |f| change(f)) functions=functions /> }
                .into_any()
        }
    };

    view! {
        <div class="widget widget-edit" class:solo=kind == "Solo group" class:fader-widget=kind == "Fader">
            <div class="widget-tools">
                <span class="kind">{kind}</span>
                <span class="spacer"></span>
                <button
                    class="link"
                    title="Move left"
                    aria-label="Move left"
                    disabled=i == 0
                    on:click=move |_| edit_widget(panel, i, |p, i| p.swap(i - 1, i))
                >
                    "←"
                </button>
                <button
                    class="link"
                    title="Move right"
                    aria-label="Move right"
                    disabled=last
                    on:click=move |_| edit_widget(panel, i, |p, i| p.swap(i, i + 1))
                >
                    "→"
                </button>
                <button
                    class="link danger"
                    title="Remove"
                    aria-label="Remove"
                    on:click=move |_| edit_widget(panel, i, |p, i| {
                        p.remove(i);
                    })
                >
                    "✕"
                </button>
            </div>
            <input
                type="text"
                placeholder=if kind == "Solo group" { "Label" } else { "Label (function name if empty)" }
                aria-label="Label"
                value=label
                on:change=move |ev| set_label(event_target_value(&ev))
            />
            {body}
        </div>
    }
}

/// The buttons of a solo group while editing: label, function, colour, remove; add at the end.
#[component]
fn SoloEditor(
    buttons: Vec<SoloButton>,
    change: Callback<WidgetChange>,
    functions: RwSignal<Vec<Function>>,
) -> impl IntoView {
    let edit = move |j: usize, f: Box<dyn FnOnce(&mut SoloButton)>| {
        change.run(Box::new(move |w| {
            if let Widget::Solo { buttons, .. } = w
                && let Some(b) = buttons.get_mut(j)
            {
                f(b);
            }
        }))
    };
    let add = move |_: MouseEvent| {
        let function = functions.with_untracked(|f| f.first().map(|f| f.name().to_owned()).unwrap_or_default());
        change.run(Box::new(move |w| {
            if let Widget::Solo { buttons, .. } = w {
                buttons.push(SoloButton { label: String::new(), function, color: DEFAULT_COLOR.into() });
            }
        }))
    };
    let rows = buttons
        .into_iter()
        .enumerate()
        .map(|(j, b)| {
            view! {
                <div class="solo-edit-row">
                    <input
                        type="text"
                        placeholder="Label"
                        aria-label=format!("Button {}: label", j + 1)
                        value=b.label
                        on:change=move |ev| {
                            let v = event_target_value(&ev);
                            edit(j, Box::new(move |b| b.label = v))
                        }
                    />
                    <FunctionSelect
                        functions=functions
                        current=b.function
                        on_change=Callback::new(move |v| edit(j, Box::new(move |b| b.function = v)))
                    />
                    <input
                        type="color"
                        aria-label=format!("Button {}: colour", j + 1)
                        value=if b.color.is_empty() { DEFAULT_COLOR.to_owned() } else { b.color }
                        on:change=move |ev| {
                            let v = event_target_value(&ev);
                            edit(j, Box::new(move |b| b.color = v))
                        }
                    />
                    <button
                        class="link danger"
                        title="Remove"
                        aria-label=format!("Button {}: remove", j + 1)
                        on:click=move |_| {
                            change
                                .run(
                                    Box::new(move |w| {
                                        if let Widget::Solo { buttons, .. } = w {
                                            buttons.remove(j);
                                        }
                                    }),
                                )
                        }
                    >
                        "✕"
                    </button>
                </div>
            }
        })
        .collect_view();
    view! {
        {rows}
        <button class="link" on:click=add>
            "+ button"
        </button>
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
