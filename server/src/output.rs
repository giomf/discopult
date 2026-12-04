//! Fixed-rate DMX output on its own thread; never waits on the web side.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::AppState;

/// Where DMX frames go. Implementations: UART (uart.rs), Offline. Art-Net/Enttec later.
pub trait DmxPort: fmt::Display + Send {
    /// Send one frame of up to 512 channels.
    fn write(&mut self, frame: &[u8]) -> anyhow::Result<()>;
}

/// Discards frames; for running without hardware.
pub struct Offline;

impl DmxPort for Offline {
    fn write(&mut self, _: &[u8]) -> anyhow::Result<()> {
        Ok(())
    }
}

impl fmt::Display for Offline {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "offline")
    }
}

/// 40 fps. A full UART frame takes ~23 ms on the wire, so this is close to the max.
const FRAME_PERIOD: Duration = Duration::from_millis(25);

pub fn spawn(mut port: Box<dyn DmxPort>, state: Arc<AppState>) {
    std::thread::Builder::new()
        .name("dmx-out".into())
        .spawn(move || {
            let mut next = Instant::now();
            loop {
                let frame = state.live.lock().unwrap().output(); // faders + playing functions
                if let Err(e) = port.write(&frame) {
                    log::error!("DMX write failed: {e:#}");
                }
                next += FRAME_PERIOD;
                match next.checked_duration_since(Instant::now()) {
                    Some(wait) => std::thread::sleep(wait),
                    None => next = Instant::now(), // overran; don't try to catch up
                }
            }
        })
        .expect("spawn DMX output thread");
}
