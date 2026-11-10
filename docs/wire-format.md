# CDP wire format

This document is complete enough to write a CDP peer in any language. It
describes version 1 of the protocol.

## Packet framing

```
magic [0xFF, 0x00] | header (8 bytes) | payload (0..65535) | CRC-32 (4 bytes)
```

- The magic bytes mark a packet candidate while a receiver is searching for one.
  They can also occur inside a payload, so they delimit nothing on their own.
- The CRC covers the header and payload, not the magic bytes.
- The CRC is CRC-32/ISO-HDLC: reflected input and output, polynomial `0x04C11DB7`
  (`0xEDB88320` reflected), initial value `0xFFFFFFFF`, final XOR `0xFFFFFFFF`.
  `CRC32("123456789") == 0xCBF43926`. It is written big-endian.

## Header

| Bytes | Field | Notes |
| --- | --- | --- |
| 0, high nibble | `version` | Currently `1`. |
| 0, bits 3..1 | `frame` | 0 request, 1 response, 2 publish, 3 control. 4..7 reserved. |
| 0, bit 0 | `ack_required` | Whether the sender needs a tracked response. |
| 1..2 | `id` | Payload-type ID, big-endian. |
| 3..5 | `sequence` | 24-bit message identity, big-endian. 0 means "no identity". |
| 6..7 | `payload_length` | Payload size in bytes, big-endian. |

All multi-byte integers and floats are big-endian, encoded explicitly rather than
from Rust memory layout. Signed integers use two's complement.

## Payload encoding

A payload type has a fixed encoded size, derived from its declaration:

- Struct fields are written in declaration order, with no padding.
- Integers are big-endian; `u8`/`i8` are one byte, widening as expected.
- Floats are IEEE-754 `binary32`/`binary64` bit patterns, big-endian.
- `bool` is one byte, `0` or `1`; any other value is invalid.
- Unit occupies zero bytes.
- Fixed-size arrays are their elements back to back.
- Enums are a big-endian `u16` tag followed by the tagged variant's fields. The
  tag is declared explicitly per variant, so reordering variants never changes
  the wire. Unknown tags are invalid.

Variable-length data is not part of version 1: a collection is split into
single-packet pieces by the application, each carrying its own identity.

## Payload-type IDs

| ID | Message | Frame | Delivery |
| --- | --- | --- | --- |
| `0x0000` | Setup | control | retransmitted until confirmed |
| `0x0001` | SetupConfirm | control | retransmitted with its triggering Setup |
| `0x0002` | CommandAccepted | control | retransmitted with its command |
| `0x0003` | CommandRejected | control | retransmitted with its command |
| `0x0004` | SetupRejected | control | one-shot |
| `0x0100`..`0xFFFF` | application messages | request | application-defined |

Control packets use `sequence = 0`, `ack_required = false`, and are never
acknowledged themselves. A peer recovers a lost control response by repeating the
message that caused it, not by acknowledging an acknowledgement.

## Control payload layouts

Offsets are byte offsets within the payload. All fields are big-endian.

### Setup (`0x0000`, 41 bytes)

| Offset | Size | Field |
| --- | --- | --- |
| 0 | 16 | `session`: the sender's session identity |
| 16 | 4 | `attempt`: increments per handshake, not per retransmission |
| 20 | 2 | `max_receive_payload`: largest payload the sender accepts |
| 22 | 16 | `tracked_peer_session`: the peer session the position below belongs to |
| 38 | 3 | `last_accepted`: highest command sequence accepted from that peer, or 0 |

### SetupConfirm (`0x0001`, 40 bytes)

| Offset | Size | Field |
| --- | --- | --- |
| 0 | 16 | `announcer_session` |
| 16 | 4 | `announcer_attempt` |
| 20 | 16 | `confirmer_session` |
| 36 | 4 | `confirmer_attempt` |

### CommandAccepted (`0x0002`, 5 bytes)

| Offset | Size | Field |
| --- | --- | --- |
| 0 | 3 | `sequence` of the accepted command |
| 3 | 2 | `id` of the accepted command |

### CommandRejected (`0x0003`, 7 bytes)

| Offset | Size | Field |
| --- | --- | --- |
| 0 | 3 | `sequence` |
| 3 | 2 | `id` |
| 5 | 2 | `reason` tag, `u16` |

Reason tags: `0` NotReady, `1` Busy, `2` UnknownType, `3` InvalidPayload,
`4` StaleSequence. `NotReady` and `Busy` are retryable; the others are permanent.

### SetupRejected (`0x0004`, 3 bytes)

| Offset | Size | Field |
| --- | --- | --- |
| 0 | 2 | `reason` tag, `u16`. `0` = UnsupportedVersion |
| 2 | 1 | `supported_version` |

## Setup handshake

Setup is symmetric: both peers announce, and both confirm.

1. Each peer sends its own `Setup`.
2. On receiving a peer `Setup`, a peer replies with `SetupConfirm` naming that
   announcement, and (re)sends its own `Setup` if needed.
3. A peer is **ready** once it has seen the peer's `Setup` and received a
   `SetupConfirm` for its own current attempt.
4. Ordinary application traffic is gated until both sides are ready.

A peer that does not support the announced header `version` replies
`SetupRejected` and does not become ready. There is no automatic downgrade.

## Command acceptance

Only `ack_required` commands get tracked responses.

- A receiver accepts a command only after it decodes, has inbox capacity, and has
  room to queue the response. It stores the sequence before dispatching.
- Acceptance means responsibility, not execution. A separate result message
  (not part of version 1) would carry execution outcomes.
- A receiver keeps the highest accepted sequence per peer session:
  - Equal to the watermark: repeat `CommandAccepted` without dispatching again.
  - Below it: reply `CommandRejected` with `StaleSequence`.
  - Above it: accept if possible, otherwise reject with `NotReady` or `Busy`.
- Sequence 0 on an incoming command is rejected as `StaleSequence`.
- Retransmissions keep the same `sequence` and payload, so a duplicate is
  recognised by identity alone.

## Retransmission and recovery

- A sender transmits, then waits for its response. While waiting it must not send
  a later command, but it may send other traffic, including telemetry and control
  responses.
- Interval between retransmissions: **50 ms**. Retransmissions after the initial
  send: **3**, so at most **4** transmissions. Both are named constants and
  configurable; there is no backoff or jitter in version 1.
- After the budget is spent, acceptance is **unconfirmed**: the sender stops
  retrying and reports that the outcome is unknown. It must not claim the command
  failed.
- A late response still resolves the command.
- On reconnect, the peer's `Setup` reports the command position it retains,
  scoped to the sender's session identity. If it covers the outstanding command,
  acceptance is confirmed. If the peer's session or tracked peer session changed,
  the sender reports **continuity lost** and does not replay automatically.
- A peer never replays an uncertain command merely because the link came back.

## Capacities

| Constant | Value | Meaning |
| --- | --- | --- |
| `MIN_RECEIVE_PAYLOAD` | 64 | smallest admissible receive limit |
| `DEFAULT_RECEIVE_PAYLOAD` | 256 | default advertised receive limit |
| `DEFAULT_TRANSMIT_PAYLOAD` | 256 | default transmit buffer |
| `DEFAULT_RETRY_LIMIT` | 3 | retransmissions after the initial send |
| `DEFAULT_RETRY_INTERVAL_MS` | 50 | milliseconds between retransmissions |

A sender must fit each outgoing payload within both its own transmit buffer and
the peer's advertised `max_receive_payload`.

## Resynchronization

A receiver searches for the magic bytes, validates the header (including that
the declared length fits its buffer), reads that many payload bytes plus the
CRC, and delivers the packet only if the CRC matches. A rejected candidate
returns it to the magic search. Recovery is eventual: a corrupted but plausible
length can consume later bytes before parsing resumes, so the receiver must
never panic, allocate without bound, or become permanently stuck. An optional
receive-inactivity timeout may abandon a partial packet during silence; it is
disabled by default.
