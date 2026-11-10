//! Protocol control messages, in the reserved `0x0000..=0x00FF` ID range.
//!
//! Application messages start at [`FIRST_APPLICATION_ID`]. These definitions are
//! fixed by the protocol, not by any application schema.

use crate::{CdpMessage, CdpValue, Sequence};

/// Lowest payload-type ID available to an application schema.
pub const FIRST_APPLICATION_ID: u16 = 0x0100;

/// Protocol major version understood by this build.
pub const PROTOCOL_VERSION: u8 = 1;

/// Smallest receive capacity a peer may configure, in payload bytes. It must
/// hold the largest mandatory control message so setup never needs fragmentation.
pub const MIN_RECEIVE_PAYLOAD: usize = 64;

/// Default receive capacity, in payload bytes.
pub const DEFAULT_RECEIVE_PAYLOAD: usize = 256;

/// Default transmit capacity, in payload bytes.
pub const DEFAULT_TRANSMIT_PAYLOAD: usize = 256;

/// Retransmissions attempted after the initial send before automatic retries stop.
pub const DEFAULT_RETRY_LIMIT: u32 = 3;

/// Interval between retransmissions, in milliseconds.
pub const DEFAULT_RETRY_INTERVAL_MS: u64 = 50;

pub const SETUP_ID: u16 = 0x0000;
pub const SETUP_CONFIRM_ID: u16 = 0x0001;
pub const COMMAND_ACCEPTED_ID: u16 = 0x0002;
pub const COMMAND_REJECTED_ID: u16 = 0x0003;
pub const SETUP_REJECTED_ID: u16 = 0x0004;

/// Why a peer would not take responsibility for a command.
#[derive(CdpValue, Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum RejectReason {
    /// Not set up yet; the sender may retry once setup completes.
    #[cdp(tag = 0)]
    NotReady,
    /// Accepted-command storage is full; the sender may retry.
    #[cdp(tag = 1)]
    Busy,
    /// The payload-type ID is not in this peer's schema.
    #[cdp(tag = 2)]
    UnknownType,
    /// The payload did not decode for its declared type.
    #[cdp(tag = 3)]
    InvalidPayload,
    /// The sequence is at or below the last accepted one; do not dispatch again.
    #[cdp(tag = 4)]
    StaleSequence,
}

impl RejectReason {
    /// Whether a sender should retry automatically rather than treat the command
    /// as permanently rejected.
    pub fn is_retryable(self) -> bool {
        matches!(self, RejectReason::NotReady | RejectReason::Busy)
    }
}

/// Why setup failed.
#[derive(CdpValue, Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum SetupRejectReason {
    /// This peer does not speak the announced protocol version.
    #[cdp(tag = 0)]
    UnsupportedVersion,
}

/// A peer's setup announcement, sent at the start of every session handshake.
///
/// It carries the sender's identity and limits, plus the command-acceptance
/// position the sender retains for the receiver, so the receiver can tell
/// whether a command it sent was actually accepted before a disconnect.
#[derive(CdpValue, Clone, Copy, PartialEq, Eq, Debug)]
pub struct Setup {
    /// The sender's session identity.
    pub session: [u8; 16],
    /// Increments for each new local handshake attempt, not for retransmissions.
    pub attempt: u32,
    /// Largest payload the sender will accept.
    pub max_receive_payload: u16,
    /// The peer session that the reported command position belongs to.
    pub tracked_peer_session: [u8; 16],
    /// Highest command sequence the sender accepted from that peer, or zero.
    pub last_accepted: Sequence,
}

impl CdpMessage for Setup {
    const ID: u16 = SETUP_ID;
    const KIND: crate::MessageKind = crate::MessageKind::Control;
}

/// Confirms a peer's setup announcement.
#[derive(CdpValue, Clone, Copy, PartialEq, Eq, Debug)]
pub struct SetupConfirm {
    /// Identity of the peer whose announcement is being confirmed.
    pub announcer_session: [u8; 16],
    /// Attempt number of the announcement being confirmed.
    pub announcer_attempt: u32,
    /// Identity of the peer sending this confirmation.
    pub confirmer_session: [u8; 16],
    /// The confirmer's own attempt number.
    pub confirmer_attempt: u32,
}

impl CdpMessage for SetupConfirm {
    const ID: u16 = SETUP_CONFIRM_ID;
    const KIND: crate::MessageKind = crate::MessageKind::Control;
}

/// Confirms that a command was accepted into receiver-owned storage.
///
/// Acceptance is responsibility, not execution. Execution results are separate.
#[derive(CdpValue, Clone, Copy, PartialEq, Eq, Debug)]
pub struct CommandAccepted {
    /// The accepted command's sequence.
    pub sequence: Sequence,
    /// The accepted command's payload-type ID.
    pub id: u16,
}

impl CdpMessage for CommandAccepted {
    const ID: u16 = COMMAND_ACCEPTED_ID;
    const KIND: crate::MessageKind = crate::MessageKind::Control;
}

/// Reports that a command was not accepted, with a reason.
#[derive(CdpValue, Clone, Copy, PartialEq, Eq, Debug)]
pub struct CommandRejected {
    pub sequence: Sequence,
    pub id: u16,
    pub reason: RejectReason,
}

impl CdpMessage for CommandRejected {
    const ID: u16 = COMMAND_REJECTED_ID;
    const KIND: crate::MessageKind = crate::MessageKind::Control;
}

/// Reports that setup cannot proceed.
#[derive(CdpValue, Clone, Copy, PartialEq, Eq, Debug)]
pub struct SetupRejected {
    pub reason: SetupRejectReason,
    /// The protocol major version the rejecting peer does support.
    pub supported_version: u8,
}

impl CdpMessage for SetupRejected {
    const ID: u16 = SETUP_REJECTED_ID;
    const KIND: crate::MessageKind = crate::MessageKind::Control;
}
