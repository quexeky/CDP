//! A serial transport for the host.
//!
//! The host driver works with any `std::io::Read` + `std::io::Write` pair, so
//! there is no CDP-specific transport trait to implement. A serial port is the
//! common case and lives here.
//!
//! Read semantics: the port is opened with `VMIN = 0, VTIME = 1`, so a read
//! returns promptly with whatever arrived rather than blocking until a byte is
//! available. The driver therefore reads "no bytes this round" as `Ok(0)` and
//! treats it as nothing to do, not as end of stream.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;

use nix::libc::{VMIN, VTIME};
use nix::sys::termios::{
    cfmakeraw, cfsetispeed, cfsetospeed, tcgetattr, tcsetattr, BaudRate, ControlFlags, SetArg,
};

/// A serial port such as a USB-connected device.
pub struct SerialTransport {
    port: File,
}

impl SerialTransport {
    /// Opens `path` in raw mode at `baud`, with reads that return after roughly
    /// 100 ms so the driver can service retransmission timers.
    pub fn open(path: impl AsRef<Path>, baud: BaudRate) -> io::Result<Self> {
        let port = OpenOptions::new().read(true).write(true).open(path)?;
        configure_raw(&port, baud)?;
        Ok(Self { port })
    }
}

impl Read for SerialTransport {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.port.read(buffer)
    }
}

impl Write for SerialTransport {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.port.write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.port.flush()
    }
}

/// Puts `port` into raw mode with a bounded read timeout.
fn configure_raw(port: &File, baud: BaudRate) -> io::Result<()> {
    let mut settings = tcgetattr(port).map_err(to_io_error)?;

    cfmakeraw(&mut settings);
    cfsetispeed(&mut settings, baud).map_err(to_io_error)?;
    cfsetospeed(&mut settings, baud).map_err(to_io_error)?;
    // Keep the receiver enabled and ignore modem control lines.
    settings.control_flags |= ControlFlags::CREAD | ControlFlags::CLOCAL;
    // VMIN = 0, VTIME = 1: a read returns promptly with whatever arrived.
    settings.control_chars[VMIN] = 0;
    settings.control_chars[VTIME] = 1;

    tcsetattr(port, SetArg::TCSANOW, &settings).map_err(to_io_error)
}

fn to_io_error(error: nix::errno::Errno) -> io::Error {
    io::Error::from_raw_os_error(error as i32)
}

/// Reads 128 bits of session identity from the operating system.
///
/// Falls back to a time-derived value when no entropy source is available, which
/// is acceptable for a host script but not reset-safe; a device mismatch surfaces
/// as continuity loss, never silent replay.
pub fn session_from_entropy() -> [u8; 16] {
    let mut session = [0u8; 16];
    if let Ok(mut source) = File::open("/dev/urandom") {
        if source.read_exact(&mut session).is_ok() {
            return session;
        }
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    session.copy_from_slice(&nanos.to_le_bytes());
    session
}
