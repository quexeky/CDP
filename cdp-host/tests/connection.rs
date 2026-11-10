//! Drives the host `Connection` against a real device `Service` in memory.
//!
//! The loopback owns the device side and pumps it whenever the host writes, so
//! the two services complete a handshake and exchange a command with no threads,
//! sockets, or timing assumptions.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

use cdp::service::{Config, Service};
use cdp::{CdpMessage, CdpValue};
use cdp_host::{Acceptance, Connection};

#[derive(CdpValue, CdpMessage, Clone, Copy, PartialEq, Debug)]
#[cdp(id = 0x0100, kind = command)]
struct Start;

#[derive(CdpValue, CdpMessage, Clone, Copy, PartialEq, Debug)]
#[cdp(id = 0x0101, kind = command)]
struct Stop;

cdp::cdp_schema! {
    pub enum TestCommand {
        Start,
        Stop,
    }
}

/// The device side, plus the bytes it produced but the host has not read.
struct Loopback {
    device: Service<TestCommand, 256>,
    to_host: VecDeque<u8>,
    dispatched: Vec<TestCommand>,
    started: Instant,
    device_started: bool,
}

impl Loopback {
    fn new() -> Self {
        let device = Service::new(Config::new([2; 16])).expect("valid config");
        Self {
            device,
            to_host: VecDeque::new(),
            dispatched: Vec::new(),
            started: Instant::now(),
            device_started: false,
        }
    }

    fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    /// Runs the device until it has nothing queued, collecting whatever it sends.
    fn pump_device(&mut self) {
        if !self.device_started {
            self.device.start(self.now_ms());
            self.device_started = true;
        }

        self.device.tick(self.now_ms());
        let mut scratch = [0u8; 512];
        while let Some(packet) = self.device.next_outbound(self.now_ms()) {
            let length = packet.encode_into(&mut scratch).expect("packet fits");
            self.to_host.extend(&scratch[..length]);
        }
        while let Some(incoming) = self.device.next_incoming() {
            self.dispatched.push(incoming.command);
        }
    }
}

impl Read for Loopback {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.pump_device();
        let count = buffer.len().min(self.to_host.len());
        for slot in buffer.iter_mut().take(count) {
            *slot = self.to_host.pop_front().unwrap_or(0);
        }
        Ok(count)
    }
}

impl Write for Loopback {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.device.feed(buffer, self.now_ms());
        self.pump_device();
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

type Host = Connection<TestCommand, Loopback>;

#[test]
fn a_host_command_reaches_the_device_and_is_accepted() {
    let mut link = Host::new(Loopback::new(), Config::new([1; 16])).unwrap();
    assert!(
        link.connect(Duration::from_secs(1)).unwrap(),
        "setup completes"
    );

    let acceptance = link.submit(Start::ID, &[], Duration::from_secs(1)).unwrap();
    assert!(
        matches!(acceptance, Acceptance::Confirmed(_)),
        "{acceptance:?}"
    );
    assert_eq!(link.transport().dispatched, vec![TestCommand::Start(Start)]);
}

#[test]
fn submitting_before_setup_is_refused_locally() {
    let mut link = Host::new(Loopback::new(), Config::new([1; 16])).unwrap();
    let outcome = link.submit(Stop::ID, &[], Duration::from_millis(50));
    assert!(outcome.is_err(), "no handshake means no submission");
}
