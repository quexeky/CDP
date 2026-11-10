//! Host-side helpers for driving a CDP device from a Rust program.
//!
//! A device speaks one byte stream. This crate binds that stream to a
//! [`cdp::service::Service`] and provides a blocking, single-threaded driver,
//! which is the shape a control script wants: submit a command, pump the link
//! until it is accepted, then act on the result.
//!
//! The transport is any `std::io::Read` + `std::io::Write` pair, so there is no
//! CDP transport trait to implement. [`SerialTransport`] is the usual choice.
//!
//! ```ignore
//! let transport = SerialTransport::open("/dev/ttyUSB0", BaudRate::B115200)?;
//! let mut link = Connection::<DeviceCommand, _>::new(transport, Config::new(session()))?;
//! link.connect(Duration::from_secs(2))?;
//! match link.submit(MoveTo::ID, &payload, Duration::from_secs(1))? {
//!     Acceptance::Confirmed(_) => println!("the device took the command"),
//!     other => println!("not accepted: {other:?}"),
//! }
//! ```

mod connection;
mod transport;

pub use cdp::service::{Config, Event, IncomingCommand, SubmissionError};
pub use connection::{Acceptance, Connection, ConnectionError, MAX_PACKET_LEN};
pub use nix::sys::termios::BaudRate;
pub use transport::{session_from_entropy, SerialTransport};
