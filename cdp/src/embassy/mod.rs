//! Running the service on an Embassy async executor.
//!
//! Start here: [`Connection`] owns the transport and runs the protocol, while
//! [`CommandInbox::receive`] gives the application typed commands to match on.
//! Poll `connection.run(&commands)` alongside your application's receive loop
//! (using separate tasks or an Embassy select/join combinator). Setup, ACKs,
//! duplicate suppression and retries stay inside CDP. [`EmbassyClock`] is used
//! automatically; [`Connection::with_clock`] allows a custom clock.
//!
//! [`Service::step`] remains available for manual integration. It is lower-level:
//! it may return after control traffic or a timeout with **no application command**.
//! Never unwrap `Service::next_incoming()` merely because `step` succeeded.
//! Unlike `Connection::run`, `step` cancels reads on timeout and therefore requires
//! a cancellation-safe reader. Its caller must keep polling it during application
//! work; moving a slow handler outside `step` alone does not achieve concurrency.

mod connection;
pub use connection::{CommandInbox, Connection, ConnectionError};

use embassy_time::{with_timeout, Duration};
use embedded_io_async::{Read, Write};

use crate::schema::Schema;
use crate::service::Service;

/// A monotonic millisecond clock, supplied by the platform.
pub trait Clock {
    /// Milliseconds since an arbitrary fixed start.
    fn now_ms(&self) -> u64;
}

/// The default clock: Embassy's executor time, which the platform driver feeds.
///
/// It holds no state and reads the current instant on every call, so pass it by
/// reference rather than capturing a timestamp. Supply another [`Clock`] when the
/// platform keeps time somewhere else.
#[derive(Clone, Copy, Debug, Default)]
pub struct EmbassyClock;

impl EmbassyClock {
    /// Creates the clock.
    pub const fn new() -> Self {
        Self
    }
}

impl Clock for EmbassyClock {
    fn now_ms(&self) -> u64 {
        embassy_time::Instant::now().as_millis()
    }
}

/// A ready-to-use [`EmbassyClock`], for passing as `&EMBASSY_CLOCK`.
pub const EMBASSY_CLOCK: EmbassyClock = EmbassyClock;

/// Why the run loop stopped.
#[derive(Debug)]
pub enum RunError<E> {
    /// The transport failed.
    Io(E),
    /// A packet was larger than the caller's scratch buffer.
    ScratchTooSmall,
    /// The transport reached end of stream.
    Closed,
}

impl<
        S: Schema,
        const P: usize,
        const CONTROL_OUT: usize,
        const APP_OUT: usize,
        const IN: usize,
        const EVENTS: usize,
    > Service<S, P, CONTROL_OUT, APP_OUT, IN, EVENTS>
{
    /// Performs one round of I/O: write queued packets, wait for inbound bytes
    /// or the retry deadline, then tick.
    ///
    /// `scratch` must hold the largest framed packet, that is `P + 14` bytes. A
    /// read that returns zero is treated as end of stream; a read that times out
    /// is normal and means the peer sent nothing before the retry was due.
    pub async fn step<R, W, C>(
        &mut self,
        reader: &mut R,
        writer: &mut W,
        scratch: &mut [u8],
        clock: &C,
    ) -> Result<(), RunError<R::Error>>
    where
        R: Read,
        W: Write<Error = R::Error>,
        C: Clock,
    {
        let mut inbound = [0u8; 64];

        // 1. Write everything currently queued.
        while let Some(packet) = self.next_outbound(clock.now_ms()) {
            let length = packet
                .encode_into(scratch)
                .map_err(|_| RunError::ScratchTooSmall)?;
            writer
                .write_all(&scratch[..length])
                .await
                .map_err(RunError::Io)?;
        }
        writer.flush().await.map_err(RunError::Io)?;

        // 2. Wait briefly for inbound bytes, or for the retransmission timer.
        let wait = Duration::from_millis(self.retry_interval_ms().max(1));
        match with_timeout(wait, reader.read(&mut inbound)).await {
            Ok(Ok(0)) => return Err(RunError::Closed),
            Ok(Ok(filled)) => self.feed(&inbound[..filled], clock.now_ms()),
            Ok(Err(error)) => return Err(RunError::Io(error)),
            Err(_timed_out) => {}
        }

        // 3. Resend anything whose retry interval has elapsed.
        self.tick(clock.now_ms());
        Ok(())
    }
}
