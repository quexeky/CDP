//! The fixed 8-byte protocol header.
//!
//! On the wire, after the two magic bytes, the header is:
//!
//! ```text
//! byte 0: version (high nibble) | frame kind (bits 3..1) | ack-required (bit 0)
//! byte 1..2: payload-type ID      (big-endian)
//! byte 3..5: sequence / message ID (big-endian, 24-bit)
//! byte 6..7: payload length        (big-endian)
//! ```
//!
//! Every packet carries the full header, so a receiver never needs to remember
//! anything from an earlier packet to interpret the next one.

use crate::error::{CodecError, HeaderError};
use crate::value::{CdpValue, Reader, Writer};

/// Encoded size of the header.
pub const HEADER_LEN: usize = 8;

/// Largest value representable by the 24-bit sequence field.
pub const MAX_SEQUENCE: u32 = 0x00FF_FFFF;

/// A decoded protocol header.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Header {
    pub version: u8,
    pub frame: FrameKind,
    pub ack_required: bool,
    /// Payload-type ID: a protocol control ID or an application-declared ID.
    pub id: u16,
    /// Sequence or message ID. Zero means "no tracked identity" (control traffic).
    pub sequence: u32,
    pub payload_length: u16,
}

impl Header {
    /// Encodes the header into its 8 wire bytes.
    pub fn encode(&self) -> [u8; HEADER_LEN] {
        let mut out = [0u8; HEADER_LEN];
        out[0] = (self.version << 4) | ((self.frame as u8) << 1) | u8::from(self.ack_required);
        out[1..3].copy_from_slice(&self.id.to_be_bytes());
        out[3..6].copy_from_slice(&self.sequence.to_be_bytes()[1..4]);
        out[6..8].copy_from_slice(&self.payload_length.to_be_bytes());
        out
    }

    /// Decodes 8 wire bytes, rejecting reserved frame kinds and out-of-range
    /// sequences.
    pub fn decode(bytes: &[u8; HEADER_LEN]) -> Result<Self, HeaderError> {
        let frame = FrameKind::from_bits((bytes[0] >> 1) & 0b111)?;
        let sequence = u32::from_be_bytes([0, bytes[3], bytes[4], bytes[5]]);
        if sequence > MAX_SEQUENCE {
            return Err(HeaderError::SequenceOutOfRange);
        }
        Ok(Header {
            version: bytes[0] >> 4,
            frame,
            ack_required: bytes[0] & 1 != 0,
            id: u16::from_be_bytes([bytes[1], bytes[2]]),
            sequence,
            payload_length: u16::from_be_bytes([bytes[6], bytes[7]]),
        })
    }
}

/// What a packet is for, independent of its payload type.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum FrameKind {
    /// A request from one peer to the other, such as a command.
    Request = 0,
    /// A response to an earlier request, such as a command result.
    Response = 1,
    /// Unsolicited state or event publication.
    Publish = 2,
    /// Protocol control traffic that is not application data.
    Control = 3,
}

impl FrameKind {
    /// Decodes the three frame-kind bits.
    pub fn from_bits(bits: u8) -> Result<Self, HeaderError> {
        match bits {
            0 => Ok(FrameKind::Request),
            1 => Ok(FrameKind::Response),
            2 => Ok(FrameKind::Publish),
            3 => Ok(FrameKind::Control),
            _ => Err(HeaderError::ReservedFrame),
        }
    }
}

/// A 24-bit command or message identity.
///
/// Zero means "no tracked identity", which is why control traffic and untracked
/// messages use it. Constructing a `Sequence` always produces a value that fits
/// the wire field, so encoding cannot silently truncate.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Sequence(u32);

impl Sequence {
    /// The no-identity value.
    pub const ZERO: Sequence = Sequence(0);

    /// Builds a sequence, rejecting values that do not fit 24 bits.
    pub fn new(value: u32) -> Option<Self> {
        (value <= MAX_SEQUENCE).then_some(Sequence(value))
    }

    /// The numeric value.
    pub fn value(self) -> u32 {
        self.0
    }
}

impl CdpValue for Sequence {
    const ENCODED_SIZE: usize = 3;

    fn encode(&self, writer: &mut Writer<'_>) -> Result<(), CodecError> {
        writer.write_bytes(&self.0.to_be_bytes()[1..4])
    }

    fn decode(reader: &mut Reader<'_>) -> Result<Self, CodecError> {
        let bytes = reader.read_bytes(Self::ENCODED_SIZE)?;
        let value = u32::from_be_bytes([0, bytes[0], bytes[1], bytes[2]]);
        Sequence::new(value).ok_or(CodecError::InvalidValue)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Header {
        Header {
            version: 1,
            frame: FrameKind::Request,
            ack_required: true,
            id: 0x0100,
            sequence: 0x00AB_CDEF,
            payload_length: 0x0042,
        }
    }

    #[test]
    fn round_trips_through_wire_bytes() {
        let header = sample();
        assert_eq!(Header::decode(&header.encode()), Ok(header));
    }

    #[test]
    fn places_fields_in_their_documented_bytes() {
        let bytes = sample().encode();
        assert_eq!(bytes[0], 0b0001_0001);
        assert_eq!([bytes[1], bytes[2]], [0x01, 0x00]);
        assert_eq!([bytes[3], bytes[4], bytes[5]], [0xAB, 0xCD, 0xEF]);
        assert_eq!([bytes[6], bytes[7]], [0x00, 0x42]);
    }

    #[test]
    fn rejects_reserved_frame_kinds() {
        let mut bytes = sample().encode();
        bytes[0] = (1 << 4) | (0b101 << 1);
        assert_eq!(Header::decode(&bytes), Err(HeaderError::ReservedFrame));
    }
}
