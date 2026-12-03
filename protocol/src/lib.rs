//! WebSocket messages shared by server and UI, so a protocol mismatch is a compile error.
//! Channels are 0-based (0..512) on the wire; the UI shows them 1-based.

use serde::{Deserialize, Serialize};

pub const UNIVERSE: usize = 512;

/// Browser -> server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ClientMsg {
    Set { ch: u16, v: u8 },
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

/// Server -> browser.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ServerMsg {
    /// Whole universe plus the patch, sent on connect (and after a client fell behind).
    Full { values: Vec<u8>, fixtures: Vec<Fixture> },
    Ch { ch: u16, v: u8 },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_format() {
        let json = serde_json::to_string(&ClientMsg::Set { ch: 3, v: 255 }).unwrap();
        assert_eq!(json, r#"{"t":"set","ch":3,"v":255}"#);
        assert_eq!(
            serde_json::from_str::<ServerMsg>(r#"{"t":"full","values":[1,2],"fixtures":[]}"#).unwrap(),
            ServerMsg::Full { values: vec![1, 2], fixtures: vec![] }
        );
    }
}
