//! WebSocket messages and the types they carry, shared by server and UI so a mismatch is a compile error.
//! Channels are 0-based (0..512) on the wire; the UI shows them 1-based.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub const UNIVERSE: usize = 512;

/// Browser -> server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ClientMsg {
    /// Set a fader.
    Set { ch: u16, v: u8 },
    /// All faders to 0.
    Clear,
    /// Store the current fader values of these fixtures as a scene; overwrites a scene of that name.
    SceneRecord { name: String, fixtures: Vec<String> },
    /// Store a chaser; overwrites a chaser of that name.
    ChaserRecord { name: String, steps: Vec<Step>, speed: f64 },
    /// Store a pattern; overwrites a pattern of that name.
    PatternRecord { name: String, pattern: Pattern },
    /// Any function: how strongly it plays, 0 = off.
    FunctionLevel { name: String, level: u8 },
    /// Start editing: the faders are remembered, then an existing function's values go onto them (None: a new
    /// function). Saving is a record, e.g. SceneRecord, followed by EditEnd.
    EditStart { function: Option<String> },
    /// Editing done (after the record on save): faders back to before EditStart.
    EditEnd,
    FunctionDelete { name: String },
    /// Delete every function; Show widgets that use them stay and do nothing.
    FunctionsClear,
    /// Rename a function; chaser steps and panel widgets that use it follow.
    FunctionRename { from: String, to: String },
    /// Grand master: scales the whole output, 255 = full.
    Master { level: u8 },
    /// Output dark while on; nothing else changes, so off brings the same look back.
    Blackout { on: bool },
    /// Replace the Show panel (sent whole on every edit; it is small).
    PanelSet { panel: Panel },
    /// Name the project.
    ProjectName { name: String },
}

/// One control on the Show panel, at its place on the grid; its size comes with its type. Widgets refer to functions
/// by name; one whose function is gone stays and does nothing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Widget {
    /// Plays a function at full: tap on/off, or with `flash` only while held.
    Button {
        at: Cell,
        /// Shown instead of the function name when not empty.
        label: String,
        function: String,
        flash: bool,
        /// CSS colour, e.g. "#3b82f6".
        color: String,
    },
    /// A function's level.
    Fader { at: Cell, label: String, function: String },
    /// Buttons of which only one plays: pressing one turns the others off.
    Solo { at: Cell, label: String, buttons: Vec<SoloButton> },
}

impl Widget {
    /// Where it sits and how much it covers.
    pub fn area(&self) -> Area {
        let (w, h) = self.size();
        let at = self.at();
        Area { x: at.x, y: at.y, w, h }
    }

    pub fn at(&self) -> Cell {
        match self {
            Widget::Button { at, .. } | Widget::Fader { at, .. } | Widget::Solo { at, .. } => *at,
        }
    }

    pub fn at_mut(&mut self) -> &mut Cell {
        match self {
            Widget::Button { at, .. } | Widget::Fader { at, .. } | Widget::Solo { at, .. } => at,
        }
    }

    /// Width and height in cells, fixed per type: a button one cell, a fader two high, a solo group three wide.
    pub fn size(&self) -> (u16, u16) {
        match self {
            Widget::Button { .. } => (1, 1),
            Widget::Fader { .. } => (1, 2),
            Widget::Solo { .. } => (3, 1),
        }
    }
}

/// A widget's place on the Show grid: its top left cell, column `x` and row `y` (0-based).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cell {
    pub x: u16,
    pub y: u16,
}

/// Cells covered on the grid: from column `x` and row `y`, `w` columns wide, `h` rows high.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Area {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
}

impl Area {
    // u32: places come from clients, and x + w must not wrap
    fn right(&self) -> u32 {
        u32::from(self.x) + u32::from(self.w)
    }

    fn bottom(&self) -> u32 {
        u32::from(self.y) + u32::from(self.h)
    }

    /// Entirely within a grid of `columns` × `rows`.
    pub fn inside(&self, columns: u16, rows: u16) -> bool {
        self.right() <= u32::from(columns) && self.bottom() <= u32::from(rows)
    }

    pub fn overlaps(&self, other: &Area) -> bool {
        u32::from(self.x) < other.right()
            && u32::from(other.x) < self.right()
            && u32::from(self.y) < other.bottom()
            && u32::from(other.y) < self.bottom()
    }
}

/// The Show page: a grid of `columns` equal columns and `rows` rows, the same in edit and play mode; empty cells
/// stay empty. Widgets never overlap and never stick out.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Panel {
    pub columns: u16,
    pub rows: u16,
    pub widgets: Vec<Widget>,
}

impl Panel {
    /// Size of a new show.
    pub const COLUMNS: u16 = 14;
    pub const ROWS: u16 = 7;
    /// Most columns or rows a show can have.
    pub const MAX: u16 = 24;

    pub fn new() -> Self {
        Panel { columns: Self::COLUMNS, rows: Self::ROWS, widgets: Vec::new() }
    }

    /// `area` is at least one cell, inside the grid and overlaps none of the widgets except widget `except`.
    pub fn fits(&self, area: Area, except: Option<usize>) -> bool {
        area.w >= 1
            && area.h >= 1
            && area.inside(self.columns, self.rows)
            && !self.widgets.iter().enumerate().any(|(j, w)| Some(j) != except && w.area().overlaps(&area))
    }

    /// The first free place for a `w`×`h` widget, row by row from the top left; None if there is none.
    pub fn free_spot(&self, w: u16, h: u16) -> Option<Cell> {
        (0..=self.rows.saturating_sub(h))
            .flat_map(|y| (0..=self.columns.saturating_sub(w)).map(move |x| Area { x, y, w, h }))
            .find(|a| self.fits(*a, None))
            .map(|a| Cell { x: a.x, y: a.y })
    }

    /// Add `widget` at the first free place for its size; false, and nothing changes, if there is none.
    pub fn add(&mut self, mut widget: Widget) -> bool {
        let (w, h) = widget.size();
        let Some(at) = self.free_spot(w, h) else { return false };
        *widget.at_mut() = at;
        self.widgets.push(widget);
        true
    }

    /// Move widget `i` to column `x`, row `y`, pulled in from the right and the bottom so it stays inside. Onto
    /// exactly one other widget that fits where `i` was, the two swap places. False, and nothing changes, if it
    /// can't go there.
    pub fn move_to(&mut self, i: usize, x: u16, y: u16) -> bool {
        let Some(old) = self.widgets.get(i).map(Widget::area) else { return false };
        let target =
            Area { x: x.min(self.columns.saturating_sub(old.w)), y: y.min(self.rows.saturating_sub(old.h)), ..old };
        let to = Cell { x: target.x, y: target.y };
        if self.fits(target, Some(i)) {
            *self.widgets[i].at_mut() = to;
            return true;
        }
        let hit: Vec<usize> =
            (0..self.widgets.len()).filter(|&j| j != i && self.widgets[j].area().overlaps(&target)).collect();
        let [j] = hit[..] else { return false };
        let mut trial = self.clone();
        *trial.widgets[i].at_mut() = to;
        *trial.widgets[j].at_mut() = Cell { x: old.x, y: old.y };
        if trial.check().is_err() {
            return false;
        }
        *self = trial;
        true
    }

    /// Change the grid's size (each 1 to `MAX`); widgets that no longer fit move to the next free places. False,
    /// and nothing changes, if they can't all be placed.
    pub fn resize_grid(&mut self, columns: u16, rows: u16) -> bool {
        let mut trial = Panel { columns: columns.clamp(1, Self::MAX), rows: rows.clamp(1, Self::MAX), widgets: Vec::new() };
        let (stay, moving): (Vec<Widget>, Vec<Widget>) =
            self.widgets.iter().cloned().partition(|w| w.area().inside(trial.columns, trial.rows));
        trial.widgets = stay;
        for mut widget in moving {
            let (w, h) = widget.size();
            let Some(at) = trial.free_spot(w, h) else { return false };
            *widget.at_mut() = at;
            trial.widgets.push(widget);
        }
        *self = trial;
        true
    }

    /// What the server accepts: 1 to `MAX` columns and rows, every widget at least one cell, inside the grid and
    /// overlapping no other.
    pub fn check(&self) -> Result<(), String> {
        if !(1..=Self::MAX).contains(&self.columns) || !(1..=Self::MAX).contains(&self.rows) {
            return Err(format!("columns and rows must be 1 to {}", Self::MAX));
        }
        for (i, w) in self.widgets.iter().enumerate() {
            let a = w.area();
            if a.w == 0 || a.h == 0 || !a.inside(self.columns, self.rows) {
                return Err(format!("widget {} at {a:?} doesn't fit {}×{}", i + 1, self.columns, self.rows));
            }
            if let Some(j) = self.widgets[..i].iter().position(|o| o.area().overlaps(&a)) {
                return Err(format!("widgets {} and {} overlap", j + 1, i + 1));
            }
        }
        Ok(())
    }
}

impl Default for Panel {
    fn default() -> Self {
        Self::new()
    }
}

/// A button in a solo group; always toggles.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SoloButton {
    pub label: String,
    pub function: String,
    pub color: String,
}

/// A patched fixture: a fixture file placed at an address by the project.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Fixture {
    /// Name from the project, e.g. "LED 1".
    pub name: String,
    /// Name from the fixture file, e.g. "Marslite LED 8ch".
    pub model: String,
    /// First DMX channel, 1-based as printed on the fixture.
    pub address: u16,
    /// Channels in order; channel i is at DMX address `address + i`.
    pub channels: Vec<Channel>,
}

/// One channel of a fixture, as its fixture file describes it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Channel {
    /// Unique in the fixture; scenes refer to the channel by it.
    pub name: String,
    #[serde(flatten)]
    pub kind: ChannelKind,
    /// What "Clear faders" sets it to, e.g. a strobe's "open".
    #[serde(default)]
    pub home: u8,
}

/// What a channel does, which decides how it behaves. Brightness channels (intensity, colour): the highest
/// value wins, they fade, and master and blackout scale them. Switch channels (everything else): the most
/// recent change wins and they snap to new values.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ChannelKind {
    /// Dimmer.
    Intensity,
    /// An emitter of one colour, e.g. red, white, amber or UV.
    Color {
        /// CSS colour of the light it gives, "#rrggbb".
        color: String,
    },
    Strobe,
    /// Built-in programs, sound mode, macros, operating mode.
    Effect,
    /// Anything else, e.g. an effect speed.
    Generic,
}

impl ChannelKind {
    /// Brightness (highest wins, fades, scaled by master) as opposed to switch channels.
    pub fn is_brightness(&self) -> bool {
        matches!(self, ChannelKind::Intensity | ChannelKind::Color { .. })
    }
}

/// Fixture name -> channel name -> value.
pub type SceneValues = BTreeMap<String, BTreeMap<String, u8>>;

/// Something that can play. Names are unique across all functions; other functions and
/// (later) the virtual console refer to them by name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Function {
    /// Static values.
    Scene {
        name: String,
        #[serde(default)]
        values: SceneValues,
    },
    /// Scenes one after another, looping while its level is above 0.
    Chaser {
        name: String,
        #[serde(default)]
        steps: Vec<Step>,
        /// How fast it runs: its times are divided by it, 1.0 = as programmed.
        speed: f64,
    },
    /// A moving pattern over a row of fixtures.
    Pattern { name: String, pattern: Pattern },
}

impl Function {
    pub fn name(&self) -> &str {
        match self {
            Function::Scene { name, .. } | Function::Chaser { name, .. } | Function::Pattern { name, .. } => name,
        }
    }

    /// Short type label for the UI.
    pub fn kind(&self) -> &'static str {
        match self {
            Function::Scene { .. } => "Scene",
            Function::Chaser { .. } => "Chaser",
            Function::Pattern { .. } => "Pattern",
        }
    }

    /// How fast it runs, 1.0 = as programmed; a scene doesn't run.
    pub fn speed(&self) -> f64 {
        match self {
            Function::Scene { .. } => 1.0,
            Function::Chaser { speed, .. } => *speed,
            Function::Pattern { pattern, .. } => pattern.speed,
        }
    }
}

/// One step of a chaser: a scene fades in, holds, and fades out while the next step fades in.
/// Times in seconds; a step lasts `fade_in + hold`, its fade out overlaps the next steps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    /// Name of a scene.
    pub scene: String,
    #[serde(default)]
    pub fade_in: f64,
    #[serde(default)]
    pub hold: f64,
    #[serde(default)]
    pub fade_out: f64,
}

/// A block of `lit` neighbouring fixtures running along `fixtures`, each lap in the next colour. At each position it
/// fades in, holds and fades out; `wait` after it started fading out, the next position starts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pattern {
    /// The row, in order.
    pub fixtures: Vec<String>,
    /// One per lap, in turn.
    pub colors: Vec<PatternColor>,
    pub lit: u16,
    /// Seconds a position comes up; 0 = hard.
    pub fade_in: f64,
    /// Seconds it then stays full.
    pub hold: f64,
    /// Seconds it then takes to go down; 0 = hard.
    pub fade_out: f64,
    /// Seconds from when a position starts going down until the next one starts coming up: 0 = they cross over,
    /// `fade_out` = one right after the other, more = a pause with only the background in between.
    pub wait: f64,
    pub direction: Direction,
    /// How fast it runs: its times are divided by it, 1.0 = as programmed.
    pub speed: f64,
    /// What the fixtures of the row show where the block isn't; fades blend between the two. None: dark there.
    #[serde(default)]
    pub background: Option<PatternColor>,
}

/// A colour that fits any fixture: colour-channel name -> value, e.g. {"Red": 255, "UV": 128}. A fixture shows the
/// channels it has; missing ones are off.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PatternColor {
    pub mix: BTreeMap<String, u8>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    #[default]
    Forward,
    Backward,
    /// There and back, staying inside the row.
    Bounce,
    /// Every fixture once per lap, in a new order each lap.
    Random,
}

/// Steps the server can play: at least one, times are finite and not negative, and the loop takes time.
pub fn check_steps(steps: &[Step]) -> Result<(), String> {
    if steps.is_empty() {
        return Err("no steps".into());
    }
    if let Some(s) = steps.iter().find(|s| [s.fade_in, s.hold, s.fade_out].iter().any(|t| !t.is_finite() || *t < 0.0)) {
        return Err(format!("step '{}': times must be 0 or more seconds", s.scene));
    }
    if steps.iter().map(|s| s.fade_in + s.hold).sum::<f64>() <= 0.0 {
        return Err("all steps take 0 seconds".into());
    }
    Ok(())
}

/// A speed the server can run: 1% to 10000% (0.01 to 100).
pub fn check_speed(speed: f64) -> Result<(), String> {
    if (0.01..=100.0).contains(&speed) { Ok(()) } else { Err(format!("speed {speed} must be 0.01 to 100 (1% to 10000%)")) }
}

/// A pattern the server can play; fixtures the patch doesn't have are skipped while it plays.
pub fn check_pattern(p: &Pattern) -> Result<(), String> {
    if p.fixtures.is_empty() {
        return Err("no fixtures".into());
    }
    if p.colors.is_empty() {
        return Err("no colours".into());
    }
    if p.lit == 0 || usize::from(p.lit) > p.fixtures.len() {
        return Err(format!("lit must be 1 to {}", p.fixtures.len()));
    }
    if [p.fade_in, p.hold, p.fade_out, p.wait].iter().any(|t| !t.is_finite() || *t < 0.0) {
        return Err("times must be 0 or more seconds".into());
    }
    if p.fade_in + p.hold + p.wait <= 0.0 {
        return Err("fade in, hold and wait are all 0: the block would never stay anywhere".into());
    }
    check_speed(p.speed)?;
    Ok(())
}

/// Function name -> level 0-255. Missing means 0 (off).
pub type Levels = BTreeMap<String, u8>;

/// Server -> browser.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ServerMsg {
    /// Everything, sent on connect (and after a client fell behind).
    Full {
        /// The project's name.
        name: String,
        values: Vec<u8>,
        output: Vec<u8>,
        fixtures: Vec<Fixture>,
        functions: Vec<Function>,
        levels: Levels,
        master: u8,
        blackout: bool,
        panel: Panel,
    },
    /// One fader changed.
    Ch { ch: u16, v: u8 },
    /// All faders (after Clear).
    Values { values: Vec<u8> },
    /// What goes out on the wire; sent a few times a second while it changes.
    Output { values: Vec<u8> },
    /// The function list changed (record/delete).
    Functions { functions: Vec<Function>, levels: Levels },
    Level { name: String, level: u8 },
    Master { level: u8 },
    Blackout { on: bool },
    /// The Show panel changed.
    Panel { panel: Panel },
    /// The project got another name.
    ProjectName { name: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_format() {
        let json = serde_json::to_string(&ClientMsg::Set { ch: 3, v: 255 }).unwrap();
        assert_eq!(json, r#"{"t":"set","ch":3,"v":255}"#);
        assert_eq!(serde_json::to_string(&ClientMsg::Clear).unwrap(), r#"{"t":"clear"}"#);
        let scene = Function::Scene { name: "s".into(), values: SceneValues::new() };
        assert_eq!(serde_json::to_string(&scene).unwrap(), r#"{"type":"scene","name":"s","values":{}}"#);
        assert_eq!(scene.name(), "s");
    }

    fn button() -> Widget {
        let at = Cell { x: 0, y: 0 };
        Widget::Button { at, label: String::new(), function: "f".into(), flash: false, color: String::new() }
    }

    fn fader() -> Widget {
        Widget::Fader { at: Cell { x: 0, y: 0 }, label: String::new(), function: "f".into() }
    }

    fn at(x: u16, y: u16, w: u16, h: u16) -> Area {
        Area { x, y, w, h }
    }

    #[test]
    fn new_widgets_take_the_first_free_place_until_the_grid_is_full() {
        let mut p = Panel { columns: 3, rows: 2, widgets: Vec::new() };
        assert!(p.add(button()));
        assert!(p.add(fader())); // 1×2
        assert!(p.add(button()));
        assert!(p.add(button())); // row 0 is full: next row, beside the fader
        let areas: Vec<Area> = p.widgets.iter().map(Widget::area).collect();
        assert_eq!(areas, [at(0, 0, 1, 1), at(1, 0, 1, 2), at(2, 0, 1, 1), at(0, 1, 1, 1)]);
        assert!(p.add(button())); // the last free cell
        assert!(!p.add(button())); // full: refused, nothing changes
        assert_eq!(p.widgets.len(), 5);
        p.check().unwrap();

        // bigger than the grid: no place
        assert_eq!(Panel { columns: 2, rows: 1, widgets: Vec::new() }.free_spot(3, 1), None);
    }

    #[test]
    fn moving_goes_to_free_places_swaps_with_one_and_refuses_the_rest() {
        let mut p = Panel { columns: 4, rows: 3, widgets: Vec::new() };
        p.add(button()); // 0: (0,0)
        p.add(fader()); // 1: (1,0) 1×2
        p.add(button()); // 2: (2,0)

        assert!(p.move_to(0, 3, 2)); // free cell
        assert_eq!(p.widgets[0].area(), at(3, 2, 1, 1));
        assert!(p.move_to(1, 9, 0)); // past the right edge: pulled in to the last column
        assert_eq!(p.widgets[1].area(), at(3, 0, 1, 2));
        assert!(p.move_to(2, 0, 9)); // past the bottom: pulled up to the last row
        assert_eq!(p.widgets[2].area(), at(0, 2, 1, 1));
        assert!(p.move_to(2, 2, 0));

        // onto one widget that fits where the mover was: they swap
        assert!(p.move_to(2, 3, 2));
        assert_eq!((p.widgets[2].area(), p.widgets[0].area()), (at(3, 2, 1, 1), at(2, 0, 1, 1)));
        // the fader onto a button: the button fits where the fader was, the fader fits where the button was
        assert!(p.move_to(1, 2, 0));
        assert_eq!(p.widgets[1].area(), at(2, 0, 1, 2));
        assert_eq!(p.widgets[0].area(), at(3, 0, 1, 1));
        p.check().unwrap();

        // onto two widgets at once: refused, nothing changes
        assert!(p.move_to(2, 3, 1)); // 2 under 0: (3,0) and (3,1) are taken now
        let before = p.clone();
        assert!(!p.move_to(1, 3, 0)); // the fader onto both
        assert_eq!(p, before);
        p.check().unwrap();
    }

    #[test]
    fn a_smaller_grid_moves_what_no_longer_fits_or_is_refused() {
        let mut p = Panel { columns: 4, rows: 2, widgets: Vec::new() };
        for _ in 0..4 {
            p.add(button()); // row 0
        }
        assert!(p.resize_grid(2, 2)); // (2,0) and (3,0) move to row 1
        p.check().unwrap();
        assert_eq!(p.widgets.len(), 4);
        assert!(p.widgets.iter().all(|w| w.area().x + w.area().w <= 2));
        let before = p.clone();
        assert!(!p.resize_grid(1, 2)); // 4 buttons in 2 cells: refused, nothing changes
        assert_eq!(p, before);
        assert!(p.resize_grid(0, 99)); // kept within 1 and MAX
        assert_eq!((p.columns, p.rows), (1, Panel::MAX));
        p.check().unwrap();
    }

    #[test]
    fn check_refuses_overlaps_and_widgets_outside() {
        let mut p = Panel { columns: 2, rows: 2, widgets: vec![button(), button()] };
        assert!(p.check().is_err()); // both at (0,0)
        *p.widgets[1].at_mut() = Cell { x: 2, y: 0 };
        assert!(p.check().is_err()); // sticks out on the right
        *p.widgets[1].at_mut() = Cell { x: 1, y: 2 };
        assert!(p.check().is_err()); // and at the bottom
        *p.widgets[1].at_mut() = Cell { x: u16::MAX, y: u16::MAX };
        assert!(p.check().is_err()); // so far out that x + w would wrap around to 0
        assert!(!p.widgets[0].area().overlaps(&p.widgets[1].area()));
        *p.widgets[1].at_mut() = Cell { x: 1, y: 0 };
        p.check().unwrap();
        assert!(Panel { columns: 0, rows: 1, widgets: Vec::new() }.check().is_err());
        assert!(Panel { columns: 1, rows: 0, widgets: Vec::new() }.check().is_err());
    }
}
