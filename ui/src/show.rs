//! Show mode: the grid of buttons, faders and solo groups, and its editor.

use discopult_protocol::{Area, Cell, ClientMsg, Function, Levels, Panel, SoloButton, Widget};
use leptos::callback::{Callable, Callback};
use leptos::ev::{MouseEvent, PointerEvent};
use leptos::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::HtmlInputElement;

use crate::functions::set_level;
use crate::{Fader, Store, alert, confirm, send};

/// Change the Show panel, here and on the server (which checks and saves it).
fn edit_panel(panel: RwSignal<Panel>, f: impl FnOnce(&mut Panel)) {
    panel.update(f);
    send(&ClientMsg::PanelSet { panel: panel.get_untracked() });
}

/// CSS grid placement of an area.
fn area_style(a: Area) -> String {
    format!("grid-column: {} / span {}; grid-row: {} / span {}", a.x + 1, a.w, a.y + 1, a.h)
}

/// The gap between grid cells in px; the drag maths needs it, the grid gets it from here. The cells are square and
/// sized by the stylesheet to fit the window.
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
#[component]
pub(crate) fn Show(store: Store, editing: RwSignal<bool>) -> impl IntoView {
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

    // the cell under the pointer: the grid is `cols` square cells wide with GAP_PX between them, and may be scrolled sideways
    let cell_at = move |ev: &PointerEvent| {
        let el = grid.get_untracked()?;
        let rect = el.get_bounding_client_rect();
        let cols = f64::from(panel.with_untracked(|p| p.columns));
        let cell = (f64::from(el.scroll_width()) - (cols - 1.0) * GAP_PX) / cols;
        let col = (f64::from(ev.client_x()) - rect.left() + f64::from(el.scroll_left())) / (cell + GAP_PX);
        let row = (f64::from(ev.client_y()) - rect.top()) / (cell + GAP_PX);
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
                        "--cols: {}; --rows: {}; --gap: {GAP_PX}px",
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
