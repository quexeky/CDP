//! Driving a device from a host program.

use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

use cdp::schema::Schema;
use cdp::service::{
    Config, ConfigError, Event, IncomingCommand, Service, SubmissionError, UnconfirmedReason,
};
use cdp::Sequence;

/// Largest framed packet the host runner will encode, in bytes. A payload must
/// therefore be at most `MAX_PACKET_LEN - 14`.
pub const MAX_PACKET_LEN: usize = 1024;

/// The outcome of submitting one command.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Acceptance {
    /// The device took responsibility for the command.
    Confirmed(Sequence),
    /// The device refused the command permanently.
    Rejected {
        sequence: Sequence,
        reason: cdp::base::RejectReason,
    },
    /// Acceptance was never confirmed: no response, or continuity was lost.
    Unconfirmed {
        sequence: Sequence,
        reason: UnconfirmedReason,
    },
}

/// What went wrong while driving the link.
#[derive(Debug)]
pub enum ConnectionError {
    /// The transport failed.
    Transport(io::Error),
    /// The service could not be configured.
    Config(ConfigError),
    /// The command was refused locally before any bytes were sent.
    Submit(SubmissionError),
    /// A packet needed more room than [`MAX_PACKET_LEN`].
    PacketTooLarge,
}

impl std::fmt::Display for ConnectionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConnectionError::Transport(error) => write!(f, "transport error: {error}"),
            ConnectionError::Config(error) => write!(f, "invalid configuration: {error:?}"),
            ConnectionError::Submit(error) => write!(f, "command refused locally: {error:?}"),
            ConnectionError::PacketTooLarge => write!(f, "packet exceeded {MAX_PACKET_LEN} bytes"),
        }
    }
}

impl std::error::Error for ConnectionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ConnectionError::Transport(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for ConnectionError {
    fn from(error: io::Error) -> Self {
        ConnectionError::Transport(error)
    }
}

impl From<ConfigError> for ConnectionError {
    fn from(error: ConfigError) -> Self {
        ConnectionError::Config(error)
    }
}

impl From<SubmissionError> for ConnectionError {
    fn from(error: SubmissionError) -> Self {
        ConnectionError::Submit(error)
    }
}

/// A CDP service bound to a transport.
///
/// The driver is deliberately single-threaded: every `pump` writes whatever is
/// queued, reads whatever the transport offers, and advances the retry timers.
/// A script can therefore interleave device traffic with its own work instead of
/// sharing state across threads.
pub struct Connection<
    S: Schema,
    T: Read + Write,
    const P: usize = 256,
    const CONTROL_OUT: usize = 4,
    const APP_OUT: usize = 4,
    const IN: usize = 4,
    const EVENTS: usize = 8,
> {
    service: Service<S, P, CONTROL_OUT, APP_OUT, IN, EVENTS>,
    transport: T,
    started: Instant,
    scratch: [u8; MAX_PACKET_LEN],
}

impl<
        S: Schema,
        T: Read + Write,
        const P: usize,
        const CONTROL_OUT: usize,
        const APP_OUT: usize,
        const IN: usize,
        const EVENTS: usize,
    > Connection<S, T, P, CONTROL_OUT, APP_OUT, IN, EVENTS>
{
    /// Binds a service to a transport.
    pub fn new(transport: T, config: Config) -> Result<Self, ConnectionError> {
        Ok(Self {
            service: Service::new(config)?,
            transport,
            started: Instant::now(),
            scratch: [0u8; MAX_PACKET_LEN],
        })
    }

    /// Direct access to the service, for scripts that need more control.
    pub fn service_mut(&mut self) -> &mut Service<S, P, CONTROL_OUT, APP_OUT, IN, EVENTS> {
        &mut self.service
    }

    /// The underlying transport, for inspection or reuse.
    pub fn transport(&self) -> &T {
        &self.transport
    }

    /// Consumes the connection, returning the transport.
    pub fn into_transport(self) -> T {
        self.transport
    }

    /// Whether both peers have completed setup.
    pub fn is_ready(&self) -> bool {
        self.service.is_ready()
    }

    /// Milliseconds since this connection started.
    pub fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    /// Does one round of I/O: write queued packets, read available bytes, tick.
    pub fn pump(&mut self) -> Result<(), ConnectionError> {
        let now = self.now_ms();

        while let Some(packet) = self.service.next_outbound(now) {
            let length = packet
                .encode_into(&mut self.scratch)
                .map_err(|_| ConnectionError::PacketTooLarge)?;
            self.transport.write_all(&self.scratch[..length])?;
        }

        // A read that returns no bytes is normal: the serial port is in timeout
        // mode, so the driver loops rather than blocking retransmissions.
        let mut inbound = [0u8; 128];
        match self.transport.read(&mut inbound) {
            Ok(0) => {}
            Ok(filled) => self.service.feed(&inbound[..filled], self.now_ms()),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) if error.kind() == io::ErrorKind::TimedOut => {}
            Err(error) => return Err(ConnectionError::Transport(error)),
        }

        self.service.tick(self.now_ms());
        Ok(())
    }

    /// Starts a handshake and pumps until setup completes or `timeout` expires.
    pub fn connect(&mut self, timeout: Duration) -> Result<bool, ConnectionError> {
        self.service.start(self.now_ms());
        self.pump_until(timeout, |service| service.is_ready())
    }

    /// Submits a command and pumps until its acceptance is resolved.
    ///
    /// Returns [`Acceptance::Unconfirmed`] rather than an error when the device
    /// simply did not answer in time; the caller decides how much that matters.
    pub fn submit(
        &mut self,
        id: u16,
        payload: &[u8],
        timeout: Duration,
    ) -> Result<Acceptance, ConnectionError> {
        let sequence = self.service.submit(id, payload, self.now_ms())?;
        let deadline = Instant::now() + timeout;

        loop {
            self.pump()?;
            if let Some(outcome) = self.take_outcome(sequence) {
                return Ok(outcome);
            }
            if Instant::now() >= deadline {
                return Ok(Acceptance::Unconfirmed {
                    sequence,
                    reason: UnconfirmedReason::RetriesExhausted,
                });
            }
        }
    }

    /// Removes the next status change, for scripts that drive manually.
    pub fn next_event(&mut self) -> Option<Event> {
        self.service.next_event()
    }

    /// Removes the next command the device sent to this peer.
    pub fn next_incoming(&mut self) -> Option<IncomingCommand<S::Command>> {
        self.service.next_incoming()
    }

    /// Pumps until `done` holds or `timeout` expires.
    fn pump_until(
        &mut self,
        timeout: Duration,
        done: impl Fn(&Service<S, P, CONTROL_OUT, APP_OUT, IN, EVENTS>) -> bool,
    ) -> Result<bool, ConnectionError> {
        let deadline = Instant::now() + timeout;
        loop {
            self.pump()?;
            if done(&self.service) {
                return Ok(true);
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
        }
    }

    /// Scans status events for this command's outcome.
    fn take_outcome(&mut self, sequence: Sequence) -> Option<Acceptance> {
        while let Some(event) = self.service.next_event() {
            match event {
                Event::AcceptanceConfirmed { sequence: done } if done == sequence => {
                    return Some(Acceptance::Confirmed(sequence));
                }
                Event::CommandRejected {
                    sequence: done,
                    reason,
                } if done == sequence => {
                    return Some(Acceptance::Rejected { sequence, reason });
                }
                Event::AcceptanceUnconfirmed {
                    sequence: done,
                    reason,
                } if done == sequence => {
                    return Some(Acceptance::Unconfirmed { sequence, reason });
                }
                Event::ContinuityLost { sequence: done } if done == sequence => {
                    return Some(Acceptance::Unconfirmed {
                        sequence,
                        reason: UnconfirmedReason::ContinuityLost,
                    });
                }
                _ => {}
            }
        }
        None
    }
}
