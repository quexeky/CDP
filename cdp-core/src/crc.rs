//! CRC-32/ISO-HDLC, the checksum that guards every CDP packet.
//!
//! Parameters: reflected input and output, polynomial `0xEDB88320` (the reflected
//! form of `0x04C11DB7`), initial value `0xFFFF_FFFF`, final XOR `0xFFFF_FFFF`.
//! The conventional check value is [`CRC32_CHECK_VALUE`].

const REFLECTED_POLYNOMIAL: u32 = 0xEDB8_8320;
const INITIAL: u32 = 0xFFFF_FFFF;

/// The result of checksumming `"123456789"`, used to pin the algorithm.
pub const CRC32_CHECK_VALUE: u32 = 0xCBF4_3926;

/// Incremental checksum state, so callers can feed a value in several slices.
#[derive(Clone, Copy)]
pub struct Crc32 {
    state: u32,
}

impl Crc32 {
    /// Starts a new checksum.
    pub fn new() -> Self {
        Self { state: INITIAL }
    }

    /// Folds more bytes into the running checksum.
    pub fn update(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.state ^= byte as u32;
            for _ in 0..8 {
                let feedback = (self.state & 1).wrapping_neg();
                self.state = (self.state >> 1) ^ (REFLECTED_POLYNOMIAL & feedback);
            }
        }
    }

    /// Returns the checksum of everything fed so far.
    pub fn finish(&self) -> u32 {
        !self.state
    }
}

impl Default for Crc32 {
    fn default() -> Self {
        Self::new()
    }
}

/// Computes the CDP checksum over `bytes`.
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut checksum = Crc32::new();
    checksum.update(bytes);
    checksum.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_the_published_check_value() {
        assert_eq!(crc32(b"123456789"), CRC32_CHECK_VALUE);
    }

    #[test]
    fn empty_input_is_zero() {
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn incremental_updates_match_a_single_pass() {
        let mut checksum = Crc32::new();
        checksum.update(b"123");
        checksum.update(b"456789");
        assert_eq!(checksum.finish(), crc32(b"123456789"));
    }
}
