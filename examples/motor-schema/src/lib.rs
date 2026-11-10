#![no_std]
//! Shared CDP message definitions for the motor example.
//!
//! The same definitions are compiled into the host script and the device
//! firmware, so both sides agree on payload-type IDs and field encodings. This
//! crate contains only data definitions: no hardware access, no handlers.

/// A 2D target position, in millimetres.
#[derive(cdp::CdpValue, Clone, Copy, PartialEq, Debug)]
pub struct Position {
    pub x: f32,
    pub y: f32,
}

/// Move the tool to an absolute position.
#[derive(cdp::CdpValue, cdp::CdpMessage, Clone, Copy, PartialEq, Debug)]
#[cdp(id = 0x0100, kind = command)]
pub struct MoveTo {
    pub target: Position,
}

/// Stop all motion as soon as possible.
#[derive(cdp::CdpValue, cdp::CdpMessage, Clone, Copy, PartialEq, Debug)]
#[cdp(id = 0x0101, kind = command)]
pub struct Stop;

cdp::cdp_schema! {
    /// Every command this device accepts.
    pub enum DeviceCommand {
        MoveTo,
        Stop,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cdp::{CdpMessage, CdpValue};

    #[test]
    fn custom_value_round_trips() {
        let move_to = MoveTo {
            target: Position { x: 1.5, y: -2.25 },
        };
        let mut buffer = [0u8; MoveTo::ENCODED_SIZE];
        let length = move_to.encode_to_slice(&mut buffer).unwrap();
        assert_eq!(length, MoveTo::ENCODED_SIZE);
        assert_eq!(length, 8);
        assert_eq!(MoveTo::decode_from_slice(&buffer), Ok(move_to));
    }

    #[test]
    fn schema_decodes_by_payload_type_id() {
        let mut buffer = [0u8; Stop::ENCODED_SIZE];
        let length = Stop.encode_to_slice(&mut buffer).unwrap();
        assert_eq!(
            DeviceCommand::decode(Stop::ID, &buffer[..length]),
            Ok(DeviceCommand::Stop(Stop))
        );
    }

    #[test]
    fn schema_reports_unknown_ids() {
        assert_eq!(
            DeviceCommand::decode(0x0102, &[]),
            Err(cdp::base::RejectReason::UnknownType)
        );
    }

    #[test]
    fn schema_reports_malformed_payloads() {
        assert_eq!(
            DeviceCommand::decode(MoveTo::ID, &[0, 0]),
            Err(cdp::base::RejectReason::InvalidPayload)
        );
    }
}
