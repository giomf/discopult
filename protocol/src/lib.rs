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
    ChaserRecord { name: String, steps: Vec<Step> },
    /// Any function: how strongly it plays, 0 = off.
    FunctionLevel { name: String, level: u8 },
    /// Start editing: the faders are remembered, then an existing function's values go onto them (None: a new
    /// function). Saving is a record, e.g. SceneRecord, followed by EditEnd.
    EditStart { function: Option<String> },
    /// Editing done (after the record on save): faders back to before EditStart.
    EditEnd,
    FunctionDelete { name: String },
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
    /// Channel names in order; channel i is at DMX address `address + i`.
    pub channels: Vec<String>,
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
    },
}

impl Function {
    pub fn name(&self) -> &str {
        match self {
            Function::Scene { name, .. } | Function::Chaser { name, .. } => name,
        }
    }

    /// Short type label for the UI.
    pub fn kind(&self) -> &'static str {
        match self {
            Function::Scene { .. } => "Scene",
            Function::Chaser { .. } => "Chaser",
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

/// Function name -> level 0-255. Missing means 0 (off).
pub type Levels = BTreeMap<String, u8>;

/// Server -> browser.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ServerMsg {
    /// Everything, sent on connect (and after a client fell behind).
    Full { values: Vec<u8>, output: Vec<u8>, fixtures: Vec<Fixture>, functions: Vec<Function>, levels: Levels },
    /// One fader changed.
    Ch { ch: u16, v: u8 },
    /// All faders (after Clear).
    Values { values: Vec<u8> },
    /// What goes out on the wire; sent a few times a second while it changes.
    Output { values: Vec<u8> },
    /// The function list changed (record/delete).
    Functions { functions: Vec<Function>, levels: Levels },
    Level { name: String, level: u8 },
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
