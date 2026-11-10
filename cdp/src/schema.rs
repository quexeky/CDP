//! Composing application messages into a schema.
//!
//! Duplicate IDs are rejected at compile time:
//! ```compile_fail
//! use cdp::{CdpValue, CdpMessage, cdp_schema};
//! #[derive(CdpValue, CdpMessage, Clone, Debug, PartialEq)]
//! #[cdp(id = 0x100, kind = command)]
//! struct First;
//! #[derive(CdpValue, CdpMessage, Clone, Debug, PartialEq)]
//! #[cdp(id = 0x100, kind = command)]
//! struct Second;
//! cdp_schema! { pub enum Commands { First, Second } }
//! ```
//! Reserved IDs cannot be used by application schemas:
//! ```compile_fail
//! use cdp::{CdpValue, CdpMessage, cdp_schema};
//! #[derive(CdpValue, CdpMessage, Clone, Debug, PartialEq)]
//! #[cdp(id = 1, kind = command)]
//! struct Reserved;
//! cdp_schema! { pub enum Commands { Reserved } }
//! ```
//! State and event dispatch are not implemented yet; they must not silently
//! become commands:
//! ```compile_fail
//! use cdp::{CdpValue, CdpMessage, cdp_schema};
//! #[derive(CdpValue, CdpMessage, Clone, Debug, PartialEq)]
//! #[cdp(id = 0x100, kind = state)]
//! struct State;
//! cdp_schema! { pub enum Commands { State } }
//! ```

use crate::base::RejectReason;

/// The typed messages an application understands.
///
/// `cdp_schema!` implements this for the generated command enum, which lets the
/// service validate and decode incoming commands before it acknowledges them.
pub trait Schema {
    /// A command the device accepts, already decoded from its payload.
    type Command;

    /// Decodes a command's payload by its payload-type ID.
    ///
    /// Returns [`RejectReason::UnknownType`] for IDs outside this schema and
    /// [`RejectReason::InvalidPayload`] when a known ID does not decode.
    fn decode_command(id: u16, payload: &[u8]) -> Result<Self::Command, RejectReason>;
}

/// Declares the commands an application supports, as a typed enum.
///
/// The listed names must be message types already in scope at the macro call
/// site. For example:
///
/// ```ignore
/// cdp_schema! {
///     /// Commands this device accepts.
///     pub enum DeviceCommand {
///         MoveTo,
///         Stop,
///     }
/// }
/// ```
///
/// This generates the enum, a `decode` constructor keyed by payload-type ID, and
/// a [`Schema`] implementation. It does not define message fields and does not
/// attach application behavior; those stay with the message definitions and the
/// application respectively.
#[macro_export]
macro_rules! cdp_schema {
    (
        $(#[$meta:meta])*
        pub enum $name:ident {
            $( $message:ident ),* $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Clone, Debug, PartialEq)]
        pub enum $name {
            $( $message($message), )*
        }

        const _: () = {
            let ids = [$( <$message as $crate::CdpMessage>::ID, )*];
            let mut i = 0;
            while i < ids.len() {
                assert!(ids[i] >= $crate::base::FIRST_APPLICATION_ID, "application message ID is reserved for CDP");
                let mut j = 0;
                while j < i {
                    assert!(ids[i] != ids[j], "duplicate message ID in schema");
                    j += 1;
                }
                i += 1;
            }
            $( assert!(matches!(<$message as $crate::CdpMessage>::KIND, $crate::MessageKind::Command), "only commands are supported by this schema"); )*
        };

        impl $name {
            /// The payload-type IDs this schema accepts, for discovery.
            pub const MESSAGE_IDS: &'static [u16] = &[
                $( <$message as $crate::CdpMessage>::ID, )*
            ];

            /// The payload-type ID carried by this decoded command.
            pub fn message_id(&self) -> u16 {
                match self {
                    $( Self::$message(_) => <$message as $crate::CdpMessage>::ID, )*
                }
            }

            /// Decodes a command payload by payload-type ID.
            pub fn decode(
                id: u16,
                payload: &[u8],
            ) -> ::core::result::Result<Self, $crate::base::RejectReason> {
                match id {
                    $(
                        candidate if candidate == <$message as $crate::CdpMessage>::ID => {
                            <$message as $crate::__private::CdpValue>::decode_from_slice(payload)
                                .map(Self::$message)
                                .map_err(|_| $crate::base::RejectReason::InvalidPayload)
                        }
                    )*
                    _ => ::core::result::Result::Err($crate::base::RejectReason::UnknownType),
                }
            }
        }

        impl $crate::schema::Schema for $name {
            type Command = $name;

            fn decode_command(
                id: u16,
                payload: &[u8],
            ) -> ::core::result::Result<Self::Command, $crate::base::RejectReason> {
                Self::decode(id, payload)
            }
        }
    };
}
