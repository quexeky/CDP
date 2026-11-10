//! The transport-agnostic CDP service state machine.
//!
//! The service owns everything that must be consistent across packets: framing,
//! the setup handshake, command acceptance, and duplicate suppression. It never
//! touches a transport directly, never blocks, and never reads a clock.
//!
//! It is deliberately **not** `async`. Every step here is bounded work over
//! in-memory state with no suspension point, and making it async would force an
//! executor on the tests and on the core. Asynchronous work lives at the
//! transport boundary: the Embassy driver's `step` and the host runner await I/O
//! and delegate to these synchronous methods.
//!
//! A caller drives it in four steps:
//!
//! 1. [`Service::start`] once, to announce the local session.
//! 2. [`Service::feed`] with whatever bytes the transport delivered.
//! 3. [`Service::next_outbound`] to drain packets and write them.
//! 4. [`Service::tick`] on a timer, so retransmissions happen on schedule.
//!
//! Accepted commands surface through [`Service::next_incoming`]; their payloads
//! are already decoded into the schema's command type. Status changes surface
//! through [`Service::next_event`].

use heapless::{Deque, Vec};

use crate::base::{
    self, CommandAccepted, CommandRejected, RejectReason, Setup, SetupConfirm, SetupRejectReason,
    SetupRejected, PROTOCOL_VERSION,
};
use crate::schema::Schema;
use crate::{
    encode_packet, CdpValue, DecoderStats, EncodeError, FrameDecoder, FrameKind, Header, Sequence,
    MAX_SEQUENCE,
};

/// How the service reacts to a new command submission.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SubmissionError {
    /// Setup has not completed, so the peer is not known to be listening.
    NotReady,
    /// The service is already awaiting acceptance for another command.
    Busy,
    /// The command payload does not fit the configured transmit buffer.
    PayloadTooLarge,
    /// The 24-bit command sequence space is exhausted; start a new session.
    SequenceExhausted,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ConfigError {
    /// The advertised receive limit is smaller than mandatory control traffic.
    ReceivePayloadBelowMinimum { configured: usize, minimum: usize },
    /// The advertised receive limit is larger than the decoder buffer.
    ReceivePayloadExceedsBuffer { configured: usize, buffer: usize },
}

/// Service-wide configuration, fixed at construction.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Config {
    /// This peer's session identity. It survives ordinary disconnects and changes
    /// only when command-tracking continuity is lost.
    pub session: [u8; 16],
    /// Largest payload this peer will accept, advertised during setup.
    pub max_receive_payload: u16,
    /// Retransmissions attempted after the initial send before retries stop.
    pub retry_limit: u32,
    /// Milliseconds between retransmissions.
    pub retry_interval_ms: u64,
}

impl Config {
    /// Builds a configuration with the protocol defaults for a session identity.
    pub const fn new(session: [u8; 16]) -> Self {
        Self {
            session,
            max_receive_payload: base::DEFAULT_RECEIVE_PAYLOAD as u16,
            retry_limit: base::DEFAULT_RETRY_LIMIT,
            retry_interval_ms: base::DEFAULT_RETRY_INTERVAL_MS,
        }
    }
}

/// Where setup currently stands.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SetupStatus {
    /// No peer announcement seen yet.
    Announcing,
    /// A peer is known; the exchange is not confirmed on both sides yet.
    Confirming,
    /// Both peers have compatible information and have confirmed each other.
    Ready,
    /// The peer refused setup.
    Rejected(SetupRejectReason),
}

/// Why a submitted command is no longer being retried automatically.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UnconfirmedReason {
    /// The automatic retry budget ran out with no response.
    RetriesExhausted,
    /// The peer's session or tracking state changed, so acceptance is unknown.
    ContinuityLost,
}

/// What the service is doing with the one outstanding reliable command.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OutboundStatus {
    /// No command is awaiting acceptance.
    Idle,
    /// Transmitting and waiting for an acceptance response.
    AwaitingAcceptance {
        sequence: Sequence,
        transmissions: u32,
    },
    /// No longer retrying, and the outcome is unknown.
    Unconfirmed {
        sequence: Sequence,
        reason: UnconfirmedReason,
    },
}

/// A status change for the application to observe.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event {
    SetupReady,
    SetupRejected(SetupRejectReason),
    /// The peer accepted a command. For a recovered command this confirms what
    /// the peer had already stored before a disconnect.
    AcceptanceConfirmed {
        sequence: Sequence,
    },
    /// Automatic retries stopped with acceptance still unknown.
    AcceptanceUnconfirmed {
        sequence: Sequence,
        reason: UnconfirmedReason,
    },
    /// The peer permanently refused the command.
    CommandRejected {
        sequence: Sequence,
        reason: RejectReason,
    },
    /// Retained peer tracking no longer covers the outstanding command.
    ContinuityLost {
        sequence: Sequence,
    },
}

/// An accepted command, decoded into the schema's command type.
#[derive(Clone, Debug, PartialEq)]
pub struct IncomingCommand<C> {
    pub sequence: Sequence,
    pub command: C,
}

/// A packet ready to be written to the transport.
#[derive(Clone, Debug)]
pub struct OutPacket<const P: usize> {
    header: Header,
    payload: Vec<u8, P>,
}

impl<const P: usize> OutPacket<P> {
    /// The packet's header, for logging or filtering.
    pub fn header(&self) -> Header {
        self.header
    }

    /// Encoded payload bytes, for transports that write framing in separate slices.
    pub fn payload(&self) -> &[u8] {
        &self.payload
    }

    /// Writes the framed packet into `buffer`, returning the byte count.
    pub fn encode_into(&self, buffer: &mut [u8]) -> Result<usize, EncodeError> {
        encode_packet(self.header, &self.payload, buffer)
    }
}

/// The transport-facing service.
///
/// Type parameters:
/// - `S`: the application schema that decodes incoming commands.
/// - `P`: receive and transmit payload buffer size, in bytes.
/// - `CONTROL_OUT`: control-response queue depth (setup, acknowledgements).
/// - `APP_OUT`: application-packet queue depth (submitted commands and retries).
/// - `IN`: accepted-command inbox depth.
/// - `EVENTS`: status-event queue depth.
pub struct Service<
    S: Schema,
    const P: usize = 256,
    const CONTROL_OUT: usize = 4,
    const APP_OUT: usize = 4,
    const IN: usize = 4,
    const EVENTS: usize = 8,
> {
    decoder: FrameDecoder<P>,
    core: Core<S, P, CONTROL_OUT, APP_OUT, IN, EVENTS>,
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
    /// Validates the configuration and builds an idle service.
    pub fn new(config: Config) -> Result<Self, ConfigError> {
        let advertised = config.max_receive_payload as usize;
        if advertised < base::MIN_RECEIVE_PAYLOAD {
            return Err(ConfigError::ReceivePayloadBelowMinimum {
                configured: advertised,
                minimum: base::MIN_RECEIVE_PAYLOAD,
            });
        }
        if advertised > P {
            return Err(ConfigError::ReceivePayloadExceedsBuffer {
                configured: advertised,
                buffer: P,
            });
        }
        Ok(Self {
            decoder: FrameDecoder::new(),
            core: Core::new(config),
        })
    }

    /// Begins a handshake: a new attempt number and a fresh announcement.
    pub fn start(&mut self, now_ms: u64) {
        self.core.start(now_ms);
    }

    /// Feeds transport bytes into the framer, handling every valid packet.
    pub fn feed(&mut self, input: &[u8], now_ms: u64) {
        let core = &mut self.core;
        self.decoder.feed(input, |header, payload| {
            core.handle_packet(header, payload, now_ms)
        });
    }

    /// Advances retransmission timers.
    pub fn tick(&mut self, now_ms: u64) {
        self.core.tick(now_ms);
    }

    /// Removes the next packet to write, updating retransmission bookkeeping.
    pub fn next_outbound(&mut self, now_ms: u64) -> Option<OutPacket<P>> {
        self.core.next_outbound(now_ms)
    }

    /// Removes the next accepted command for the application to run.
    pub fn next_incoming(&mut self) -> Option<IncomingCommand<S::Command>> {
        self.core.inbox.pop_front()
    }

    /// Removes the next status change.
    pub fn next_event(&mut self) -> Option<Event> {
        self.core.events.pop_front()
    }

    /// Submits a reliable command for acceptance by the peer.
    pub fn submit(
        &mut self,
        id: u16,
        payload: &[u8],
        now_ms: u64,
    ) -> Result<Sequence, SubmissionError> {
        self.core.submit(id, payload, now_ms)
    }

    /// Discards partial framing and re-enters setup with a new attempt.
    pub fn disconnected(&mut self) {
        self.decoder.reset();
        self.core.disconnected();
    }

    pub fn is_ready(&self) -> bool {
        self.core.is_ready()
    }

    pub fn setup_status(&self) -> SetupStatus {
        self.core.setup_status()
    }

    pub fn outbound_status(&self) -> OutboundStatus {
        self.core.outbound_status()
    }

    /// Millisecond interval between retransmissions.
    pub fn retry_interval_ms(&self) -> u64 {
        self.core.config.retry_interval_ms
    }

    /// Framing counters: valid packets delivered and candidates rejected.
    pub fn stats(&self) -> DecoderStats {
        self.decoder.stats()
    }
}

/// Protocol state and packet handling, separate from the framer so that packet
/// handling can borrow it while the framer reads bytes.
struct Core<
    S: Schema,
    const P: usize,
    const CONTROL_OUT: usize,
    const APP_OUT: usize,
    const IN: usize,
    const EVENTS: usize,
> {
    config: Config,
    setup: SetupState,
    peer: Option<PeerSetup>,
    accepted: Option<AcceptedPosition>,
    pending: Option<Pending<P>>,
    next_sequence: u32,
    ready: bool,
    inbox: Deque<IncomingCommand<S::Command>, IN>,
    control_outbox: Deque<OutPacket<P>, CONTROL_OUT>,
    app_outbox: Deque<OutPacket<P>, APP_OUT>,
    events: Deque<Event, EVENTS>,
}

/// Progress of the local setup announcement.
struct SetupState {
    /// Whether `start` has been called; retransmission only tracks a live handshake.
    started: bool,
    /// Increments for each new handshake, never for a retransmission.
    attempt: u32,
    /// Whether the current announcement is actually being sent.
    announced: bool,
    /// Whether a copy is currently queued for transmission.
    queued: bool,
    /// Completed transmissions of the current announcement.
    transmissions: u32,
    last_sent_ms: u64,
    /// Whether the peer confirmed our announcement.
    peer_confirmed_us: bool,
    /// Set when the peer refused our version.
    rejected: Option<SetupRejectReason>,
}

/// What the peer last told us about itself.
#[derive(Clone, Copy)]
struct PeerSetup {
    session: [u8; 16],
    /// Largest payload the peer accepts; outgoing commands must fit it.
    max_receive_payload: u16,
    /// The peer's memory of our session, which a reported position belongs to.
    tracked_peer_session: [u8; 16],
    /// Highest command sequence the peer accepted from us.
    last_accepted: u32,
}

/// The command position we retain for the current peer.
#[derive(Clone, Copy)]
struct AcceptedPosition {
    peer_session: [u8; 16],
    sequence: u32,
}

/// The one reliable command awaiting acceptance.
struct Pending<const P: usize> {
    id: u16,
    sequence: Sequence,
    peer_session: [u8; 16],
    payload: Vec<u8, P>,
    transmissions: u32,
    last_sent_ms: u64,
    queued: bool,
    state: PendingState,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingState {
    AwaitingAcceptance,
    Unconfirmed(UnconfirmedReason),
}

impl<
        S: Schema,
        const P: usize,
        const CONTROL_OUT: usize,
        const APP_OUT: usize,
        const IN: usize,
        const EVENTS: usize,
    > Core<S, P, CONTROL_OUT, APP_OUT, IN, EVENTS>
{
    const fn new(config: Config) -> Self {
        Self {
            config,
            setup: SetupState {
                started: false,
                attempt: 0,
                announced: false,
                queued: false,
                transmissions: 0,
                last_sent_ms: 0,
                peer_confirmed_us: false,
                rejected: None,
            },
            peer: None,
            accepted: None,
            pending: None,
            next_sequence: 1,
            ready: false,
            inbox: Deque::new(),
            control_outbox: Deque::new(),
            app_outbox: Deque::new(),
            events: Deque::new(),
        }
    }

    // -- Local actions -----------------------------------------------------

    /// Begins a new handshake attempt and announces the local session.
    fn start(&mut self, now_ms: u64) {
        self.setup.started = true;
        self.setup.attempt = self.setup.attempt.wrapping_add(1);
        self.setup.announced = false;
        self.setup.queued = false;
        self.setup.transmissions = 0;
        self.setup.peer_confirmed_us = false;
        self.setup.rejected = None;
        self.peer = None;
        self.announce_setup(now_ms);
        self.refresh_ready();
    }

    /// Queues a setup announcement if one is not already pending.
    fn announce_setup(&mut self, now_ms: u64) {
        let (tracked_peer_session, last_accepted) = match self.accepted {
            Some(position) => (
                position.peer_session,
                Sequence::new(position.sequence).unwrap_or(Sequence::ZERO),
            ),
            None => ([0u8; 16], Sequence::ZERO),
        };
        let setup = Setup {
            session: self.config.session,
            attempt: self.setup.attempt,
            max_receive_payload: self.config.max_receive_payload,
            tracked_peer_session,
            last_accepted,
        };
        if let Some(packet) = build_packet(FrameKind::Control, base::SETUP_ID, 0, false, &setup) {
            if self.control_outbox.push_back(packet).is_ok() {
                // Announcing also counts as joining, so a peer that speaks first
                // still gets retransmissions once we answer.
                self.setup.started = true;
                self.setup.announced = true;
                self.setup.queued = true;
                self.setup.last_sent_ms = now_ms;
            }
        }
    }

    /// Submits a reliable command, copying its payload into owned storage.
    fn submit(
        &mut self,
        id: u16,
        payload: &[u8],
        now_ms: u64,
    ) -> Result<Sequence, SubmissionError> {
        if !self.is_ready() {
            return Err(SubmissionError::NotReady);
        }
        if self.pending.is_some() {
            return Err(SubmissionError::Busy);
        }
        if payload.len() > P {
            return Err(SubmissionError::PayloadTooLarge);
        }
        if self.app_outbox.is_full() {
            return Err(SubmissionError::Busy);
        }
        let Some(peer) = self.peer else {
            return Err(SubmissionError::NotReady);
        };
        if payload.len() > peer.max_receive_payload as usize {
            return Err(SubmissionError::PayloadTooLarge);
        }
        let peer_session = peer.session;

        let mut owned = Vec::new();
        if owned.extend_from_slice(payload).is_err() {
            return Err(SubmissionError::PayloadTooLarge);
        }
        let sequence = self.allocate_sequence()?;
        let header = Header {
            version: PROTOCOL_VERSION,
            frame: FrameKind::Request,
            ack_required: true,
            id,
            sequence: sequence.value(),
            payload_length: payload.len() as u16,
        };
        let packet = OutPacket {
            header,
            payload: owned.clone(),
        };
        if self.app_outbox.push_back(packet).is_err() {
            return Err(SubmissionError::Busy);
        }
        self.pending = Some(Pending {
            id,
            sequence,
            peer_session,
            payload: owned,
            transmissions: 0,
            last_sent_ms: now_ms,
            queued: true,
            state: PendingState::AwaitingAcceptance,
        });
        Ok(sequence)
    }

    /// Allocates the next command sequence, refusing to wrap.
    fn allocate_sequence(&mut self) -> Result<Sequence, SubmissionError> {
        let candidate = self.next_sequence;
        if candidate > MAX_SEQUENCE {
            return Err(SubmissionError::SequenceExhausted);
        }
        self.next_sequence = candidate + 1;
        Sequence::new(candidate).ok_or(SubmissionError::SequenceExhausted)
    }

    /// Resets framing-side state after a transport disconnect.
    fn disconnected(&mut self) {
        self.control_outbox.clear();
        self.app_outbox.clear();
        if let Some(pending) = self.pending.as_mut() {
            pending.queued = false;
        }
        self.peer = None;
        self.setup.started = false;
        self.setup.peer_confirmed_us = false;
        self.setup.announced = false;
        self.setup.queued = false;
        self.setup.rejected = None;
        self.refresh_ready();
    }

    // -- Transmission ------------------------------------------------------

    /// Pops the next packet, preferring control responses over application data.
    fn next_outbound(&mut self, now_ms: u64) -> Option<OutPacket<P>> {
        let packet = match self.control_outbox.pop_front() {
            Some(packet) => packet,
            None => self.app_outbox.pop_front()?,
        };

        if packet.header.id == base::SETUP_ID {
            self.setup.transmissions = self.setup.transmissions.saturating_add(1);
            self.setup.last_sent_ms = now_ms;
            self.setup.queued = false;
        } else if let Some(pending) = self.pending.as_mut() {
            if packet.header.id == pending.id && packet.header.sequence == pending.sequence.value()
            {
                pending.transmissions = pending.transmissions.saturating_add(1);
                pending.last_sent_ms = now_ms;
                pending.queued = false;
            }
        }
        Some(packet)
    }

    /// Re-queues setup and the pending command when their timers are due.
    fn tick(&mut self, now_ms: u64) {
        self.retry_setup(now_ms);
        self.retry_pending(now_ms);
    }

    fn retry_setup(&mut self, now_ms: u64) {
        if !self.setup.announced || self.setup.peer_confirmed_us || self.setup.queued {
            return;
        }
        if self.setup.transmissions > self.config.retry_limit {
            return;
        }
        if !interval_elapsed(
            now_ms,
            self.setup.last_sent_ms,
            self.config.retry_interval_ms,
        ) {
            return;
        }
        self.announce_setup(now_ms);
    }

    fn retry_pending(&mut self, now_ms: u64) {
        // Retries are pointless until setup is complete again.
        if !self.is_ready() {
            return;
        }
        let Some(pending) = self.pending.as_ref() else {
            return;
        };
        if pending.queued || pending.state != PendingState::AwaitingAcceptance {
            return;
        }
        let sequence = pending.sequence;
        let id = pending.id;
        let payload = pending.payload.clone();
        let exhausted = pending.transmissions > self.config.retry_limit;
        let due = interval_elapsed(now_ms, pending.last_sent_ms, self.config.retry_interval_ms);

        if exhausted {
            if let Some(pending) = self.pending.as_mut() {
                pending.state = PendingState::Unconfirmed(UnconfirmedReason::RetriesExhausted);
            }
            self.push_event(Event::AcceptanceUnconfirmed {
                sequence,
                reason: UnconfirmedReason::RetriesExhausted,
            });
            return;
        }
        if !due {
            return;
        }
        let header = Header {
            version: PROTOCOL_VERSION,
            frame: FrameKind::Request,
            ack_required: true,
            id,
            sequence: sequence.value(),
            payload_length: payload.len() as u16,
        };
        if self
            .app_outbox
            .push_back(OutPacket { header, payload })
            .is_ok()
        {
            if let Some(pending) = self.pending.as_mut() {
                pending.queued = true;
            }
        }
    }

    // -- Incoming packets --------------------------------------------------

    /// Routes one validated packet to its handler.
    fn handle_packet(&mut self, header: Header, payload: &[u8], now_ms: u64) {
        if payload.len() > self.config.max_receive_payload as usize {
            return;
        }
        if header.version != PROTOCOL_VERSION && header.id != base::SETUP_ID {
            return;
        }
        match header.id {
            base::SETUP_ID => self.handle_setup(header, payload, now_ms),
            base::SETUP_CONFIRM_ID => self.handle_setup_confirm(payload),
            base::SETUP_REJECTED_ID => self.handle_setup_rejected(payload),
            base::COMMAND_ACCEPTED_ID => self.handle_command_accepted(payload),
            base::COMMAND_REJECTED_ID => self.handle_command_rejected(payload),
            _ => self.handle_incoming_command(header, payload),
        }
    }

    /// Records a peer announcement and confirms it.
    fn handle_setup(&mut self, header: Header, payload: &[u8], now_ms: u64) {
        let Ok(setup) = Setup::decode_from_slice(payload) else {
            return;
        };
        if header.version != PROTOCOL_VERSION {
            let rejection = SetupRejected {
                reason: SetupRejectReason::UnsupportedVersion,
                supported_version: PROTOCOL_VERSION,
            };
            self.enqueue_control(base::SETUP_REJECTED_ID, &rejection);
            return;
        }

        // A new peer incarnation invalidates everything we remembered about it,
        // including our own confirmation and the command position.
        let known_session = self.peer.map(|peer| peer.session);
        if known_session != Some(setup.session) {
            self.setup.peer_confirmed_us = false;
            self.setup.announced = false;
            self.setup.queued = false;
            self.setup.transmissions = 0;
            if self
                .accepted
                .is_some_and(|position| position.peer_session != setup.session)
            {
                self.accepted = None;
            }
        }
        self.peer = Some(PeerSetup {
            session: setup.session,
            max_receive_payload: setup.max_receive_payload,
            tracked_peer_session: setup.tracked_peer_session,
            last_accepted: setup.last_accepted.value(),
        });

        let confirm = SetupConfirm {
            announcer_session: setup.session,
            announcer_attempt: setup.attempt,
            confirmer_session: self.config.session,
            confirmer_attempt: self.setup.attempt,
        };
        self.enqueue_control(base::SETUP_CONFIRM_ID, &confirm);

        if !self.setup.announced {
            self.announce_setup(now_ms);
        }
        self.reconcile_pending();
        self.refresh_ready();
    }

    /// Marks setup confirmed when the peer confirms our current attempt.
    fn handle_setup_confirm(&mut self, payload: &[u8]) {
        let Ok(confirm) = SetupConfirm::decode_from_slice(payload) else {
            return;
        };
        if confirm.announcer_session == self.config.session
            && confirm.announcer_attempt == self.setup.attempt
        {
            self.setup.peer_confirmed_us = true;
        }
        self.reconcile_pending();
        self.refresh_ready();
    }

    fn handle_setup_rejected(&mut self, payload: &[u8]) {
        let Ok(rejected) = SetupRejected::decode_from_slice(payload) else {
            return;
        };
        self.setup.rejected = Some(rejected.reason);
        self.push_event(Event::SetupRejected(rejected.reason));
        self.refresh_ready();
    }

    /// Resolves the pending command when the peer confirms acceptance.
    fn handle_command_accepted(&mut self, payload: &[u8]) {
        let Ok(accepted) = CommandAccepted::decode_from_slice(payload) else {
            return;
        };
        let Some(pending) = self.pending.as_ref() else {
            return;
        };
        if pending.sequence != accepted.sequence || pending.id != accepted.id {
            return;
        }
        let sequence = pending.sequence;
        self.pending = None;
        self.push_event(Event::AcceptanceConfirmed { sequence });
    }

    /// Keeps waiting for retryable rejections and stops on permanent ones.
    fn handle_command_rejected(&mut self, payload: &[u8]) {
        let Ok(rejected) = CommandRejected::decode_from_slice(payload) else {
            return;
        };
        let Some(pending) = self.pending.as_ref() else {
            return;
        };
        if pending.sequence != rejected.sequence || pending.id != rejected.id {
            return;
        }
        let sequence = pending.sequence;
        if rejected.reason.is_retryable() {
            // The peer explicitly asked us to try again later; the normal
            // retry timer will resend the same identity.
            return;
        }
        self.pending = None;
        self.push_event(Event::CommandRejected {
            sequence,
            reason: rejected.reason,
        });
    }

    /// Validates, deduplicates, and accepts an application command.
    fn handle_incoming_command(&mut self, header: Header, payload: &[u8]) {
        if header.frame != FrameKind::Request {
            return;
        }
        // Only a sender that asked for tracked acceptance needs a response.
        let respond = header.ack_required;
        let Some(sequence) = Sequence::new(header.sequence).filter(|s| s.value() != 0) else {
            if respond {
                self.reject_command(&header, RejectReason::StaleSequence);
            }
            return;
        };
        if !self.is_ready() {
            if respond {
                self.reject_command(&header, RejectReason::NotReady);
            }
            return;
        }

        let last_accepted = self.accepted_sequence();
        if sequence.value() <= last_accepted {
            if !respond {
                return;
            }
            if sequence.value() == last_accepted {
                // A lost acceptance response: repeat it without dispatching again.
                self.send_acceptance(header.id, sequence);
            } else {
                self.reject_command(&header, RejectReason::StaleSequence);
            }
            return;
        }

        match S::decode_command(header.id, payload) {
            Err(reason) => {
                if respond {
                    self.reject_command(&header, reason);
                }
            }
            Ok(command) => {
                if self.inbox.is_full() {
                    if respond {
                        self.reject_command(&header, RejectReason::Busy);
                    }
                    return;
                }
                if respond && !self.send_acceptance(header.id, sequence) {
                    return;
                }
                let _ = self.inbox.push_back(IncomingCommand { sequence, command });
                self.record_accepted(sequence);
            }
        }
    }

    // -- Incoming-command helpers -----------------------------------------

    /// The command position retained for the current peer, or zero.
    fn accepted_sequence(&self) -> u32 {
        match (self.accepted, self.peer) {
            (Some(position), Some(peer)) if position.peer_session == peer.session => {
                position.sequence
            }
            _ => 0,
        }
    }

    /// Records the highest accepted command for the current peer.
    fn record_accepted(&mut self, sequence: Sequence) {
        let peer_session = self.peer.map_or([0u8; 16], |peer| peer.session);
        self.accepted = Some(AcceptedPosition {
            peer_session,
            sequence: sequence.value(),
        });
    }

    /// Queues an acceptance response. Returns whether it was queued.
    fn send_acceptance(&mut self, id: u16, sequence: Sequence) -> bool {
        let accepted = CommandAccepted { sequence, id };
        self.enqueue_control(base::COMMAND_ACCEPTED_ID, &accepted)
    }

    /// Queues a rejection response for the packet in `header`.
    fn reject_command(&mut self, header: &Header, reason: RejectReason) {
        let rejected = CommandRejected {
            sequence: Sequence::new(header.sequence).unwrap_or(Sequence::ZERO),
            id: header.id,
            reason,
        };
        self.enqueue_control(base::COMMAND_REJECTED_ID, &rejected);
    }

    // -- Recovery ----------------------------------------------------------

    /// Resolves the pending command, or reports that the peer can no longer
    /// account for it, using the position the peer reported in its setup.
    ///
    /// A peer that has accepted nothing reports position zero, and the session
    /// attached to that position is meaningless, so it is only consulted for a
    /// nonzero position.
    fn reconcile_pending(&mut self) {
        let Some(pending) = self.pending.as_ref() else {
            return;
        };
        let Some(peer) = self.peer else {
            return;
        };
        let sequence = pending.sequence;

        // A different peer incarnation cannot have retained our command history.
        if peer.session != pending.peer_session {
            self.report_continuity_lost(sequence);
            return;
        }

        // Attribute a watermark before trusting its numeric value. A higher
        // position cannot belong to this stop-and-wait sender's history either.
        if (peer.last_accepted != 0 && peer.tracked_peer_session != self.config.session)
            || peer.last_accepted > sequence.value()
        {
            self.report_continuity_lost(sequence);
            return;
        }
        if peer.last_accepted == sequence.value() {
            self.pending = None;
            self.push_event(Event::AcceptanceConfirmed { sequence });
        }

        // Otherwise the position is zero or below the pending command: unknown.
    }

    /// Marks the pending command unconfirmed because continuity was lost, once.
    fn report_continuity_lost(&mut self, sequence: Sequence) {
        let already_reported = matches!(
            self.pending.as_ref().map(|pending| pending.state),
            Some(PendingState::Unconfirmed(UnconfirmedReason::ContinuityLost))
        );
        if already_reported {
            return;
        }
        if let Some(pending) = self.pending.as_mut() {
            pending.state = PendingState::Unconfirmed(UnconfirmedReason::ContinuityLost);
        }
        self.push_event(Event::ContinuityLost { sequence });
    }

    // -- Status ------------------------------------------------------------

    fn is_ready(&self) -> bool {
        self.setup.peer_confirmed_us && self.peer.is_some() && self.setup.rejected.is_none()
    }

    /// Emits [`Event::SetupReady`] the first time readiness is reached.
    fn refresh_ready(&mut self) {
        let ready = self.is_ready();
        if ready && !self.ready {
            self.push_event(Event::SetupReady);
        }
        self.ready = ready;
    }

    fn setup_status(&self) -> SetupStatus {
        if let Some(reason) = self.setup.rejected {
            SetupStatus::Rejected(reason)
        } else if self.ready {
            SetupStatus::Ready
        } else if self.peer.is_some() {
            SetupStatus::Confirming
        } else {
            SetupStatus::Announcing
        }
    }

    fn outbound_status(&self) -> OutboundStatus {
        match self.pending.as_ref() {
            None => OutboundStatus::Idle,
            Some(pending) => match pending.state {
                PendingState::AwaitingAcceptance => OutboundStatus::AwaitingAcceptance {
                    sequence: pending.sequence,
                    transmissions: pending.transmissions,
                },
                PendingState::Unconfirmed(reason) => OutboundStatus::Unconfirmed {
                    sequence: pending.sequence,
                    reason,
                },
            },
        }
    }

    /// Appends a status event, keeping the most recent `EVENTS` of them.
    fn push_event(&mut self, event: Event) {
        while self.events.is_full() {
            self.events.pop_front();
        }
        let _ = self.events.push_back(event);
    }

    /// Queues a control response, which takes priority over application data.
    fn enqueue_control<T: CdpValue>(&mut self, id: u16, value: &T) -> bool {
        let Some(packet) = build_packet(FrameKind::Control, id, 0, false, value) else {
            return false;
        };
        self.control_outbox.push_back(packet).is_ok()
    }
}

/// Builds a packet by encoding `value` into owned storage.
fn build_packet<const P: usize, T: CdpValue>(
    frame: FrameKind,
    id: u16,
    sequence: u32,
    ack_required: bool,
    value: &T,
) -> Option<OutPacket<P>> {
    let mut raw = [0u8; P];
    let length = value.encode_to_slice(&mut raw).ok()?;
    let mut payload = Vec::new();
    payload.extend_from_slice(&raw[..length]).ok()?;
    Some(OutPacket {
        header: Header {
            version: PROTOCOL_VERSION,
            frame,
            ack_required,
            id,
            sequence,
            payload_length: length as u16,
        },
        payload,
    })
}

/// Whether `interval_ms` has passed since `last_ms`.
fn interval_elapsed(now_ms: u64, last_ms: u64, interval_ms: u64) -> bool {
    now_ms.saturating_sub(last_ms) >= interval_ms
}
