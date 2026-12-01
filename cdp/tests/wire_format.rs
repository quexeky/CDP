//! Pins the wire format that `docs/wire-format.md` documents.

use cdp::base::{
    CommandAccepted, CommandRejected, RejectReason, Setup, SetupConfirm, SetupRejectReason,
    SetupRejected, COMMAND_ACCEPTED_ID, COMMAND_REJECTED_ID, SETUP_CONFIRM_ID, SETUP_ID,
    SETUP_REJECTED_ID,
};
use cdp::{encode_packet, CdpMessage, CdpValue, FrameDecoder, FrameKind, Header, Sequence};
use cdp_core::frame::crc32;

#[test]
fn control_payload_sizes_match_the_specification() {
    assert_eq!(Setup::ENCODED_SIZE, 41);
    assert_eq!(SetupConfirm::ENCODED_SIZE, 40);
    assert_eq!(CommandAccepted::ENCODED_SIZE, 5);
    assert_eq!(CommandRejected::ENCODED_SIZE, 7);
    assert_eq!(SetupRejected::ENCODED_SIZE, 3);
    assert_eq!(RejectReason::ENCODED_SIZE, 2);
    assert_eq!(Sequence::ENCODED_SIZE, 3);
}

#[test]
fn checksum_matches_the_published_check_value() {
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
}

#[test]
fn setup_fields_land_at_their_documented_offsets() {
    let setup = Setup {
        session: [0x11; 16],
        attempt: 0x0102_0304,
        max_receive_payload: 0x0506,
        tracked_peer_session: [0x22; 16],
        last_accepted: Sequence::new(0x0007_0809).unwrap(),
    };
    let mut encoded = [0u8; Setup::ENCODED_SIZE];
    setup.encode_to_slice(&mut encoded).unwrap();

    assert_eq!(&encoded[0..16], &[0x11; 16]);
    assert_eq!(&encoded[16..20], &[0x01, 0x02, 0x03, 0x04]);
    assert_eq!(&encoded[20..22], &[0x05, 0x06]);
    assert_eq!(&encoded[22..38], &[0x22; 16]);
    assert_eq!(&encoded[38..41], &[0x07, 0x08, 0x09]);
}

#[test]
fn a_framed_control_packet_survives_the_decoder() {
    let setup = Setup {
        session: [1; 16],
        attempt: 1,
        max_receive_payload: 256,
        tracked_peer_session: [0; 16],
        last_accepted: Sequence::ZERO,
    };
    let mut payload = [0u8; Setup::ENCODED_SIZE];
    let length = setup.encode_to_slice(&mut payload).unwrap();

    let header = Header {
        version: 1,
        frame: FrameKind::Control,
        ack_required: false,
        id: SETUP_ID,
        sequence: 0,
        payload_length: length as u16,
    };
    let mut wire = [0u8; 2 + 8 + Setup::ENCODED_SIZE + 4];
    let total = encode_packet(header, &payload, &mut wire).unwrap();

    let mut decoder = FrameDecoder::<64>::new();
    let mut decoded = None;
    decoder.feed(&wire[..total], |header, payload| {
        decoded = Some((header, payload.to_vec()));
    });

    let (header, payload) = decoded.expect("a valid packet was delivered");
    assert_eq!(header.id, SETUP_ID);
    assert_eq!(Setup::decode_from_slice(&payload), Ok(setup));
}

#[test]
fn base_ids_and_message_ids_agree() {
    assert_eq!(Setup::ID, SETUP_ID);
    assert_eq!(SetupConfirm::ID, SETUP_CONFIRM_ID);
    assert_eq!(CommandAccepted::ID, COMMAND_ACCEPTED_ID);
    assert_eq!(CommandRejected::ID, COMMAND_REJECTED_ID);
    assert_eq!(SetupRejected::ID, SETUP_REJECTED_ID);
    assert_eq!(SetupRejected::KIND, cdp::MessageKind::Control);
    assert_eq!(
        SetupRejected {
            reason: SetupRejectReason::UnsupportedVersion,
            supported_version: 1,
        }
        .encode_to_slice(&mut [0u8; 3]),
        Ok(3)
    );
}
