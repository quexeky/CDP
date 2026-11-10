//! Encoding and decoding of payload values.
//!
//! CDP uses one simple, fixed-width encoding so that a device and a host script
//! can agree without a schema compiler:
//!
//! - Struct fields are written in declaration order with no padding.
//! - Integers are big-endian, signed integers in two's complement.
//! - Floats are IEEE-754 bit patterns, big-endian.
//! - Booleans are one byte, `0` or `1`.
//! - Unit occupies no bytes.
//! - Fixed-size arrays are their elements back to back.
//!
//! Every implementing type has a fixed encoded size, which lets the protocol
//! check a packet's declared length before reading its payload.

use crate::error::CodecError;

/// A value that can be written to and read from CDP payload bytes.
pub trait CdpValue: Sized {
    /// Number of bytes the encoded value occupies. Fixed for every current type.
    const ENCODED_SIZE: usize;

    /// Appends the encoded value to `writer`.
    fn encode(&self, writer: &mut Writer<'_>) -> Result<(), CodecError>;

    /// Reads one value from `reader`.
    fn decode(reader: &mut Reader<'_>) -> Result<Self, CodecError>;

    /// Encodes into a fresh buffer, returning the number of bytes written.
    fn encode_to_slice(&self, out: &mut [u8]) -> Result<usize, CodecError> {
        let mut writer = Writer::new(out);
        self.encode(&mut writer)?;
        Ok(writer.position())
    }

    /// Decodes from a complete byte slice, rejecting trailing bytes.
    fn decode_from_slice(bytes: &[u8]) -> Result<Self, CodecError> {
        let mut reader = Reader::new(bytes);
        let value = Self::decode(&mut reader)?;
        if reader.remaining() != 0 {
            return Err(CodecError::InvalidValue);
        }
        Ok(value)
    }
}

/// Largest value in `sizes`, for computing an enum's encoded size.
///
/// A `const fn` so derives can use it in constant expressions.
pub const fn max_encoded_size(sizes: &[usize]) -> usize {
    let mut largest = 0;
    let mut index = 0;
    while index < sizes.len() {
        if sizes[index] > largest {
            largest = sizes[index];
        }
        index += 1;
    }
    largest
}

/// Appends encoded values to a caller-owned buffer.
pub struct Writer<'a> {
    buffer: &'a mut [u8],
    position: usize,
}

impl<'a> Writer<'a> {
    pub fn new(buffer: &'a mut [u8]) -> Self {
        Self {
            buffer,
            position: 0,
        }
    }

    /// Bytes written so far.
    pub fn position(&self) -> usize {
        self.position
    }

    pub(crate) fn write_bytes(&mut self, bytes: &[u8]) -> Result<(), CodecError> {
        let end = self
            .position
            .checked_add(bytes.len())
            .ok_or(CodecError::BufferTooSmall)?;
        let target = self
            .buffer
            .get_mut(self.position..end)
            .ok_or(CodecError::BufferTooSmall)?;
        target.copy_from_slice(bytes);
        self.position = end;
        Ok(())
    }
}

/// Reads encoded values from a byte slice.
pub struct Reader<'a> {
    buffer: &'a [u8],
    position: usize,
}

impl<'a> Reader<'a> {
    pub fn new(buffer: &'a [u8]) -> Self {
        Self {
            buffer,
            position: 0,
        }
    }

    /// Bytes still unread.
    pub fn remaining(&self) -> usize {
        self.buffer.len() - self.position
    }

    pub(crate) fn read_bytes(&mut self, count: usize) -> Result<&'a [u8], CodecError> {
        let end = self
            .position
            .checked_add(count)
            .ok_or(CodecError::UnexpectedEnd)?;
        let bytes = self
            .buffer
            .get(self.position..end)
            .ok_or(CodecError::UnexpectedEnd)?;
        self.position = end;
        Ok(bytes)
    }
}

/// Implements [`CdpValue`] for a fixed-width primitive integer.
macro_rules! impl_integer {
    ($($ty:ty),* $(,)?) => {
        $(
            impl CdpValue for $ty {
                const ENCODED_SIZE: usize = core::mem::size_of::<$ty>();

                fn encode(&self, writer: &mut Writer<'_>) -> Result<(), CodecError> {
                    writer.write_bytes(&self.to_be_bytes())
                }

                fn decode(reader: &mut Reader<'_>) -> Result<Self, CodecError> {
                    let mut raw = [0u8; core::mem::size_of::<$ty>()];
                    let encoded = core::mem::size_of::<$ty>();
                    raw.copy_from_slice(reader.read_bytes(encoded)?);
                    Ok(<$ty>::from_be_bytes(raw))
                }
            }
        )*
    };
}

impl_integer!(u8, u16, u32, u64, i8, i16, i32, i64);

/// Implements [`CdpValue`] for a fixed-width IEEE-754 float.
macro_rules! impl_float {
    ($($ty:ty),* $(,)?) => {
        $(
            impl CdpValue for $ty {
                const ENCODED_SIZE: usize = core::mem::size_of::<$ty>();

                fn encode(&self, writer: &mut Writer<'_>) -> Result<(), CodecError> {
                    writer.write_bytes(&self.to_be_bytes())
                }

                fn decode(reader: &mut Reader<'_>) -> Result<Self, CodecError> {
                    let mut raw = [0u8; core::mem::size_of::<$ty>()];
                    let encoded = core::mem::size_of::<$ty>();
                    raw.copy_from_slice(reader.read_bytes(encoded)?);
                    Ok(<$ty>::from_be_bytes(raw))
                }
            }
        )*
    };
}

impl_float!(f32, f64);

impl CdpValue for bool {
    const ENCODED_SIZE: usize = 1;

    fn encode(&self, writer: &mut Writer<'_>) -> Result<(), CodecError> {
        writer.write_bytes(&[u8::from(*self)])
    }

    fn decode(reader: &mut Reader<'_>) -> Result<Self, CodecError> {
        match reader.read_bytes(1)?[0] {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(CodecError::InvalidValue),
        }
    }
}

impl CdpValue for () {
    const ENCODED_SIZE: usize = 0;

    fn encode(&self, _writer: &mut Writer<'_>) -> Result<(), CodecError> {
        Ok(())
    }

    fn decode(_reader: &mut Reader<'_>) -> Result<Self, CodecError> {
        Ok(())
    }
}

impl<T: CdpValue, const N: usize> CdpValue for [T; N] {
    const ENCODED_SIZE: usize = T::ENCODED_SIZE * N;

    fn encode(&self, writer: &mut Writer<'_>) -> Result<(), CodecError> {
        for element in self {
            element.encode(writer)?;
        }
        Ok(())
    }

    fn decode(reader: &mut Reader<'_>) -> Result<Self, CodecError> {
        let mut elements: [Option<T>; N] = [const { None }; N];
        for slot in &mut elements {
            *slot = Some(T::decode(reader)?);
        }
        // Every slot was filled by the loop above; this cannot be `None`.
        Ok(elements.map(|element| element.expect("array element decoded")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integers_are_big_endian() {
        let mut buffer = [0u8; 2];
        assert_eq!(0x1234u16.encode_to_slice(&mut buffer), Ok(2));
        assert_eq!(buffer, [0x12, 0x34]);
    }

    #[test]
    fn signed_integers_use_twos_complement() {
        let mut buffer = [0u8; 2];
        assert_eq!((-2i16).encode_to_slice(&mut buffer), Ok(2));
        assert_eq!(buffer, [0xFF, 0xFE]);
    }

    #[test]
    fn round_trips_a_nested_struct_like_array() {
        let value: [u16; 3] = [1, 2, 3];
        let mut buffer = [0u8; 6];
        assert_eq!(value.encode_to_slice(&mut buffer), Ok(6));
        assert_eq!(<[u16; 3]>::decode_from_slice(&buffer), Ok(value));
    }

    #[test]
    fn rejects_a_non_boolean_byte() {
        assert_eq!(bool::decode_from_slice(&[2]), Err(CodecError::InvalidValue));
    }

    #[test]
    fn rejects_trailing_bytes() {
        assert_eq!(
            u8::decode_from_slice(&[1, 2]),
            Err(CodecError::InvalidValue)
        );
    }

    #[test]
    fn reports_a_buffer_that_is_too_small() {
        let mut buffer = [0u8; 1];
        assert_eq!(
            0x1234u16.encode_to_slice(&mut buffer),
            Err(CodecError::BufferTooSmall)
        );
    }
}
