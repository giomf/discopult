use std::cell::RefCell;
use std::collections::BTreeSet;

use discopult_protocol::{
    Area, Cell, ChannelKind, ClientMsg, Direction, Fixture, Function, Levels, Panel, Pattern, PatternColor, ServerMsg, SoloButton, Step,
    UNIVERSE, Widget,
};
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
            Ok(ServerMsg::Panel { panel }) => store.panel.set(panel),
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
#[derive(Clone, PartialEq)]
enum Draft {
    /// The fixtures whose faders go into the scene.
    Scene { fixtures: BTreeSet<String> },
    Chaser { steps: Vec<Step>, speed: f64 },
    Pattern { pattern: Pattern },
}

impl Draft {
    /// Same labels as `Function::kind`.
    const KINDS: [&'static str; 3] = ["Scene", "Chaser", "Pattern"];

    /// An empty draft of a type from `KINDS`.
    fn new(kind: &str) -> Self {
        match kind {
            "Chaser" => Draft::Chaser { steps: Vec::new(), speed: 1.0 },
            "Pattern" => Draft::Pattern {
                pattern: Pattern {
                    fixtures: Vec::new(),
                    colors: vec![PatternColor { mix: [("Red".into(), 255)].into() }],
                    lit: 1,
                    fade_in: 0.0,
                    hold: 0.25,
                    fade_out: 0.0,
                    wait: 0.0,
                    background: None,
                    direction: Direction::Forward,
                    speed: 1.0,
                },
            },
            _ => Draft::Scene { fixtures: BTreeSet::new() },
        }
    }

    fn of(function: &Function) -> Self {
        match function {
            Function::Scene { values, .. } => Draft::Scene { fixtures: values.keys().cloned().collect() },
            Function::Chaser { steps, speed, .. } => Draft::Chaser { steps: steps.clone(), speed: *speed },
            Function::Pattern { pattern, .. } => Draft::Pattern { pattern: pattern.clone() },
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            Draft::Scene { .. } => "Scene",
            Draft::Chaser { .. } => "Chaser",
            Draft::Pattern { .. } => "Pattern",
        }
    }

    /// Where the fixture is in it: `Some(None)` in a scene (no order), `Some(Some(i))` at position i of a pattern's row.
    fn fixture_position(&self, name: &str) -> Option<Option<usize>> {
        match self {
            Draft::Scene { fixtures } => fixtures.contains(name).then_some(None),
            Draft::Pattern { pattern } => pattern.fixtures.iter().position(|f| f == name).map(Some),
            Draft::Chaser { .. } => None,
        }
    }

    /// Take the fixture out, or add it (a pattern at the end of its row).
    fn toggle_fixture(&mut self, name: &str) {
        match self {
            Draft::Scene { fixtures } => {
                if !fixtures.remove(name) {
                    fixtures.insert(name.to_owned());
                }
            }
            Draft::Pattern { pattern: p } => {
                match p.fixtures.iter().position(|f| f == name) {
                    Some(i) => _ = p.fixtures.remove(i),
                    None => p.fixtures.push(name.to_owned()),
                }
                p.lit = p.lit.clamp(1, p.fixtures.len().max(1) as u16);
            }
            Draft::Chaser { .. } => {}
        }
    }

    /// Ready to save: what the server would accept, given the scene names there are.
    fn valid(&self, scenes: &[String]) -> bool {
        match self {
            Draft::Scene { fixtures } => !fixtures.is_empty(),
            Draft::Chaser { steps, .. } => {
                !steps.is_empty()
                    && steps.iter().all(|s| scenes.contains(&s.scene) && [s.fade_in, s.hold, s.fade_out].iter().all(|t| *t >= 0.0))
                    && steps.iter().map(|s| s.fade_in + s.hold).sum::<f64>() > 0.0
            }
            Draft::Pattern { pattern: p } => {
                !p.colors.is_empty() && p.lit >= 1 && usize::from(p.lit) <= p.fixtures.len() && [p.fade_in, p.hold, p.fade_out, p.wait].iter().all(|t| *t >= 0.0)
                    && p.fade_in + p.hold + p.wait > 0.0
            }
        }
    }

    /// How fast a chaser or pattern runs, 1.0 = as programmed; None for a scene.
    fn speed(&self) -> Option<f64> {
        match self {
            Draft::Scene { .. } => None,
            Draft::Chaser { speed, .. } => Some(*speed),
            Draft::Pattern { pattern } => Some(pattern.speed),
        }
    }

    fn set_speed(&mut self, value: f64) {
        match self {
            Draft::Scene { .. } => {}
            Draft::Chaser { speed, .. } => *speed = value,
            Draft::Pattern { pattern } => pattern.speed = value,
        }
    }
}

/// How a slider spreads its values: fine where small values matter, coarse at the top.
#[derive(Clone, Copy, PartialEq)]
enum Scale {
    /// Seconds 0 to the given maximum, squared: a quarter of the way is a sixteenth of the maximum.
    Seconds(f64),
    /// From the first to the second value logarithmically: the middle is their geometric mean (0.1-10 → 1).
    /// Rounded to 0.05.
    Log(f64, f64),
    /// Whole numbers from the first to the second, evenly.
    Whole(f64, f64),
}

impl Scale {
    /// Slider position 0.0-1.0 for `v`; values beyond the range pin the slider at its end.
    fn position(self, v: f64) -> f64 {
        let p = match self {
            Scale::Seconds(max) => (v / max).max(0.0).sqrt(),
            Scale::Log(min, max) => (v / min).ln() / (max / min).ln(),
            Scale::Whole(min, max) if max > min => (v - min) / (max - min),
            Scale::Whole(..) => 0.0,
        };
        if p.is_finite() { p.clamp(0.0, 1.0) } else { 0.0 }
    }

    /// The value at slider position `p` (0.0-1.0), rounded to steps that make sense for it.
    fn value(self, p: f64) -> f64 {
        // to the step, then to hundredths, so no float noise like 1.9000000000000001 gets stored
        let round = |v: f64, step: f64| ((v / step).round() * step * 100.0).round() / 100.0;
        match self {
            Scale::Seconds(max) => {
                let v = max * p * p;
                round(v, if v < 1.0 { 0.05 } else if v < 10.0 { 0.1 } else { 0.5 })
            }
            Scale::Log(min, max) => round(min * (max / min).powf(p), 0.05),
            Scale::Whole(min, max) => (min + (max - min) * p).round(),
        }
    }
}

/// A number with a slider beside it: the slider for quick changes (see `Scale`), the field for exact ones, applied
/// on Enter or leaving it. Not a number in the field: the old value again. `on_change` gets the raw number and
/// keeps it in range.
#[component]
fn SliderField(
    label: &'static str,
    #[prop(into)] scale: Signal<Scale>,
    #[prop(into)] value: Signal<f64>,
    on_change: Callback<f64>,
) -> impl IntoView {
    // shown with up to two decimals, without float noise
    let shown = move || ((value.get() * 100.0).round() / 100.0).to_string();
    view! {
        <div class="slider-field">
            <span class="slider-label">{label}</span>
            <input
                type="range"
                min="0"
                max="1000"
                step="1"
                aria-label=label
                prop:value=move || (scale.get().position(value.get()) * 1000.0).round().to_string()
                on:input=move |ev| {
                    let p = event_target_value(&ev).parse::<f64>().unwrap_or(0.0) / 1000.0;
                    on_change.run(scale.get_untracked().value(p));
                }
            />
            <input
                type="number"
                inputmode="decimal"
                aria-label=label
                prop:value=shown
                on:focus={|ev| event_target::<HtmlInputElement>(&ev).select()}
                on:change={move |ev| match event_target_value(&ev).trim().parse::<f64>() {
                    Ok(v) if v.is_finite() => on_change.run(v),
                    _ => event_target::<HtmlInputElement>(&ev).set_value(&shown()),
                }}
            />
        </div>
    }
}

/// Speed of the chaser or pattern being edited as a factor (1 = as programmed, 1.5 = half again as fast), kept
/// within 0.01-100.
fn speed_field(edit: RwSignal<Option<Edit>>) -> impl IntoView {
    let speed = Signal::derive(move || edit.with(|e| e.as_ref().and_then(|e| e.draft.speed())).unwrap_or(1.0));
    let set = Callback::new(move |v: f64| {
        edit.update(|e| {
            if let Some(e) = e {
                e.draft.set_speed(v.clamp(0.01, 100.0));
            }
        })
    });
    view! { <SliderField label="Speed" scale=Scale::Log(0.1, 10.0) value=speed on_change=set /> }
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

/// The fixtures in the scene or pattern being edited, each with ✕ to take it out (a pattern's in running order, with
/// ← → to move them), then "+ Fixture", which opens the patched fixtures not in it yet to add; it stays open for
/// adding several.
#[component]
fn FixturePicker(edit: RwSignal<Option<Edit>>, fixtures: RwSignal<Vec<Fixture>>) -> impl IntoView {
    let choosing = RwSignal::new(false);
    // in: in display order (a scene's in patch order, a pattern's in running order); out: the rest, in patch order
    let picked = Memo::new(move |_| {
        edit.with(|e| match e {
            Some(Edit { draft: Draft::Pattern { pattern }, .. }) => pattern.fixtures.clone(),
            Some(e) => fixtures.with(|f| f.iter().map(|f| f.name.clone()).filter(|n| e.draft.fixture_position(n).is_some()).collect()),
            None => Vec::new(),
        })
    });
    let ordered = Memo::new(move |_| edit.with(|e| matches!(e, Some(Edit { draft: Draft::Pattern { .. }, .. }))));
    let unpicked = Memo::new(move |_| {
        picked.with(|p| fixtures.with(|f| f.iter().map(|f| f.name.clone()).filter(|n| !p.contains(n)).collect::<Vec<_>>()))
    });
    let toggle = move |name: &str| {
        edit.update(|e| {
            if let Some(e) = e {
                e.draft.toggle_fixture(name);
            }
        })
    };
    let add_all = move |_: MouseEvent| {
        unpicked.get_untracked().iter().for_each(|n| toggle(n));
        choosing.set(false);
    };

    view! {
        <section class="ed-section">
        <h3>"Fixtures " <span class="count">{move || picked.with(Vec::len)}</span></h3>
        <div class="ed-content">
        <div class="chips">
            {move || {
                let names = picked.get();
                let n = names.len();
                let ordered = ordered.get();
                names
                    .into_iter()
                    .enumerate()
                    .map(|(i, name)| {
                        let label = if ordered { format!("{} {name}", i + 1) } else { name.clone() };
                        let moves = ordered.then(|| {
                            let (l, r) = (format!("{name}: move left"), format!("{name}: move right"));
                            (
                                view! {
                                    <button
                                        class="link"
                                        title="Move left"
                                        aria-label=l
                                        disabled=i == 0
                                        on:click=move |_| update_pattern(edit, |p| p.fixtures.swap(i - 1, i))
                                    >
                                        "←"
                                    </button>
                                },
                                view! {
                                    <button
                                        class="link"
                                        title="Move right"
                                        aria-label=r
                                        disabled=i + 1 == n
                                        on:click=move |_| update_pattern(edit, |p| p.fixtures.swap(i, i + 1))
                                    >
                                        "→"
                                    </button>
                                },
                            )
                        });
                        let (left, right) = moves.unzip();
                        let out = name.clone();
                        view! {
                            <span class="chip">
                                {left}
                                {label}
                                {right}
                                <button
                                    class="link danger"
                                    title="Take out"
                                    aria-label=format!("Take {name} out")
                                    on:click=move |_| toggle(&out)
                                >
                                    "✕"
                                </button>
                            </span>
                        }
                    })
                    .collect_view()
            }}
            {move || {
                (!choosing.get() && !unpicked.with(Vec::is_empty))
                    .then(|| view! { <button class="chip chip-add" on:click=move |_| choosing.set(true)>"+ Fixture"</button> })
            }}
        </div>
        {move || {
            choosing
                .get()
                .then(|| {
                    view! {
                        <div class="chooser">
                            <div class="side-head">
                                <span class="hint">
                                    {move || if ordered.get() { "Tap to add at the end of the row" } else { "Tap to add" }}
                                </span>
                                <span class="spacer"></span>
                                <button class="link" disabled=move || unpicked.with(Vec::is_empty) on:click=add_all>
                                    "All"
                                </button>
                                <button class="btn" on:click=move |_| choosing.set(false)>"Done"</button>
                            </div>
                            <div class="picker">
                                {move || {
                                    unpicked
                                        .get()
                                        .into_iter()
                                        .map(|name| {
                                            let n = name.clone();
                                            view! { <button class="pick" on:click=move |_| toggle(&n)>{name}</button> }
                                        })
                                        .collect_view()
                                }}
                                {move || {
                                    unpicked.with(Vec::is_empty).then(|| view! { <span class="hint">"Every fixture is in."</span> })
                                }}
                            </div>
                        </div>
                    }
                })
        }}
        {move || {
            (picked.with(Vec::is_empty) && !choosing.get())
                .then(|| view! { <p class="hint">"No fixtures yet: \"+ Fixture\" adds one."</p> })
        }}
        </div>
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

/// Start making a new function; it starts as a scene, the editor lets you pick the type.
fn start_new(edit: RwSignal<Option<Edit>>) {
    send(&ClientMsg::EditStart { function: None });
    edit.set(Some(Edit { original: None, name: String::new(), draft: Draft::new("Scene") }));
}

/// Start changing `function`: a scene's values go onto the faders (live), and it goes into the editor.
fn start_edit(edit: RwSignal<Option<Edit>>, function: &Function) {
    let name = function.name().to_owned();
    send(&ClientMsg::EditStart { function: Some(name.clone()) });
    edit.set(Some(Edit { original: Some(name.clone()), name, draft: Draft::of(function) }));
}

/// The functions under the faders, like a desk's playback faders: play any of them, "+" makes a new one, ✎ changes
/// one (one edit at a time, in the Functions view). Folds into its head line, which still says how many play;
/// remembered per device.
#[component]
fn FunctionBar(store: Store, edit: RwSignal<Option<Edit>>) -> impl IntoView {
    let Store { functions, levels, .. } = store;
    let editing = Memo::new(move |_| edit.with(Option::is_some));
    let hidden = RwSignal::new(load_flag(BAR_HIDDEN));
    let toggle = move |_: MouseEvent| {
        let h = !hidden.get_untracked();
        hidden.set(h);
        save_flag(BAR_HIDDEN, h);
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
                    on:click=move |_| start_new(edit)
                >
                    "+"
                </button>
            </div>
            {move || {
                (!hidden.get())
                    .then(|| {
                        view! {
                            <div class="function-strips">
                                {move || {
                                    functions
                                        .get()
                                        .into_iter()
                                        .map(|function| view! { <FunctionStrip function=function levels=levels edit=edit /> })
                                        .collect_view()
                                }}
                                {move || {
                                    functions
                                        .with(Vec::is_empty)
                                        .then(|| view! { <p class="hint">"No functions yet: \"+\" makes one."</p> })
                                }}
                            </div>
                        }
                    })
            }}
        </section>
    }
}

/// What a function is made of, in a few words, for the function list.
fn summary(function: &Function) -> String {
    let count = |n: usize, word: &str| format!("{n} {word}{}", if n == 1 { "" } else { "s" });
    match function {
        Function::Scene { values, .. } => count(values.len(), "fixture"),
        Function::Chaser { steps, speed, .. } => {
            // real seconds: at 200 % a loop takes half its programmed time
            let loop_time: f64 = steps.iter().map(|s| s.fade_in + s.hold).sum::<f64>() / speed;
            format!("{} · {} s", count(steps.len(), "step"), (loop_time * 10.0).round() / 10.0)
        }
        Function::Pattern { pattern: p, .. } => {
            format!("{} · {}", count(p.fixtures.len(), "fixture"), count(p.colors.len(), "colour"))
        }
    }
}

/// Would leaving this edit lose anything: a new function with a name or content, or a changed name, content or
/// (a scene's values live on the faders) a fader of the scene moved.
fn has_changes(e: &Edit, functions: &[Function], fixtures: &[Fixture], chans: &[RwSignal<u8>]) -> bool {
    let Some(original) = &e.original else {
        return !e.name.trim().is_empty() || e.draft != Draft::new(e.draft.kind());
    };
    let Some(function) = functions.iter().find(|f| f.name() == original) else { return true };
    if e.name.trim() != original || e.draft != Draft::of(function) {
        return true;
    }
    let Function::Scene { values, .. } = function else { return false };
    values.iter().any(|(fixture, channels)| {
        fixtures.iter().find(|f| &f.name == fixture).is_some_and(|f| {
            channels.iter().any(|(channel, &v)| {
                f.channels
                    .iter()
                    .position(|c| &c.name == channel)
                    .and_then(|i| chans.get(usize::from(f.address) - 1 + i))
                    .is_some_and(|s| s.get_untracked() != v)
            })
        })
    })
}

/// Program mode's Functions view: every function in a list (what it is made of, a bar for how strongly it plays),
/// and the one being made or changed in the editor beside it, with the room a chaser's steps or a pattern's colours
/// need. Tapping another one switches to it, asking first if that would lose changes.
#[component]
fn FunctionsView(store: Store, edit: RwSignal<Option<Edit>>) -> impl IntoView {
    let Store { functions, fixtures, levels, .. } = store.clone();
    let chans = StoredValue::new(store.chans.clone());
    let editing = Memo::new(move |_| edit.with(Option::is_some));
    let current = Memo::new(move |_| edit.with(|e| e.as_ref().and_then(|e| e.original.clone())));
    // None: a new function
    let open = move |target: Option<&Function>| {
        let Some(e) = edit.get_untracked() else {
            return target.map_or_else(|| start_new(edit), |f| start_edit(edit, f));
        };
        if target.is_some_and(|f| e.original.as_deref() == Some(f.name())) {
            return; // already open
        }
        let changed = functions.with_untracked(|f| fixtures.with_untracked(|x| chans.with_value(|c| has_changes(&e, f, x, c))));
        if changed && !confirm("Discard the unsaved changes?") {
            return;
        }
        send(&ClientMsg::EditEnd); // faders back first, then the next edit starts from there
        target.map_or_else(|| start_new(edit), |f| start_edit(edit, f));
    };
    view! {
        <main class="functions-view">
            <div class="function-list">
                <button class="btn" on:click=move |_| open(None)>
                    "+ New function"
                </button>
                {move || {
                    functions
                        .get()
                        .into_iter()
                        .map(|function| {
                            let name = function.name().to_owned();
                            let (n, l) = (name.clone(), name.clone());
                            let level = Memo::new(move |_| levels.with(|v| v.get(&l).copied().unwrap_or(0)));
                            let details = summary(&function);
                            view! {
                                <button
                                    class="function-item"
                                    class:current=move || current.with(|c| c.as_deref() == Some(n.as_str()))
                                    style=move || format!("--l: {}%", u32::from(level.get()) * 100 / 255)
                                    title=move || match level.get() {
                                        0 => String::new(),
                                        v => format!("Playing at {}%", u32::from(v) * 100 / 255),
                                    }
                                    on:click=move |_| open(Some(&function))
                                >
                                    <span class="kind">{function.kind()}</span>
                                    <span class="item-text">
                                        <span class="function-name">{name}</span>
                                        <small>{details}</small>
                                    </span>
                                </button>
                            }
                        })
                        .collect_view()
                }}
            </div>
            {
                let store = store.clone();
                move || {
                    // rebuilt when another function is opened: the editor keeps which one it changes
                    current.track();
                    if editing.get() {
                        view! { <Editor edit=edit store=store.clone() /> }.into_any()
                    } else {
                        view! { <p class="hint editor-empty">"Tap a function to change it, or make a new one."</p> }.into_any()
                    }
                }
            }
        </main>
    }
}

/// The function being made or changed: type (only while new), name (renames an existing one), type-specific
/// controls, cancel and save.
/// Both end the edit and the server puts the faders back to before it started.
#[component]
fn Editor(edit: RwSignal<Option<Edit>>, store: Store) -> impl IntoView {
    let (fixtures, functions) = (store.fixtures, store.functions);
    // fixed for the editor's life: it is rebuilt for every new edit
    let original = edit.with_untracked(|e| e.as_ref().expect("editor only shows while editing").original.clone());
    let is_new = original.is_none();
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
                Draft::Chaser { steps, speed } => ClientMsg::ChaserRecord { name, steps, speed },
                Draft::Pattern { pattern } => ClientMsg::PatternRecord { name, pattern },
            });
            send(&ClientMsg::EditEnd); // after the record: one socket keeps the order
            edit.set(None);
        }
    };
    let cancel = move |_: MouseEvent| {
        send(&ClientMsg::EditEnd);
        edit.set(None);
    };
    // only for a stored function: deleting it ends the edit, faders back to before it
    let delete = {
        let original = original.clone();
        move |_: MouseEvent| {
            let Some(name) = original.clone() else { return };
            if confirm(&format!("Delete {} '{name}'?", kind.get_untracked().to_lowercase())) {
                send(&ClientMsg::FunctionDelete { name });
                send(&ClientMsg::EditEnd);
                edit.set(None);
            }
        }
    };

    view! {
        // header (what it is; delete, cancel, save) pinned while the page scrolls, then labelled sections: type (only while
        // new), name, and what belongs to the type
        <div class="editor">
            <div class="editor-head">
                <h2>
                    {move || {
                        let what = kind.get();
                        match (is_new, name().trim()) {
                            (true, "") => format!("New {}", what.to_lowercase()),
                            (_, "") => what.to_owned(),
                            (_, n) => format!("{what} · {n}"),
                        }
                    }}
                </h2>
                <span class="spacer"></span>
                {(!is_new).then(|| view! { <button class="btn delete" on:click=delete.clone()>"Delete"</button> })}
                <button class="btn" on:click=cancel>"Cancel"</button>
                <button class="btn primary" disabled=move || !valid() on:click=save>"Save"</button>
            </div>
            {is_new
                .then(|| {
                    view! {
                        <section class="ed-section">
                            <h3>"Type"</h3>
                            <nav class="kinds ed-content" aria-label="Type">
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
                        </section>
                    }
                })}
            <label class="ed-section">
                <h3>"Name"</h3>
                <input class="ed-content" type="text" prop:value=name on:input=move |ev| set_name(event_target_value(&ev)) />
            </label>
            <div class="editor-body">
                {move || match kind.get() {
                    "Chaser" => view! { <StepsEditor edit=edit scenes=scenes /> }.into_any(),
                    "Pattern" => view! { <PatternEditor edit=edit fixtures=fixtures /> }.into_any(),
                    _ => view! { <SceneEditor edit=edit store=store.clone() /> }.into_any(),
                }}
            </div>
        </div>
    }
}

/// Scene editor part: tap the fixtures in, then set their faders here; those values are the scene.
#[component]
fn SceneEditor(edit: RwSignal<Option<Edit>>, store: Store) -> impl IntoView {
    let Store { chans, fixtures, output, .. } = store;
    // Memo: the fader groups are rebuilt only when a fixture comes in or goes out, not on every edit
    let picked = Memo::new(move |_| {
        edit.with(|e| match e {
            Some(Edit { draft: Draft::Scene { fixtures: chosen }, .. }) => {
                fixtures.with(|f| f.iter().filter(|f| chosen.contains(&f.name)).cloned().collect::<Vec<_>>())
            }
            _ => Vec::new(),
        })
    });
    view! {
        <FixturePicker edit=edit fixtures=fixtures />
        {move || {
            let chans = chans.clone();
            (!picked.with(Vec::is_empty))
                .then(|| {
                    view! {
                        <section class="ed-section">
                            <h3>"Values"</h3>
                            <div class="ed-content">
                                <div class="fixtures scene-faders">
                                    {move || {
                                        picked
                                            .get()
                                            .into_iter()
                                            .map(|fixture| view! { <FixtureGroup fixture=fixture chans=chans.clone() output=output /> })
                                            .collect_view()
                                    }}
                                </div>
                                <p class="hint">"The faders are the scene: what they show is saved."</p>
                            </div>
                        </section>
                    }
                })
        }}
    }
}

/// Change the steps of the chaser being edited; nothing if it isn't one.
fn update_steps(edit: RwSignal<Option<Edit>>, f: impl FnOnce(&mut Vec<Step>)) {
    edit.update(|e| {
        if let Some(Edit { draft: Draft::Chaser { steps, .. }, .. }) = e {
            f(steps);
        }
    })
}

/// Read step `i` of the chaser being edited, or the default if there is none.
fn step_value<T: Default>(edit: RwSignal<Option<Edit>>, i: usize, f: impl FnOnce(&Step) -> T) -> T {
    edit.with(|e| match e {
        Some(Edit { draft: Draft::Chaser { steps, .. }, .. }) => steps.get(i).map(f).unwrap_or_default(),
        _ => T::default(),
    })
}

/// Chaser editor part: the steps as cards side by side in play order (scene, times in seconds, move, remove); add at the end.
#[component]
fn StepsEditor(edit: RwSignal<Option<Edit>>, scenes: Memo<Vec<String>>) -> impl IntoView {
    // Memo: rows are rebuilt only when steps are added or removed, so a field keeps focus while typing
    let count = Memo::new(move |_| {
        edit.with(|e| match e {
            Some(Edit { draft: Draft::Chaser { steps, .. }, .. }) => steps.len(),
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
            let value = Signal::derive(move || step_value(edit, i, get));
            let on_change = Callback::new(move |t: f64| update_steps(edit, |steps| set(&mut steps[i], t.max(0.0))));
            view! { <SliderField label=label scale=Scale::Seconds(30.0) value=value on_change=on_change /> }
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
                <div class="step-times sliders compact">
                    {time("in", |s| s.fade_in, |s, t| s.fade_in = t)}
                    {time("hold", |s| s.hold, |s, t| s.hold = t)}
                    {time("out", |s| s.fade_out, |s, t| s.fade_out = t)}
                </div>
            </div>
        }
    };

    view! {
        <section class="ed-section">
        <h3>"Run"</h3>
        <div class="ed-content sliders">{speed_field(edit)}</div>
        </section>
        <section class="ed-section">
        <h3>"Steps " <span class="count">{move || count.get()}</span></h3>
        <div class="ed-content steps-wrap">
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
        </section>
    }
}

/// Change the pattern being edited; nothing if it isn't one.
fn update_pattern(edit: RwSignal<Option<Edit>>, f: impl FnOnce(&mut Pattern)) {
    edit.update(|e| {
        if let Some(Edit { draft: Draft::Pattern { pattern }, .. }) = e {
            f(pattern);
        }
    })
}

/// Read from the pattern being edited, or the default if there is none.
fn pattern_value<T: Default>(edit: RwSignal<Option<Edit>>, f: impl FnOnce(&Pattern) -> T) -> T {
    edit.with(|e| match e {
        Some(Edit { draft: Draft::Pattern { pattern }, .. }) => f(pattern),
        _ => T::default(),
    })
}

/// A pattern's lap colour `i`, or its background for None.
fn color_slot(p: &Pattern, slot: Option<usize>) -> Option<&PatternColor> {
    slot.map_or(p.background.as_ref(), |i| p.colors.get(i))
}

fn color_slot_mut(p: &mut Pattern, slot: Option<usize>) -> Option<&mut PatternColor> {
    match slot {
        Some(i) => p.colors.get_mut(i),
        None => p.background.as_mut(),
    }
}

/// CSS colour of a mix: the emitters' colours added up, so the swatch looks roughly like the light.
fn mix_css(mix: &std::collections::BTreeMap<String, u8>, emitters: &[(String, String)]) -> String {
    let mut rgb = [0f64; 3];
    for (name, hex) in emitters {
        let v = f64::from(mix.get(name).copied().unwrap_or(0)) / 255.0;
        for (i, part) in rgb.iter_mut().enumerate() {
            *part += v * f64::from(u8::from_str_radix(hex.get(1 + 2 * i..3 + 2 * i).unwrap_or("0"), 16).unwrap_or(0));
        }
    }
    let [r, g, b] = rgb.map(|p| p.min(255.0).round() as u8);
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// A time of the pattern being edited, in seconds, as a slider field; kept at 0 or more.
fn pattern_time(
    edit: RwSignal<Option<Edit>>,
    label: &'static str,
    scale: Scale,
    get: fn(&Pattern) -> f64,
    set: fn(&mut Pattern, f64),
) -> impl IntoView {
    let value = Signal::derive(move || pattern_value(edit, get));
    let on_change = Callback::new(move |v: f64| update_pattern(edit, |p| set(p, v.max(0.0))));
    view! { <SliderField label=label scale=scale value=value on_change=on_change /> }
}

/// Pattern editor part: the row of fixtures in order, the colours (one per lap) as mixes of the colour channels the
/// patch has, and how the block runs.
#[component]
fn PatternEditor(edit: RwSignal<Option<Edit>>, fixtures: RwSignal<Vec<Fixture>>) -> impl IntoView {
    // every colour channel name in the patch, first seen first, with its light colour
    let emitters = Memo::new(move |_| {
        let mut out: Vec<(String, String)> = Vec::new();
        fixtures.with(|f| {
            for c in f.iter().flat_map(|f| &f.channels) {
                if let ChannelKind::Color { color } = &c.kind
                    && !out.iter().any(|(n, _)| *n == c.name)
                {
                    out.push((c.name.clone(), color.clone()));
                }
            }
        });
        out
    });
    // Memo: colour cards are rebuilt only when colours are added or removed, so a field keeps focus while typing
    let colors = Memo::new(move |_| pattern_value(edit, |p| p.colors.len()));
    let has_background = Memo::new(move |_| pattern_value(edit, |p| p.background.is_some()));
    // `slot`: a lap colour by index, or None for the background
    let color_card = move |slot: Option<usize>| {
        let what = slot.map_or("Background".to_owned(), |i| format!("Colour {}", i + 1));
        let mix = move || pattern_value(edit, |p| color_slot(p, slot).map(|c| c.mix.clone()).unwrap_or_default());
        let swatch = move || format!("background: {}", emitters.with(|e| mix_css(&mix(), e)));
        let sliders = move || {
            emitters
                .get()
                .into_iter()
                .map(|(name, hex)| {
                    let n = name.clone();
                    let value = Signal::derive(move || mix().get(&n).copied().unwrap_or(0));
                    let set = {
                        let name = name.clone();
                        move |ev| {
                            let v: u8 = event_target_value(&ev).parse().unwrap_or(0);
                            update_pattern(edit, |p| {
                                if let Some(c) = color_slot_mut(p, slot) {
                                    if v == 0 { c.mix.remove(&name) } else { c.mix.insert(name.clone(), v) };
                                }
                            })
                        }
                    };
                    view! {
                        <label class="emitter" style=format!("--c: {hex}")>
                            <span>{name.clone()}</span>
                            <input type="range" min="0" max="255" prop:value=move || value.get().to_string() on:input=set />
                            <span class="count">{value}</span>
                        </label>
                    }
                })
                .collect_view()
        };
        view! {
            <div class="step color-card">
                <div class="step-head">
                    <span class="step-no">{slot.map(|i| i + 1)}</span>
                    <span class="swatch" style=swatch></span>
                    <span class="spacer"></span>
                    <button
                        class="link danger"
                        title="Remove"
                        aria-label=format!("{what}: remove")
                        // a pattern needs at least one colour; the background can always go
                        disabled=move || slot.is_some() && colors.get() <= 1
                        on:click=move |_| update_pattern(edit, |p| match slot {
                            Some(i) => _ = p.colors.remove(i),
                            None => p.background = None,
                        })
                    >
                        "✕"
                    </button>
                </div>
                <div class="emitters">{sliders}</div>
            </div>
        }
    };
    // a new colour starts empty (all channels 0)
    let add_color = move |_: MouseEvent| {
        update_pattern(edit, |p| p.colors.push(PatternColor { mix: Default::default() }))
    };
    let direction = move || pattern_value(edit, |p| p.direction);

    view! {
        <FixturePicker edit=edit fixtures=fixtures />
        <section class="ed-section">
        <h3>"Run"</h3>
        <div class="ed-content">
            <div class="run-settings">
                <label>
                    "Direction"
                    <select on:change=move |ev| {
                        let d = match event_target_value(&ev).as_str() {
                            "backward" => Direction::Backward,
                            "bounce" => Direction::Bounce,
                            _ => Direction::Forward,
                        };
                        update_pattern(edit, |p| p.direction = d);
                    }>
                        <option value="forward" selected=move || direction() == Direction::Forward>"Forward"</option>
                        <option value="backward" selected=move || direction() == Direction::Backward>"Backward"</option>
                        <option value="bounce" selected=move || direction() == Direction::Bounce>"Bounce"</option>
                    </select>
                </label>
            </div>
            <div class="sliders">
                <SliderField
                    label="Lit"
                    scale=Signal::derive(move || Scale::Whole(1.0, pattern_value(edit, |p| p.fixtures.len()).max(1) as f64))
                    value=Signal::derive(move || f64::from(pattern_value(edit, |p| p.lit)))
                    on_change=Callback::new(move |v: f64| {
                        update_pattern(edit, |p| p.lit = v.round().clamp(1.0, p.fixtures.len().max(1) as f64) as u16)
                    })
                />
                {pattern_time(edit, "Fade in s", Scale::Seconds(30.0), |p| p.fade_in, |p, v| p.fade_in = v)}
                {pattern_time(edit, "Hold s", Scale::Seconds(30.0), |p| p.hold, |p, v| p.hold = v)}
                {pattern_time(edit, "Fade out s", Scale::Seconds(30.0), |p| p.fade_out, |p, v| p.fade_out = v)}
                {pattern_time(edit, "Wait s", Scale::Seconds(60.0), |p| p.wait, |p, v| p.wait = v)}
                {speed_field(edit)}
            </div>
        </div>
        </section>
        <section class="ed-section">
        <h3>"Colours " <span class="count">{move || colors.get()}</span></h3>
        <div class="ed-content steps-wrap">
            <div class="steps">
                {move || (0..colors.get()).map(|i| color_card(Some(i))).collect_view()}
                <button class="step step-add" on:click=add_color>
                    "+ colour"
                </button>
            </div>
            <p class="hint">
                "Each position fades in, holds and fades out; Wait counts from when it starts fading out until the next one starts: 0 = they cross over, as long as Fade out = one after the other, longer = a pause. Each lap in the next colour."
            </p>
        </div>
        </section>
        <section class="ed-section">
        <h3>"Background"</h3>
        <div class="ed-content steps-wrap">
            {move || {
                if has_background.get() {
                    view! { <div class="steps">{color_card(None)}</div> }.into_any()
                } else {
                    view! {
                        <div class="chips">
                            <button
                                class="chip chip-add"
                                on:click=move |_| update_pattern(edit, |p| {
                                    p.background = Some(PatternColor { mix: Default::default() })
                                })
                            >
                                "+ Background"
                            </button>
                            <span class="hint">"None: fixtures the block isn't on stay dark."</span>
                        </div>
                    }
                        .into_any()
                }
            }}
        </div>
        </section>
    }
}

/// One function in the bar, the same for every type: type tag and name on top, then the same vertical fader as the
/// channels; it is changed or deleted in the Functions view.
#[component]
fn FunctionStrip(function: Function, levels: RwSignal<Levels>, edit: RwSignal<Option<Edit>>) -> impl IntoView {
    let name = function.name().to_owned();
    let kind = function.kind();
    let draft = Draft::of(&function);
    let details = match &draft {
        Draft::Scene { fixtures } => format!("Fixtures: {}", fixtures.iter().cloned().collect::<Vec<_>>().join(", ")),
        Draft::Chaser { steps, .. } => format!("Steps: {}", steps.iter().map(|s| s.scene.as_str()).collect::<Vec<_>>().join(" → ")),
        Draft::Pattern { pattern: p } => format!(
            "Fixtures: {}\nColours: {}",
            p.fixtures.join(" → "),
            p.colors.len()
        ),
    };
    let is_editing = {
        let name = name.clone();
        Memo::new(move |_| edit.with(|e| e.as_ref().is_some_and(|e| e.original.as_deref() == Some(name.as_str()))))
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

    view! {
        <div class="function-strip" class:editing=move || is_editing.get() title=details>
            <span class="kind">{kind}</span>
            <span class="function-name">{name.clone()}</span>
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

/// Change the Show panel, here and on the server (which checks and saves it).
fn edit_panel(panel: RwSignal<Panel>, f: impl FnOnce(&mut Panel)) {
    panel.update(f);
    send(&ClientMsg::PanelSet { panel: panel.get_untracked() });
}

/// CSS grid placement of an area.
fn area_style(a: Area) -> String {
    format!("grid-column: {} / span {}; grid-row: {} / span {}", a.x + 1, a.w, a.y + 1, a.h)
}

/// Size of a (square) grid cell and the gap between cells, in px; the drag maths needs them, the grid gets them from
/// here.
const CELL_PX: f64 = 110.0;
const GAP_PX: f64 = 12.0;

/// A widget that can't play: its function (or one of a solo group's) is gone or was never picked.
fn missing_function(widget: &Widget, functions: &[Function]) -> bool {
    let gone = |name: &str| !functions.iter().any(|f| f.name() == name);
    match widget {
        Widget::Button { function, .. } | Widget::Fader { function, .. } => gone(function),
        Widget::Solo { buttons, .. } => buttons.iter().any(|b| gone(&b.function)),
    }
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

/// A widget being dragged: which one, where it would land, and whether it can.
#[derive(Clone, Copy, PartialEq)]
struct Drag {
    widget: usize,
    target: Area,
    fits: bool,
}

/// While `editing` ("Edit show" in the header) the cells show, every widget can be dragged to another place and has
/// ✎ for its settings (in a dialog) and ✕, and a bar to add widgets and size the grid appears; edits are saved right
/// away.
/// drag it to another place, and a bar to add widgets and set the columns appears; edits are saved right away.
#[component]
fn Show(store: Store, editing: RwSignal<bool>) -> impl IntoView {
    let Store { functions, levels, panel, .. } = store;
    let first = move || functions.with_untracked(|f| f.first().map(|f| f.name().to_owned()).unwrap_or_default());
    let at = Cell { x: 0, y: 0 }; // placed by `Panel::add`
    // the widget whose settings are open (its ✎), in a dialog over the grid
    let selected = RwSignal::new(None::<usize>);
    Effect::new(move |_| {
        if !editing.get() {
            selected.set(None);
        }
    });
    // a new widget goes to the first free place and its settings open, to set it up right away; a full grid says so
    let add = move |w: Widget| {
        let mut trial = panel.get_untracked();
        if !trial.add(w) {
            return alert("No free place for it: add rows or columns, or make widgets smaller.");
        }
        edit_panel(panel, |p| *p = trial);
        selected.set(panel.with_untracked(|p| p.widgets.len().checked_sub(1)));
    };
    let columns = Memo::new(move |_| panel.with(|p| p.columns));
    let rows = Memo::new(move |_| panel.with(|p| p.rows));
    // one column or row more or fewer; a smaller grid its widgets don't all fit into is refused, with a word why
    let resize_grid = move |dc: i32, dr: i32| {
        let mut trial = panel.get_untracked();
        let (c, r) = (i32::from(trial.columns) + dc, i32::from(trial.rows) + dr);
        if !trial.resize_grid(c.max(1) as u16, r.max(1) as u16) {
            return alert("The widgets don't fit into a smaller grid: move, shrink or remove some first.");
        }
        edit_panel(panel, |p| *p = trial);
    };
    let grid_stepper = move |name: &'static str, value: Memo<u16>, dc: i32, dr: i32| {
        view! {
            <span class="stepper">
                {name}
                <button
                    class="btn"
                    aria-label=format!("{name}: one less")
                    disabled=move || value.get() <= 1
                    on:click=move |_| resize_grid(-dc, -dr)
                >
                    "−"
                </button>
                <span class="count">{value}</span>
                <button
                    class="btn"
                    aria-label=format!("{name}: one more")
                    // braces: a bare `>` would end the tag inside view!
                    disabled={move || value.get() >= Panel::MAX}
                    on:click=move |_| resize_grid(dc, dr)
                >
                    "+"
                </button>
            </span>
        }
    };
    let grid = NodeRef::<leptos::html::Div>::new();
    let drag = RwSignal::new(None::<Drag>);
    let remove = move |i: usize| {
        edit_panel(panel, |p| {
            p.widgets.remove(i);
        });
        selected.update(|s| {
            *s = match *s {
                Some(j) if j == i => None,
                Some(j) if j > i => Some(j - 1),
                s => s,
            }
        });
    };

    // the cell under the pointer: cells are CELL_PX square, GAP_PX between them; the grid may be scrolled sideways
    let cell_at = move |ev: &PointerEvent| {
        let el = grid.get_untracked()?;
        let rect = el.get_bounding_client_rect();
        let cols = f64::from(panel.with_untracked(|p| p.columns));
        let col = (f64::from(ev.client_x()) - rect.left() + f64::from(el.scroll_left())) / (CELL_PX + GAP_PX);
        let row = (f64::from(ev.client_y()) - rect.top()) / (CELL_PX + GAP_PX);
        Some((col.floor().clamp(0.0, cols - 1.0) as u16, row.floor().max(0.0) as u16))
    };
    // pressing a widget starts dragging it
    let drag_start = move |i: usize, ev: PointerEvent| {
        ev.prevent_default();
        // keep getting the moves when the pointer leaves the widget
        if let Some(el) = ev.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) {
            let _ = el.set_pointer_capture(ev.pointer_id());
        }
        // gone if another desk just removed it
        let Some(target) = panel.with_untracked(|p| p.widgets.get(i).map(Widget::area)) else { return };
        drag.set(Some(Drag { widget: i, target, fits: true }));
    };
    let drag_move = move |ev: PointerEvent| {
        let (Some(d), Some((x, y))) = (drag.get_untracked(), cell_at(&ev)) else { return };
        // pulled in at the right and the bottom, as `move_to` does
        let Some((target, fits)) = panel.with_untracked(|p| {
            let w = p.widgets.get(d.widget)?.area();
            let mut trial = p.clone();
            let fits = trial.move_to(d.widget, x, y);
            Some((Area { x: x.min(p.columns.saturating_sub(w.w)), y: y.min(p.rows.saturating_sub(w.h)), ..w }, fits))
        }) else {
            return;
        };
        if (target, fits) != (d.target, d.fits) {
            drag.set(Some(Drag { target, fits, ..d }));
        }
    };
    let drag_end = move |_: PointerEvent| {
        // a press without moving is no move: nothing to save
        if let Some(d) = drag.get_untracked()
            && d.fits
            && panel.with_untracked(|p| p.widgets.get(d.widget).map(Widget::area)) != Some(d.target)
        {
            edit_panel(panel, |p| {
                p.move_to(d.widget, d.target.x, d.target.y);
            });
        }
        drag.set(None);
    };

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
                                        at,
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
                                    on:click=move |_| add(Widget::Fader { at, label: String::new(), function: first() })
                                >
                                    "+ Fader"
                                </button>
                                <button
                                    class="btn"
                                    on:click=move |_| add(Widget::Solo { at, label: String::new(), buttons: Vec::new() })
                                >
                                    "+ Solo group"
                                </button>
                                {grid_stepper("Columns", columns, 1, 0)}
                                {grid_stepper("Rows", rows, 0, 1)}
                                <span class="spacer"></span>
                                <button
                                    class="btn delete"
                                    title="Remove every widget from the show"
                                    disabled=move || panel.with(|p| p.widgets.is_empty())
                                    on:click=move |_| {
                                        if confirm("Remove the whole show?") {
                                            edit_panel(panel, |p| p.widgets.clear());
                                            selected.set(None);
                                        }
                                    }
                                >
                                    "Clear show"
                                </button>
                            </div>
                        }
                    })
            }}

            <div
                class="panel"
                class:editing=move || editing.get()
                node_ref=grid
                style=move || {
                    format!(
                        "grid-template-columns: repeat({}, {CELL_PX}px); grid-template-rows: repeat({}, {CELL_PX}px); gap: {GAP_PX}px",
                        columns.get(),
                        rows.get()
                    )
                }
            >
                // editing: the cells, to see where things can go
                {move || {
                    editing
                        .get()
                        .then(|| {
                            let (cols, rows) = panel.with(|p| (p.columns, p.rows));
                            (0..rows)
                                .flat_map(|y| (0..cols).map(move |x| Area { x, y, w: 1, h: 1 }))
                                .map(|a| view! { <div class="cell" style=area_style(a)></div> })
                                .collect_view()
                        })
                }}
                {move || {
                    let editing = editing.get();
                    panel
                        .get()
                        .widgets
                        .into_iter()
                        .enumerate()
                        .map(|(i, widget)| {
                            let style = area_style(widget.area());
                            if editing {
                                let (kind, name) = match &widget {
                                    Widget::Button { label, function, .. } => ("Button", shown(label, function)),
                                    Widget::Fader { label, function, .. } => ("Fader", shown(label, function)),
                                    Widget::Solo { label, buttons, .. } => ("Solo group", if label.is_empty() { format!("{} buttons", buttons.len()) } else { label.clone() }),
                                };
                                let label = format!("{kind} {name}: settings");
                                let missing = {
                                    let widget = widget.clone();
                                    move || functions.with(|f| missing_function(&widget, f))
                                };
                                view! {
                                    <div class="slot" style=style class:dragged=move || drag.with(|d| d.is_some_and(|d| d.widget == i))>
                                        // how it looks when playing, but nothing on it reacts while editing
                                        <div class="widget-preview" inert=true>
                                            <WidgetView widget=widget levels=levels functions=functions />
                                        </div>
                                        // on top: drag it anywhere on it; ✎ opens its settings, ✕ removes it; ⚠ if it can't play
                                        <div
                                            class="widget-overlay"
                                            class:selected=move || selected.get() == Some(i)
                                            on:pointerdown=move |ev| drag_start(i, ev)
                                            on:pointermove=drag_move
                                            on:pointerup=drag_end
                                            on:pointercancel=move |_| drag.set(None)
                                        >
                                            {move || {
                                                missing()
                                                    .then(|| view! { <span class="warn" title="Its function is missing: it won't play">"⚠"</span> })
                                            }}
                                            // a press on these is not the start of a drag
                                            <div class="widget-actions" on:pointerdown=|ev| ev.stop_propagation()>
                                                <button title="Settings" aria-label=label on:click=move |_| selected.set(Some(i))>
                                                    "✎"
                                                </button>
                                                <button class="remove" title="Remove" aria-label="Remove" on:click=move |_| remove(i)>
                                                    "✕"
                                                </button>
                                            </div>
                                        </div>
                                    </div>
                                }
                                    .into_any()
                            } else {
                                view! {
                                    <div class="slot" style=style>
                                        <WidgetView widget=widget levels=levels functions=functions />
                                    </div>
                                }
                                    .into_any()
                            }
                        })
                        .collect_view()
                }}
                // where a dragged widget would land: green if it can, red if not
                {move || {
                    drag.get().map(|d| {
                        // a faint copy of the widget, to see what lands where
                        let widget = panel.with_untracked(|p| p.widgets.get(d.widget).cloned());
                        view! {
                            <div class="drop" class:refused=!d.fits style=area_style(d.target)>
                                {widget.map(|w| view! { <div class="widget-preview" inert=true><WidgetView widget=w levels=levels functions=functions /></div> })}
                            </div>
                        }
                    })
                }}
            </div>
            // the settings of the widget whose ✎ was tapped, over everything; Close or a tap outside closes them
            {move || {
                selected
                    .get()
                    .and_then(|i| panel.with(|p| p.widgets.get(i).cloned().map(|w| (i, w))))
                    .map(|(i, widget)| {
                        view! {
                            <div class="dialog-backdrop" on:click=move |_| selected.set(None)>
                                <div class="dialog" role="dialog" aria-modal="true" on:click=|ev| ev.stop_propagation()>
                                    <WidgetEditor i=i widget=widget panel=panel functions=functions />
                                    <div class="dialog-actions">
                                        <button class="btn primary" on:click=move |_| selected.set(None)>
                                            "Close"
                                        </button>
                                    </div>
                                </div>
                            </div>
                        }
                    })
            }}
            {move || {
                panel
                    .with(|p| p.widgets.is_empty())
                    .then(|| view! { <p class="hint">"The show is empty: \"Edit show\" adds buttons and faders."</p> })
            }}
        </main>
    }
}

/// A widget to play with.
#[component]
fn WidgetView(widget: Widget, levels: RwSignal<Levels>, functions: RwSignal<Vec<Function>>) -> impl IntoView {
    match widget {
        Widget::Button { label, function, flash, color, .. } => {
            view! { <PlayButton label=label function=function flash=flash color=color levels=levels functions=functions /> }
                .into_any()
        }
        Widget::Fader { label, function, .. } => {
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
        Widget::Solo { label, buttons, .. } => {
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

/// A widget's settings while editing the panel, beside the grid: label, function and the type's own options.
/// Moving and removing are on its card in the grid.
#[component]
fn WidgetEditor(i: usize, widget: Widget, panel: RwSignal<Panel>, functions: RwSignal<Vec<Function>>) -> impl IntoView {
    let change = move |f: WidgetChange| {
        edit_panel(panel, |p| {
            if let Some(w) = p.widgets.get_mut(i) {
                f(w);
            }
        })
    };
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
        <div class="widget-edit">
            <h3>{kind}</h3>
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

#[cfg(test)]
mod tests {
    use super::Scale;

    #[test]
    fn scales_are_fine_low_coarse_high_and_round_trip() {
        let s = Scale::Seconds(30.0);
        assert_eq!(s.value(0.0), 0.0);
        assert_eq!(s.value(0.25), 1.9); // a quarter of the way: about 2 s (1.875, rounded to 0.1 s)
        assert_eq!(s.value(0.1), 0.3); // fine steps down low
        assert_eq!(s.value(1.0), 30.0);
        assert_eq!(s.value(s.position(7.5)), 7.5); // the slider lands back on a value it shows
        assert_eq!(s.position(45.0), 1.0); // beyond the range: pinned at the end

        let speed = Scale::Log(0.1, 10.0);
        assert_eq!(speed.value(0.5), 1.0); // as programmed in the middle
        assert_eq!(speed.value(0.0), 0.1);
        assert_eq!(speed.value(1.0), 10.0);
        assert_eq!(speed.value(0.75), 3.15); // 3.162…, in steps of 0.05
        assert_eq!(speed.position(0.01), 0.0); // typed below the range: pinned at the start

        let lit = Scale::Whole(1.0, 8.0);
        assert_eq!(lit.value(0.5), 5.0); // 4.5 rounds up
        assert_eq!(Scale::Whole(1.0, 1.0).position(1.0), 0.0); // one fixture: no division by zero
    }
}
