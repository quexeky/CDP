//! Errors produced while encoding or decoding CDP wire data.

/// A value could not be written to or read from its encoded form.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CodecError {
    /// The destination buffer was too small for the encoded value.
    BufferTooSmall,
    /// The source ended before the value was complete.
    UnexpectedEnd,
    /// The bytes were well-formed but did not represent a legal value.
    InvalidValue,
}

/// A header could not be interpreted as a valid protocol header.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HeaderError {
    /// The frame-type bits named a reserved frame kind.
    ReservedFrame,
    /// The 24-bit sequence field exceeded its representable range.
    SequenceOutOfRange,
}

/// Why a packet could not be written.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EncodeError {
    /// The caller-provided destination could not hold the whole packet.
    DestinationTooSmall,
}
