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

/// Server -> browser.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ServerMsg {
    /// Whole universe, sent on connect (and after a client fell behind).
    Full { values: Vec<u8> },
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
            serde_json::from_str::<ServerMsg>(r#"{"t":"full","values":[1,2]}"#).unwrap(),
            ServerMsg::Full { values: vec![1, 2] }
        );
    }
}
