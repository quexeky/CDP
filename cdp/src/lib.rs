#![no_std]
//! Application-facing CDP library.
//!
//! A device declares typed messages with derives, composes them into a schema,
//! and runs an `embassy::Connection` over a byte-stream transport. The service handles
//! framing, the setup handshake, command acceptance, and duplicate suppression;
//! the application supplies message definitions and the behavior behind them.
//!
//! The layers are:
//!
//! - [`base`]: protocol control messages that every device speaks.
//! - [`CdpMessage`] / [`CdpValue`]: typed message and payload definitions.
//! - [`service`]: the transport-agnostic protocol state machine.
//! - [`__private`]: re-exports used by generated code, not a public API.

#[cfg(test)]
extern crate std;

// Lets derive-generated code refer to `::cdp` even from inside this crate.
extern crate self as cdp;

pub use cdp_core::crc::crc32;
pub use cdp_core::error::{CodecError, HeaderError};
pub use cdp_core::frame::{
    encode_packet, packet_len, DecoderStats, EncodeError, FrameDecoder, CRC_LEN, MAGIC,
};
pub use cdp_core::header::{FrameKind, Header, Sequence, HEADER_LEN, MAX_SEQUENCE};
pub use cdp_core::value::CdpValue;
pub use cdp_derive::{CdpMessage, CdpValue};

pub mod base;
#[cfg(feature = "embassy")]
pub mod embassy;
mod message;
pub mod schema;
pub mod service;

pub use message::{CdpMessage, MessageKind};

#[doc(hidden)]
pub mod __private {
    //! Items referenced by derive-generated code. Not part of the stable API.
    pub use cdp_core::error::CodecError;
    pub use cdp_core::value::{max_encoded_size, CdpValue, Reader, Writer};
}
