//! Transport ownership and an asynchronous application command inbox.

use core::future::pending;

use embassy_futures::select::{select3, Either3};
use embassy_sync::blocking_mutex::raw::{CriticalSectionRawMutex, NoopRawMutex};
use embassy_sync::channel::Channel;
use embassy_time::{Duration, Timer};
use embedded_io_async::{Read, Write};

use super::{Clock, EmbassyClock};
use crate::schema::Schema;
use crate::service::{Config, ConfigError, IncomingCommand, OutPacket, Service};

/// Bounded application inbox. Only the connection produces commands; the
/// application awaits them without handling setup, timers, or acknowledgements.
///
/// A full inbox leaves commands in the service's bounded acceptance queue. When
/// that also fills, reliable senders receive Busy rather than losing commands.
/// Capacity is additional to the service's four waiting commands.
pub struct CommandInbox<C, const N: usize = 4> {
    channel: Channel<CriticalSectionRawMutex, IncomingCommand<C>, N>,
}

impl<C, const N: usize> CommandInbox<C, N> {
    /// Creates an empty inbox. N must be nonzero.
    pub const fn new() -> Self {
        assert!(N > 0, "command inbox capacity must be nonzero");
        Self {
            channel: Channel::new(),
        }
    }

    /// Waits for the next application command. Safe to cancel while waiting.
    pub async fn receive(&self) -> C {
        self.receive_with_metadata().await.command
    }

    /// Waits for a command including its protocol sequence identity.
    pub async fn receive_with_metadata(&self) -> IncomingCommand<C> {
        self.channel.receive().await
    }
}

impl<C, const N: usize> Default for CommandInbox<C, N> {
    fn default() -> Self {
        Self::new()
    }
}

/// A terminal transport failure. Read and write halves can have different errors.
#[derive(Debug)]
pub enum ConnectionError<R, W> {
    Read(R),
    Write(W),
    Closed,
}

/// Embassy connection with owned transport halves and a default Embassy clock.
///
/// Run communication alongside your command-handling future using an executor
/// task or a join/select combinator. No application scratch buffer, manual start,
/// timer ticks, or base-protocol dispatch is required. Preserve this object across
/// ordinary reconnects if its command-tracking session identity is retained.
pub struct Connection<S: Schema, R, W, C = EmbassyClock, const P: usize = 256> {
    service: Service<S, P>,
    reader: R,
    writer: W,
    clock: C,
}

impl<S: Schema, R, W, const P: usize> Connection<S, R, W, EmbassyClock, P> {
    /// Validates configuration and binds the read/write halves to the service.
    pub fn new(reader: R, writer: W, config: Config) -> Result<Self, ConfigError> {
        Ok(Self {
            service: Service::new(config)?,
            reader,
            writer,
            clock: EmbassyClock,
        })
    }
}

impl<S: Schema, R, W, C, const P: usize> Connection<S, R, W, C, P> {
    /// Replaces the default clock without changing protocol or transport state.
    pub fn with_clock<D: Clock>(self, clock: D) -> Connection<S, R, W, D, P> {
        Connection {
            service: self.service,
            reader: self.reader,
            writer: self.writer,
            clock,
        }
    }

    /// Accesses protocol state before running or after a transport failure.
    pub fn service(&self) -> &Service<S, P> {
        &self.service
    }

    /// Lower-level control when communication is not currently running.
    pub fn service_mut(&mut self) -> &mut Service<S, P> {
        &mut self.service
    }
}

impl<S: Schema, R: Read, W: Write, C: Clock, const P: usize> Connection<S, R, W, C, P> {
    /// Runs protocol processing until a transport half fails or reaches EOF.
    ///
    /// The reader and writer run independently: a stalled write does not cancel
    /// a read or prevent receiving. All channels and protocol queues are bounded.
    /// A full application inbox does not stop setup/ACK/retry processing.
    ///
    /// Cancel only when closing the transport: a write may be partial. This method
    /// is not a periodic polling operation. After failure, re-establish/flush the
    /// transport before running again; a handshake is started automatically.
    pub async fn run<const N: usize>(
        &mut self,
        commands: &CommandInbox<S::Command, N>,
    ) -> Result<(), ConnectionError<R::Error, W::Error>> {
        let received: Channel<NoopRawMutex, ReadChunk, 1> = Channel::new();
        let outgoing: Channel<NoopRawMutex, OutPacket<P>, 1> = Channel::new();
        self.service.disconnected();
        self.service.start(self.clock.now_ms());

        let receive = async {
            loop {
                let mut chunk = ReadChunk {
                    bytes: [0; 64],
                    len: 0,
                };
                chunk.len = self
                    .reader
                    .read(&mut chunk.bytes)
                    .await
                    .map_err(ConnectionError::Read)?;
                if chunk.len == 0 {
                    return Err(ConnectionError::Closed);
                }
                received.send(chunk).await;
            }
        };
        let transmit = async {
            loop {
                let packet = outgoing.receive().await;
                write_packet(&mut self.writer, &packet)
                    .await
                    .map_err(ConnectionError::Write)?;
            }
            #[allow(unreachable_code)]
            Ok(())
        };
        let protocol = drive_protocol(
            &mut self.service,
            &self.clock,
            commands,
            &received,
            &outgoing,
        );
        match select3(receive, transmit, protocol).await {
            Either3::First(result) | Either3::Second(result) => result,
            Either3::Third(never) => never,
        }
    }
}

struct ReadChunk {
    bytes: [u8; 64],
    len: usize,
}

/// Keeps protocol work progressing independently of transport read/write futures.
async fn drive_protocol<S: Schema, C: Clock, const P: usize, const N: usize>(
    service: &mut Service<S, P>,
    clock: &C,
    commands: &CommandInbox<S::Command, N>,
    received: &Channel<NoopRawMutex, ReadChunk, 1>,
    outgoing: &Channel<NoopRawMutex, OutPacket<P>, 1>,
) -> ! {
    let mut packet = None;
    loop {
        // Move only what fits. The channel has no public producer, so its free
        // space cannot be stolen between this check and try_send.
        while !commands.channel.is_full() {
            let Some(command) = service.next_incoming() else {
                break;
            };
            let _ = commands.channel.try_send(command);
        }
        service.tick(clock.now_ms());
        if packet.is_none() {
            packet = service.next_outbound(clock.now_ms());
        }

        let send = async {
            match packet.as_ref() {
                Some(packet) => outgoing.send(packet.clone()).await,
                None => pending().await,
            }
        };
        match select3(
            send,
            received.receive(),
            Timer::after(Duration::from_millis(service.retry_interval_ms().max(1))),
        )
        .await
        {
            Either3::First(()) => packet = None,
            Either3::Second(chunk) => service.feed(&chunk.bytes[..chunk.len], clock.now_ms()),
            Either3::Third(()) => {}
        }
    }
}

/// Writes framing in slices, avoiding a caller-sized scratch buffer.
async fn write_packet<W: Write, const P: usize>(
    writer: &mut W,
    packet: &OutPacket<P>,
) -> Result<(), W::Error> {
    let header = packet.header().encode();
    let mut checksum = cdp_core::crc::Crc32::new();
    checksum.update(&header);
    checksum.update(packet.payload());
    writer.write_all(&crate::MAGIC).await?;
    writer.write_all(&header).await?;
    writer.write_all(packet.payload()).await?;
    writer.write_all(&checksum.finish().to_be_bytes()).await?;
    writer.flush().await
}
