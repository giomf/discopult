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
    PanelSet { widgets: Vec<Widget> },
}

/// One control on the Show panel, in grid order. Widgets refer to functions by name; one whose function is
/// gone stays and does nothing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Widget {
    /// Plays a function at full: tap on/off, or with `flash` only while held.
    Button {
        /// Shown instead of the function name when not empty.
        #[serde(default)]
        label: String,
        function: String,
        #[serde(default)]
        flash: bool,
        /// CSS colour, e.g. "#3b82f6".
        #[serde(default)]
        color: String,
    },
    /// A function's level.
    Fader {
        #[serde(default)]
        label: String,
        function: String,
    },
    /// Buttons of which only one plays: pressing one turns the others off.
    Solo {
        #[serde(default)]
        label: String,
        #[serde(default)]
        buttons: Vec<SoloButton>,
    },
}

/// A button in a solo group; always toggles.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SoloButton {
    #[serde(default)]
    pub label: String,
    pub function: String,
    #[serde(default)]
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
}

/// Function name -> level 0-255. Missing means 0 (off).
pub type Levels = BTreeMap<String, u8>;

/// Server -> browser.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ServerMsg {
    /// Everything, sent on connect (and after a client fell behind).
    Full {
        values: Vec<u8>,
        output: Vec<u8>,
        fixtures: Vec<Fixture>,
        functions: Vec<Function>,
        levels: Levels,
        master: u8,
        blackout: bool,
        panel: Vec<Widget>,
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
    Panel { widgets: Vec<Widget> },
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
}
