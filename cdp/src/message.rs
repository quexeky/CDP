//! What a message is and what role it plays in the protocol.

use cdp_core::value::CdpValue;

/// How the protocol treats a message.
///
/// The role decides retention and delivery behavior, not what the application
/// does when it receives the message.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MessageKind {
    /// Replaceable current state: the latest sample is retained.
    State,
    /// An ordered event: queued for delivery and never replaced.
    Event,
    /// A request for the peer to do something, accepted before execution.
    Command,
    /// Protocol control traffic, handled by the service rather than the application.
    Control,
}

/// A typed message with a stable payload-type ID and a protocol role.
///
/// Implement it with `#[derive(CdpMessage)]` alongside `#[derive(CdpValue)]`.
pub trait CdpMessage: CdpValue {
    /// The 16-bit payload-type ID carried in the header.
    const ID: u16;
    /// The role the protocol gives this message.
    const KIND: MessageKind;
}
