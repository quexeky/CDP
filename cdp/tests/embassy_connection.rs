#![cfg(feature = "embassy")]

use cdp::embassy::{CommandInbox, Connection};
use cdp::service::{Config, OutboundStatus, Service};
use cdp::{CdpMessage, CdpValue};
use embassy_futures::select::{select, Either};
use embassy_time::{with_timeout, Duration, Timer};
use embedded_io_async::{ErrorType, Read, Write};
use futures::channel::mpsc::{unbounded, UnboundedReceiver, UnboundedSender};
use futures::StreamExt;
use std::convert::Infallible;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

#[derive(CdpValue, CdpMessage, Clone, Debug, PartialEq)]
#[cdp(id = 0x100, kind = command)]
struct MoveTo {
    x: u32,
}
cdp::cdp_schema! { pub enum Commands { MoveTo } }

struct Reader(UnboundedReceiver<Vec<u8>>);
struct Writer(UnboundedSender<Vec<u8>>);
impl ErrorType for Reader {
    type Error = Infallible;
}
impl ErrorType for Writer {
    type Error = Infallible;
}
impl Read for Reader {
    async fn read(&mut self, out: &mut [u8]) -> Result<usize, Infallible> {
        let bytes = self.0.next().await.unwrap();
        out[..bytes.len()].copy_from_slice(&bytes);
        Ok(bytes.len())
    }
}
impl Write for Writer {
    async fn write(&mut self, bytes: &[u8]) -> Result<usize, Infallible> {
        self.0.unbounded_send(bytes.to_vec()).unwrap();
        Ok(bytes.len())
    }
    async fn flush(&mut self) -> Result<(), Infallible> {
        Ok(())
    }
}

/// The application is deliberately slow: acceptance and a second command must
/// still progress while it is busy. Base traffic must never reach the inbox.
#[test]
fn application_awaits_typed_commands_without_driving_the_protocol() {
    futures::executor::block_on(async {
        let (to_device, device_rx) = unbounded();
        let (device_tx, mut from_device) = unbounded();
        let mut device = Connection::<Commands, _, _>::new(
            Reader(device_rx),
            Writer(device_tx),
            Config::new([2; 16]),
        )
        .unwrap();
        let commands = CommandInbox::<Commands, 1>::new();
        let busy = Arc::new(AtomicBool::new(false));
        let application = async {
            assert_eq!(commands.receive().await, Commands::MoveTo(MoveTo { x: 42 }));
            busy.store(true, Ordering::SeqCst);
            Timer::after(Duration::from_secs(5)).await;
            panic!("peer should finish while application is still busy");
        };
        let peer = async {
            let mut host = Service::<Commands, 256>::new(Config::new([1; 16])).unwrap();
            host.start(0);
            let mut decoder = cdp::FrameDecoder::<256>::new();
            let mut sent = 0;
            let mut outstanding = false;
            loop {
                let mut scratch = [0; 270];
                while let Some(packet) = host.next_outbound(0) {
                    let len = packet.encode_into(&mut scratch).unwrap();
                    to_device.unbounded_send(scratch[..len].to_vec()).unwrap();
                }
                if host.is_ready() && !outstanding && sent < 7 {
                    host.submit(MoveTo::ID, &42u32.to_be_bytes(), 0).unwrap();
                    outstanding = true;
                    sent += 1;
                    continue;
                }
                if outstanding && host.outbound_status() == OutboundStatus::Idle {
                    outstanding = false;
                    continue;
                }
                let bytes = from_device.next().await.unwrap();
                host.feed(&bytes, 0);
                let mut backpressure = false;
                decoder.feed(&bytes, |header, payload| {
                    if header.id == cdp::base::COMMAND_REJECTED_ID {
                        let rejected =
                            cdp::base::CommandRejected::decode_from_slice(payload).unwrap();
                        assert_eq!(rejected.reason, cdp::base::RejectReason::Busy);
                        backpressure = true;
                    }
                });
                if backpressure {
                    assert_eq!(sent, 7, "one running + one inbox + four service commands");
                    assert!(busy.load(Ordering::SeqCst));
                    return;
                }
            }
        };
        let background = select(device.run(&commands), application);
        let result = with_timeout(Duration::from_secs(2), select(peer, background)).await;
        assert!(matches!(result, Ok(Either::First(()))));
    });
}

struct StalledWriter;
impl ErrorType for StalledWriter {
    type Error = Infallible;
}
impl Write for StalledWriter {
    async fn write(&mut self, _: &[u8]) -> Result<usize, Infallible> {
        core::future::pending().await
    }
    async fn flush(&mut self) -> Result<(), Infallible> {
        Ok(())
    }
}

/// A blocked transmit half must not prevent reading and accepting commands.
#[test]
fn stalled_write_does_not_stop_receiving() {
    futures::executor::block_on(async {
        let (input, rx) = unbounded();
        let send = |id, payload: &[u8]| {
            let header = cdp::Header {
                version: 1,
                frame: if id < 256 {
                    cdp::FrameKind::Control
                } else {
                    cdp::FrameKind::Request
                },
                ack_required: id >= 256,
                id,
                sequence: if id < 256 { 0 } else { 1 },
                payload_length: payload.len() as u16,
            };
            let mut wire = [0; 64];
            let length = cdp::encode_packet(header, payload, &mut wire).unwrap();
            input.unbounded_send(wire[..length].to_vec()).unwrap();
        };
        let mut payload = [0; 41];
        let setup = cdp::base::Setup {
            session: [1; 16],
            attempt: 1,
            max_receive_payload: 256,
            tracked_peer_session: [0; 16],
            last_accepted: cdp::Sequence::ZERO,
        };
        let length = setup.encode_to_slice(&mut payload).unwrap();
        send(cdp::base::SETUP_ID, &payload[..length]);
        let confirm = cdp::base::SetupConfirm {
            announcer_session: [2; 16],
            announcer_attempt: 1,
            confirmer_session: [1; 16],
            confirmer_attempt: 1,
        };
        let length = confirm.encode_to_slice(&mut payload).unwrap();
        send(cdp::base::SETUP_CONFIRM_ID, &payload[..length]);
        send(MoveTo::ID, &42u32.to_be_bytes());
        let mut connection =
            Connection::<Commands, _, _>::new(Reader(rx), StalledWriter, Config::new([2; 16]))
                .unwrap();
        let inbox = CommandInbox::<Commands>::new();
        let result = with_timeout(
            Duration::from_secs(1),
            select(inbox.receive(), connection.run(&inbox)),
        )
        .await;
        assert!(matches!(
            result,
            Ok(Either::First(Commands::MoveTo(MoveTo { x: 42 })))
        ));
    });
}
