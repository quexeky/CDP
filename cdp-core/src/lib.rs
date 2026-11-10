#![no_std]
//! Wire representation and framing for the CDP device protocol.
//!
//! This crate knows nothing about services, handlers, or application policy. It
//! answers one question: how does a message become bytes on a transport, and how
//! do those bytes become a message again?
//!
//! The layers are:
//!
//! - [`header`]: the fixed 8-byte protocol header.
//! - [`value`]: encoding and decoding of payload values.
//! - [`frame`]: packet framing, CRC checking, and stream resynchronization.

#[cfg(test)]
extern crate std;

pub mod crc;
pub mod error;
pub mod frame;
pub mod header;
pub mod value;
