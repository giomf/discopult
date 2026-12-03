//! Raw DMX512 on a Linux UART (Pi PL011 + DiscoHAT).
//! Port of QLC+ plugins/uart/uartwidget.cpp: exact 250k baud via termios2/BOTHER, break via TIOCSBRK.
//! `write` sends one complete frame and blocks until it is on the wire; output.rs supplies the timing.

use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::time::Duration;

use anyhow::Context;

use crate::output::DmxPort;

const BAUD: u32 = 250_000;
// DMX only sets minimums, so the OS sleeping longer is harmless
const BREAK: Duration = Duration::from_micros(110);
const MARK_AFTER_BREAK: Duration = Duration::from_micros(16);

pub struct UartDmxPort {
    path: String,
    file: File,
}

impl UartDmxPort {
    pub fn open(path: String) -> anyhow::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY)
            .open(&path)
            .with_context(|| format!("open {path}"))?;
        configure(&file).with_context(|| format!("configure {path}"))?;
        Ok(Self { path, file })
    }
}

/// Start code 0 followed by 512 channels; short frames are zero-padded, long ones cut.
fn packet(frame: &[u8]) -> [u8; 513] {
    let mut p = [0; 513];
    let n = frame.len().min(512);
    p[1..=n].copy_from_slice(&frame[..n]);
    p
}

fn check(ret: libc::c_int, what: &str) -> anyhow::Result<()> {
    if ret < 0 {
        return Err(io::Error::last_os_error()).context(what.to_owned());
    }
    Ok(())
}

/// Raw 8N2, no flow control, exactly 250000 baud.
fn configure(file: &File) -> anyhow::Result<()> {
    let fd = file.as_raw_fd();
    // SAFETY: termios2 is plain data; the kernel fills it in
    let mut tio: libc::termios2 = unsafe { std::mem::zeroed() };
    check(unsafe { libc::ioctl(fd, libc::TCGETS2 as _, &mut tio as *mut libc::termios2) }, "TCGETS2")?;
    tio.c_iflag = 0;
    tio.c_oflag = 0;
    tio.c_lflag = 0;
    tio.c_cflag = libc::BOTHER | libc::CS8 | libc::CSTOPB | libc::CLOCAL | libc::CREAD;
    tio.c_ispeed = BAUD;
    tio.c_ospeed = BAUD;
    check(unsafe { libc::ioctl(fd, libc::TCSETS2 as _, &tio as *const libc::termios2) }, "TCSETS2")
}

impl DmxPort for UartDmxPort {
    fn write(&mut self, frame: &[u8]) -> anyhow::Result<()> {
        let fd = self.file.as_raw_fd();
        check(unsafe { libc::ioctl(fd, libc::TIOCSBRK as _) }, "TIOCSBRK")?;
        std::thread::sleep(BREAK);
        check(unsafe { libc::ioctl(fd, libc::TIOCCBRK as _) }, "TIOCCBRK")?;
        std::thread::sleep(MARK_AFTER_BREAK);
        self.file.write_all(&packet(frame)).context("write frame")?;
        // wait for the last stop bit, otherwise the next break cuts this frame short
        check(unsafe { libc::tcdrain(fd) }, "tcdrain")
    }
}

impl fmt::Display for UartDmxPort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "UART {}", self.path)
    }
}

#[cfg(test)]
mod tests {
    use super::packet;

    #[test]
    fn packet_pads_and_truncates() {
        let p = packet(&[7, 8]);
        assert_eq!(&p[..4], &[0, 7, 8, 0]);
        let p = packet(&[9; 600]);
        assert_eq!(p[0], 0);
        assert!(p[1..].iter().all(|&b| b == 9));
    }
}
