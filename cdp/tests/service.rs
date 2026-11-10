//! End-to-end tests: two services talking to each other over in-memory bytes.

use cdp::base::RejectReason;
use cdp::service::{Event, Service, SetupStatus, SubmissionError, UnconfirmedReason};
use cdp::{CdpMessage, CdpValue};

/// A command with a payload, to exercise encoding and dispatch.
#[derive(CdpValue, CdpMessage, Clone, Copy, PartialEq, Debug)]
#[cdp(id = 0x0100, kind = command)]
struct MoveTo {
    x: f32,
    y: f32,
}

/// A command with no payload.
#[derive(CdpValue, CdpMessage, Clone, Copy, PartialEq, Debug)]
#[cdp(id = 0x0101, kind = command)]
struct Stop;

cdp::cdp_schema! {
    pub enum TestCommand {
        MoveTo,
        Stop,
    }
}

type Peer = Service<TestCommand, 256>;

const HOST_SESSION: [u8; 16] = [1; 16];
const DEVICE_SESSION: [u8; 16] = [2; 16];

/// Two connected peers, pumped by hand so tests control every byte.
struct Harness {
    host: Peer,
    device: Peer,
}

impl Harness {
    /// Builds a harness with both sides started and fully set up.
    fn connected() -> Self {
        let mut host = Peer::new(cdp::service::Config::new(HOST_SESSION)).unwrap();
        let mut device = Peer::new(cdp::service::Config::new(DEVICE_SESSION)).unwrap();
        host.start(0);
        device.start(0);
        let mut harness = Self { host, device };
        harness.settle(0);
        assert_eq!(harness.host.setup_status(), SetupStatus::Ready);
        assert_eq!(harness.device.setup_status(), SetupStatus::Ready);
        harness
    }

    /// Exchanges all queued packets in both directions until nothing is left.
    fn settle(&mut self, now_ms: u64) {
        for _ in 0..8 {
            let to_device = drain(&mut self.host, now_ms);
            for packet in &to_device {
                self.device.feed(packet, now_ms);
            }
            let to_host = drain(&mut self.device, now_ms);
            for packet in &to_host {
                self.host.feed(packet, now_ms);
            }
            if to_device.is_empty() && to_host.is_empty() {
                break;
            }
        }
    }
}

/// Drains every queued packet from a service as encoded wire bytes.
fn drain(service: &mut Peer, now_ms: u64) -> Vec<Vec<u8>> {
    let mut buffer = [0u8; 512];
    let mut packets = Vec::new();
    while let Some(packet) = service.next_outbound(now_ms) {
        let length = packet.encode_into(&mut buffer).unwrap();
        packets.push(buffer[..length].to_vec());
    }
    packets
}

/// Encodes a command payload the way the host would.
fn payload<T: CdpValue>(value: &T) -> Vec<u8> {
    let mut buffer = [0u8; 64];
    let length = value.encode_to_slice(&mut buffer).unwrap();
    buffer[..length].to_vec()
}

#[test]
fn both_peers_reach_ready_through_the_symmetric_handshake() {
    let harness = Harness::connected();
    assert!(harness.host.is_ready());
    assert!(harness.device.is_ready());
}

#[test]
fn a_submitted_command_is_accepted_and_dispatched_once() {
    let mut harness = Harness::connected();

    let sequence = harness
        .host
        .submit(MoveTo::ID, &payload(&MoveTo { x: 1.0, y: -2.0 }), 0)
        .unwrap();
    harness.settle(0);

    let incoming = harness.device.next_incoming().expect("device dispatched");
    assert_eq!(incoming.sequence, sequence);
    assert_eq!(
        incoming.command,
        TestCommand::MoveTo(MoveTo { x: 1.0, y: -2.0 })
    );
    assert_eq!(harness.device.next_incoming(), None);

    let events: Vec<_> = std::iter::from_fn(|| harness.host.next_event()).collect();
    assert!(events.contains(&Event::AcceptanceConfirmed { sequence }));
}

#[test]
fn a_retransmitted_command_is_acknowledged_but_not_dispatched_twice() {
    let mut harness = Harness::connected();

    harness.host.submit(Stop::ID, &[], 0).unwrap();
    let command_packet = drain(&mut harness.host, 0)
        .into_iter()
        .next()
        .expect("the command was queued");

    // The acceptance response is lost, so the sender retransmits. The receiver
    // sees the same sequence twice.
    harness.device.feed(&command_packet, 0);
    harness.device.feed(&command_packet, 0);

    let dispatched = std::iter::from_fn(|| harness.device.next_incoming()).count();
    assert_eq!(dispatched, 1, "the duplicate must not run again");
    assert_eq!(
        drain(&mut harness.device, 0).len(),
        2,
        "each copy earns an acceptance response"
    );
}

#[test]
fn an_unknown_command_is_rejected_without_dispatching() {
    let mut harness = Harness::connected();

    harness.host.submit(0x0999, &[], 0).unwrap();
    harness.settle(0);

    assert_eq!(harness.device.next_incoming(), None);
    let events: Vec<_> = std::iter::from_fn(|| harness.host.next_event()).collect();
    assert!(events.contains(&Event::CommandRejected {
        sequence: cdp::Sequence::new(1).unwrap(),
        reason: RejectReason::UnknownType,
    }));
}

#[test]
fn submitting_before_setup_is_refused() {
    let mut host = Peer::new(cdp::service::Config::new(HOST_SESSION)).unwrap();
    assert_eq!(
        host.submit(Stop::ID, &[], 0),
        Err(SubmissionError::NotReady)
    );
}

#[test]
fn a_lost_acceptance_is_recovered_from_the_peer_position_on_reconnect() {
    let mut harness = Harness::connected();

    // The command reaches the device, which accepts it, but the response never
    // reaches the host.
    harness.host.submit(Stop::ID, &[], 0).unwrap();
    let command_packet = drain(&mut harness.host, 0).into_iter().next().unwrap();
    harness.device.feed(&command_packet, 0);
    assert!(harness.device.next_incoming().is_some());

    // The link drops and both sides reconnect with new handshakes.
    harness.host.disconnected();
    harness.device.disconnected();
    harness.host.start(100);
    harness.device.start(100);
    harness.settle(100);

    let events: Vec<_> = std::iter::from_fn(|| harness.host.next_event()).collect();
    assert!(
        events.contains(&Event::AcceptanceConfirmed {
            sequence: cdp::Sequence::new(1).unwrap()
        }),
        "the peer's retained position should confirm the lost acceptance: {events:?}"
    );
    assert_eq!(harness.device.next_incoming(), None, "no second dispatch");
}

#[test]
fn a_peer_reporting_no_position_does_not_falsely_lose_continuity() {
    let mut harness = Harness::connected();

    // The command is in flight and has not reached the device.
    harness.host.submit(Stop::ID, &[], 0).unwrap();
    let _ = drain(&mut harness.host, 0);

    // The device begins a fresh handshake. It has accepted nothing, so its
    // announced position is zero and its tracked-peer field is meaningless.
    harness.device.start(10);
    harness.settle(10);

    let events: Vec<_> = std::iter::from_fn(|| harness.host.next_event()).collect();
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::ContinuityLost { .. })),
        "position zero must not be read as continuity loss: {events:?}"
    );
    assert!(matches!(
        harness.host.outbound_status(),
        cdp::service::OutboundStatus::AwaitingAcceptance { .. }
    ));
}

#[test]
fn a_peer_that_forgot_its_position_reports_continuity_loss() {
    let mut harness = Harness::connected();

    harness.host.submit(Stop::ID, &[], 0).unwrap();
    let command_packet = drain(&mut harness.host, 0).into_iter().next().unwrap();

    // The device reboots before receiving the command and comes back with a new
    // session identity and no retained position.
    let mut restarted = Peer::new(cdp::service::Config::new([9; 16])).unwrap();
    restarted.start(100);
    harness.host.disconnected();
    harness.host.start(100);
    harness.settle(100);

    // Only the host's packets matter here; the restarted device replaces it.
    harness.device = restarted;
    harness.settle(100);

    let events: Vec<_> = std::iter::from_fn(|| harness.host.next_event()).collect();
    assert!(
        events.contains(&Event::ContinuityLost {
            sequence: cdp::Sequence::new(1).unwrap()
        }),
        "a changed peer session must surface continuity loss: {events:?}"
    );
    let status = harness.host.outbound_status();
    assert_eq!(
        status,
        cdp::service::OutboundStatus::Unconfirmed {
            sequence: cdp::Sequence::new(1).unwrap(),
            reason: UnconfirmedReason::ContinuityLost,
        }
    );
    let _ = command_packet;
}

#[test]
fn reconnect_retains_duplicate_suppression_without_a_stale_ack() {
    let mut harness = Harness::connected();
    harness.host.submit(Stop::ID, &[], 0).unwrap();
    let command = drain(&mut harness.host, 0).remove(0);
    harness.device.feed(&command, 0);
    assert!(harness.device.next_incoming().is_some());
    // Lose the ACK; recovery must use tracking, not a leftover outbox packet.
    let _ = drain(&mut harness.device, 0);
    harness.host.disconnected();
    harness.device.disconnected();
    harness.host.start(100);
    harness.device.start(100);
    harness.settle(100);
    harness.device.feed(&command, 100);
    assert!(harness.device.next_incoming().is_none());
    assert_eq!(
        harness.host.outbound_status(),
        cdp::service::OutboundStatus::Idle
    );
}

#[test]
fn reconnect_does_not_confirm_another_history_or_an_impossible_position() {
    for (tracked_peer_session, last_accepted) in [([9; 16], 1), (HOST_SESSION, 2)] {
        let mut harness = Harness::connected();
        harness.host.submit(Stop::ID, &[], 0).unwrap();
        let setup = cdp::base::Setup {
            session: DEVICE_SESSION,
            attempt: 2,
            max_receive_payload: 256,
            tracked_peer_session,
            last_accepted: cdp::Sequence::new(last_accepted).unwrap(),
        };
        let mut payload = [0; 41];
        setup.encode_to_slice(&mut payload).unwrap();
        let header = cdp::Header {
            version: 1,
            frame: cdp::FrameKind::Control,
            ack_required: false,
            id: cdp::base::SETUP_ID,
            sequence: 0,
            payload_length: 41,
        };
        let mut wire = [0; 55];
        cdp::encode_packet(header, &payload, &mut wire).unwrap();
        harness.host.feed(&wire, 100);
        assert!(matches!(
            harness.host.outbound_status(),
            cdp::service::OutboundStatus::Unconfirmed {
                reason: UnconfirmedReason::ContinuityLost,
                ..
            }
        ));
    }
}
