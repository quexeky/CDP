//! Packet framing: turning a header plus payload into bytes, and streaming bytes
//! back into packets.
//!
//! A packet is:
//!
//! ```text
//! magic [0xFF, 0x00] | header (8) | payload | CRC-32 (4, big-endian)
//! ```
//!
//! The checksum covers the header and payload but not the magic bytes.

use crc32_v2::Digest;

use crate::header::{Header, HEADER_LEN};

/// Leading bytes that mark the start of a packet candidate.
pub const MAGIC: [u8; 2] = [0xFF, 0x00];

/// Encoded size of the trailing checksum.
pub const CRC_LEN: usize = 4;

/// Total wire size of a packet carrying `payload_len` bytes.
pub fn packet_len(payload_len: usize) -> usize {
    MAGIC.len() + HEADER_LEN + payload_len + CRC_LEN
}

pub fn crc32(bytes: &[u8]) -> u32 {
    crc32_v2::crc32(0x0, bytes)
}

/// Why a packet could not be written.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EncodeError {
    /// The caller-provided destination could not hold the whole packet.
    DestinationTooSmall,
}

/// Writes one complete packet into `out`, returning the number of bytes used.
pub fn encode_packet(header: Header, payload: &[u8], out: &mut [u8]) -> Result<usize, EncodeError> {
    let total = packet_len(payload.len());
    let destination = out
        .get_mut(..total)
        .ok_or(EncodeError::DestinationTooSmall)?;

    let body_start = MAGIC.len();
    let body_end = body_start + HEADER_LEN + payload.len();

    destination[..body_start].copy_from_slice(&MAGIC);
    destination[body_start..body_start + HEADER_LEN].copy_from_slice(&header.encode());
    destination[body_start + HEADER_LEN..body_end].copy_from_slice(payload);

    let checksum = crc32(&destination[body_start..body_end]);
    destination[body_end..total].copy_from_slice(&checksum.to_be_bytes());
    Ok(total)
}

/// Counts produced while decoding a stream.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct DecoderStats {
    /// Complete, checksum-valid packets delivered.
    pub packets: u32,
    /// Candidate packets abandoned because a header or checksum was invalid.
    pub rejected: u32,
}

/// Reassembles a byte stream into packets.
///
/// The decoder is a small state machine that holds no ownership of the transport.
/// While it is not mid-packet it looks for the magic bytes; a rejected candidate
/// returns it to that search. It never allocates, so a caller can feed transport
/// bytes as they arrive and process one packet at a time.
pub struct FrameDecoder<const MAX_PAYLOAD: usize> {
    state: State,
    header_bytes: [u8; HEADER_LEN],
    payload: [u8; MAX_PAYLOAD],
    filled: usize,
    expected: usize,
    magic_matched: usize,
    checksum: [u8; CRC_LEN],
    header: Option<Header>,
    stats: DecoderStats,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    SeekingMagic,
    Header,
    Payload,
    Checksum,
}

impl<const MAX_PAYLOAD: usize> FrameDecoder<MAX_PAYLOAD> {
    /// Creates a decoder that accepts payloads up to `MAX_PAYLOAD` bytes.
    pub fn new() -> Self {
        Self {
            state: State::SeekingMagic,
            header_bytes: [0u8; HEADER_LEN],
            payload: [0u8; MAX_PAYLOAD],
            filled: 0,
            expected: 0,
            magic_matched: 0,
            checksum: [0u8; CRC_LEN],
            header: None,
            stats: DecoderStats::default(),
        }
    }

    /// Counters accumulated over the decoder's lifetime.
    pub fn stats(&self) -> DecoderStats {
        self.stats
    }

    /// Discards any partially received packet. Call this when the transport
    /// disconnects so a new connection never continues stale data.
    pub fn reset(&mut self) {
        self.state = State::SeekingMagic;
        self.filled = 0;
        self.expected = 0;
        self.magic_matched = 0;
        self.header = None;
    }

    /// Feeds transport bytes, calling `on_packet` for each valid packet.
    ///
    /// Invalid candidates are dropped and counted in [`Self::stats`]; the decoder
    /// then resumes searching for the next magic marker, so one corrupted packet
    /// does not poison the rest of the stream.
    pub fn feed(&mut self, mut input: &[u8], mut on_packet: impl FnMut(Header, &[u8])) {
        while !input.is_empty() {
            let mut try_fill = |out: &mut [u8]| {
                fill(out, &mut self.filled, &mut input)
            };
            match self.state {
                State::SeekingMagic => self.seek_magic(&mut input),
                State::Header => {
                    if !try_fill(&mut self.header_bytes) {
                        continue;
                    }
                    if !self.accept_header() {
                        continue;
                    }
                    self.expected = self
                        .header
                        .map_or(0, |header| header.payload_length as usize);
                    self.filled = 0;
                    self.state = if self.expected == 0 {
                        State::Checksum
                    } else {
                        State::Payload
                    };
                }
                State::Payload => {
                    let expected = self.expected;
                    if !try_fill(&mut self.payload[..expected]) {
                        continue;
                    }
                    self.filled = 0;
                    self.state = State::Checksum;
                }
                State::Checksum => {
                    if !try_fill(&mut self.checksum) {
                        continue;
                    }
                    self.finish_packet(&mut on_packet);
                }
            }
        }
    }

    /// Consumes magic-prefix bytes until the marker is complete.
    fn seek_magic(&mut self, input: &mut &[u8]) {
        let byte = input[0];
        *input = &input[1..];

        const MAGIC_0: u8 = MAGIC[0];
        const MAGIC_1: u8 = MAGIC[1];

        self.magic_matched = match (self.magic_matched, byte) {
            (_, MAGIC_0) => 1,
            (1, MAGIC_1) => {
                self.state = State::Header;
                self.filled = 0;
                0
            }
            _ => 0,
        };
    }

    /// Decodes the buffered header. Returns `false` if it was rejected.
    fn accept_header(&mut self) -> bool {
        match Header::decode(&self.header_bytes) {
            Ok(header) if header.payload_length as usize <= MAX_PAYLOAD => {
                self.header = Some(header);
                true
            }
            // A reserved frame kind, an out-of-range sequence, or a length larger
            // than this decoder accepts all mean this candidate is not a packet.
            _ => {
                self.reject();
                false
            }
        }
    }

    /// Verifies the checksum, delivering the packet or rejecting the candidate.
    fn finish_packet(&mut self, on_packet: &mut impl FnMut(Header, &[u8])) {
        let mut checksum = Digest::new();
        checksum.update(&self.header_bytes);
        checksum.update(&self.payload[..self.expected]);
        let valid = checksum.finalize() == u32::from_be_bytes(self.checksum);

        if valid {
            self.stats.packets = self.stats.packets.saturating_add(1);
            if let Some(header) = self.header {
                on_packet(header, &self.payload[..self.expected]);
            }
        } else {
            self.stats.rejected = self.stats.rejected.saturating_add(1);
        }
        self.reset();
    }

    /// Counts a rejected candidate and returns to the magic search.
    fn reject(&mut self) {
        self.stats.rejected = self.stats.rejected.saturating_add(1);
        self.reset();
    }
}

impl<const MAX_PAYLOAD: usize> Default for FrameDecoder<MAX_PAYLOAD> {
    fn default() -> Self {
        Self::new()
    }
}

/// Copies bytes into `target` until it is full, tracking progress in `filled`.
/// Returns whether `target` is now full; a `false` result means input ran out.
fn fill(target: &mut [u8], filled: &mut usize, input: &mut &[u8]) -> bool {
    let wanted = target.len() - *filled;
    let available = wanted.min(input.len());

    target[*filled..*filled + available].copy_from_slice(&input[..available]);
    *filled += available;
    *input = &input[available..];
    *filled == target.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::header::FrameKind;
    use std::{vec, vec::Vec};

    fn header(payload_length: u16) -> Header {
        Header {
            version: 1,
            frame: FrameKind::Control,
            ack_required: false,
            id: 0x0002,
            sequence: 7,
            payload_length,
        }
    }

    /// Decodes `bytes` and returns the packets delivered, as `(id, payload)`s.
    fn decode_all(bytes: &[u8]) -> (Vec<(u16, Vec<u8>)>, DecoderStats) {
        let mut decoder = FrameDecoder::<64>::new();
        let mut packets = Vec::new();
        for chunk in bytes.chunks(3) {
            decoder.feed(chunk, |header, payload| {
                packets.push((header.id, payload.to_vec()));
            });
        }
        (packets, decoder.stats())
    }

    fn packet(payload: &[u8]) -> Vec<u8> {
        let mut out = vec![0u8; packet_len(payload.len())];
        let length = encode_packet(header(payload.len() as u16), payload, &mut out).unwrap();
        out.truncate(length);
        out
    }

    #[test]
    fn decodes_a_packet_split_across_arbitrary_chunks() {
        let (packets, stats) = decode_all(&packet(b"hello"));
        assert_eq!(packets, vec![(0x0002, b"hello".to_vec())]);
        assert_eq!(
            stats,
            DecoderStats {
                packets: 1,
                rejected: 0
            }
        );
    }

    #[test]
    fn decodes_several_packets_in_one_stream() {
        let mut stream = packet(b"one");
        stream.extend(packet(b"two"));
        let (packets, _) = decode_all(&stream);
        assert_eq!(
            packets,
            vec![(0x0002, b"one".to_vec()), (0x0002, b"two".to_vec())]
        );
    }

    #[test]
    fn resynchronizes_after_leading_garbage() {
        let mut stream = vec![0x00, 0x11, 0x22, 0xFF, 0x33];
        stream.extend(packet(b"ok"));
        let (packets, _) = decode_all(&stream);
        assert_eq!(packets, vec![(0x0002, b"ok".to_vec())]);
    }

    #[test]
    fn survives_arbitrary_bytes_without_panicking() {
        // The decoder must degrade to "no valid packet found", never a panic.
        let garbage: Vec<u8> = (0..=255u8).cycle().take(4096).collect();
        let (packets, _) = decode_all(&garbage);
        assert!(packets.is_empty());
    }

    #[test]
    fn keeps_magic_bytes_inside_a_payload() {
        let (packets, _) = decode_all(&packet(&[0xFF, 0x00, 0xFF, 0x00]));
        assert_eq!(packets, vec![(0x0002, vec![0xFF, 0x00, 0xFF, 0x00])]);
    }

    #[test]
    fn rejects_a_corrupted_checksum_and_recovers() {
        let mut stream = packet(b"bad");
        let checksum_byte = stream.len() - 1;
        stream[checksum_byte] ^= 0xFF;
        stream.extend(packet(b"good"));

        let (packets, stats) = decode_all(&stream);
        assert_eq!(packets, vec![(0x0002, b"good".to_vec())]);
        assert_eq!(
            stats,
            DecoderStats {
                packets: 1,
                rejected: 1
            }
        );
    }

    #[test]
    fn rejects_a_payload_longer_than_it_accepts() {
        let mut stream = vec![0u8; packet_len(80)];
        encode_packet(header(80), &[0u8; 80], &mut stream).unwrap();
        let (packets, stats) = decode_all(&stream);
        assert!(packets.is_empty());
        assert!(stats.rejected >= 1);
    }
}
