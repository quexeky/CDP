//! Running the service on an Embassy async executor.
//!
//! The driver owns no executor and spawns nothing. One [`Service::step`] writes
//! every queued packet, waits briefly for inbound bytes, and advances the retry
//! timers. An application loop calls it and handles accepted commands between
//! steps, so a single task owns the service and no lock is needed:
//!
//! ```ignore
//! loop {
//!     service.step(&mut rx, &mut tx, &mut scratch, &clock).await?;
//!     while let Some(incoming) = service.next_incoming() {
//!         // run the command on the hardware
//!     }
//! }
//! ```

use embassy_time::{with_timeout, Duration};
use embedded_io_async::{Read, Write};

use crate::schema::Schema;
use crate::service::Service;

/// A monotonic millisecond clock, supplied by the platform.
pub trait Clock {
    /// Milliseconds since an arbitrary fixed start.
    fn now_ms(&self) -> u64;
}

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
