# Integrating CDP

CDP is used from two sides: the **device** runs a service that accepts commands,
and the **host** runs a script that sends them. Both sides compile the same
message definitions, so they cannot disagree about IDs or field layout.

Nothing in this repository controls hardware. The application defines messages,
decides what a command means, and runs it. CDP carries the bytes, proves who
accepted what, and keeps a retry from running a command twice.

## 1. Define the messages

Message definitions are data only. Put them in a crate both sides depend on.

```rust
#![no_std]

#[derive(cdp::CdpValue, Clone, Copy, PartialEq, Debug)]
pub struct Position {
    pub x: f32,
    pub y: f32,
}

#[derive(cdp::CdpValue, cdp::CdpMessage, Clone, Copy, PartialEq, Debug)]
#[cdp(id = 0x0100, kind = command)]
pub struct MoveTo {
    pub target: Position,
}

#[derive(cdp::CdpValue, cdp::CdpMessage, Clone, Copy, PartialEq, Debug)]
#[cdp(id = 0x0101, kind = command)]
pub struct Stop;

cdp::cdp_schema! {
    pub enum DeviceCommand {
        MoveTo,
        Stop,
    }
}
```

Rules that keep the wire stable:

- Payload-type IDs are explicit and use `0x0100`..`0xFFFF`; `0x0000`..`0x00FF`
  belongs to the base protocol.
- Enum variants carry explicit `#[cdp(tag = N)]`; reordering them changes nothing
  on the wire.
- Adding a field changes a message's encoded size. Give the new shape a new ID,
  or version the message deliberately.
- Nested values such as `Position` need no ID of their own unless they are also
  top-level messages.

## 2. Device side

The service is transport-agnostic. The device application supplies a byte-stream
transport, a clock, a session identity, and the behavior behind each command.

```rust
use cdp::embassy::Clock;
use cdp::service::{Config, Service};
use motor_schema::DeviceCommand;

/// Receive and transmit buffer size, in payload bytes.
const PAYLOAD: usize = 256;

type Device = Service<DeviceCommand, PAYLOAD>;

struct Millis;

impl Clock for Millis {
    fn now_ms(&self) -> u64 {
        embassy_time::Instant::now().as_millis()
    }
}

async fn run_device(rx: &mut UartRx, tx: &mut UartTx) -> ! {
    let mut service = Device::new(Config::new(session_identity())).unwrap();
    // A framed packet is P + 14 bytes: magic, header, and checksum.
    let mut scratch = [0u8; PAYLOAD + 14];

    service.start(0);
    loop {
        // One round of I/O: write queued packets, read available bytes, tick.
        service.step(rx, tx, &mut scratch, &Millis).await.unwrap();

        // Commands run outside the communication step, so slow work never
        // delays acknowledgements or retransmissions for later traffic.
        while let Some(incoming) = service.next_incoming() {
            match incoming.command {
                DeviceCommand::MoveTo(move_to) => execute_move(move_to.target),
                DeviceCommand::Stop(_) => stop_motion(),
            }
        }

        while let Some(event) = service.next_event() {
            log_event(event);
        }
    }
}
```

### Platform glue

`esp-hal` 1.2 implements `embedded-io-async` read and write for `UartRx` and
`UartTx` when the `unstable` feature is enabled. Borrowing from the `src/uart`
driver:

```rust
use esp_hal::uart::{Config as UartConfig, Uart};

let uart = Uart::new(peripherals.UART0, UartConfig::default())?
    .with_rx(peripherals.GPIO3)
    .with_tx(peripherals.GPIO1)
    .into_async();
let (mut rx, mut tx) = uart.split();
```

The executor, interrupt setup, and rtos glue are outside CDP; use the template
that matches your `esp-hal` and `esp-rtos` versions.

### Session identity

The session identity tells a peer whether your command-tracking state survived.
128 bits is plenty. Generate it from a hardware RNG when one exists; otherwise use
a value whose freshness you control (a stored counter). A value derived only from
boot time is **not** reset-safe, because two identical boots collide. If the
identity changes, peers report continuity loss instead of replaying commands,
which is the safe failure.

### What "accepted" means

`submit` returning success means the command is on its way. The device accepting
it means it is stored for execution. Neither means the motion finished. Execution
results are not part of version 1; a device that must report completion adds a
message type for it later.

## 3. Host side

`cdp-host` binds the same service to a `std` transport and pumps it
synchronously, so a script can submit a command and wait for acceptance.

```rust
use std::time::Duration;
use cdp::{CdpMessage, CdpValue};
use cdp_host::{Acceptance, BaudRate, Config, Connection, SerialTransport, session_from_entropy};
use motor_schema::{DeviceCommand, MoveTo, Position};

let transport = SerialTransport::open("/dev/ttyUSB0", BaudRate::B115200)?;
let mut link = Connection::<DeviceCommand, _>::new(transport, Config::new(session_from_entropy()))?;

if !link.connect(Duration::from_secs(3))? {
    eprintln!("device did not complete setup");
    return Ok(());
}

let move_to = MoveTo { target: Position { x: 10.0, y: -5.0 } };
let mut payload = [0u8; 64];
let length = move_to.encode_to_slice(&mut payload)?;

match link.submit(MoveTo::ID, &payload[..length], Duration::from_secs(1))? {
    Acceptance::Confirmed(sequence) => println!("accepted as {sequence:?}"),
    Acceptance::Rejected { reason, .. } => println!("refused: {reason:?}"),
    Acceptance::Unconfirmed { reason, .. } => {
        println!("no confirmation ({reason:?}); the device may still have acted");
    }
}
```

`examples/motor-host` is a complete binary built this way.

## 4. Failure and status

Read these as deliberately different outcomes:

| Outcome | Meaning | Correct reaction |
| --- | --- | --- |
| local `SubmissionError::NotReady` | setup not complete | wait, then retry |
| `SubmissionError::Busy` | a command is already awaiting acceptance | wait for it to resolve |
| `SubmissionError::PayloadTooLarge` | payload exceeds a buffer or the peer's advertised limit | split it |
| `Acceptance::Confirmed` | peer stored the command | it will run |
| `Acceptance::Rejected` | peer permanently refused it | do not resend unchanged |
| `Acceptance::Unconfirmed { RetriesExhausted }` | no response in budget | do not assume failure; reconcile |
| `Acceptance::Unconfirmed { ContinuityLost }` | peer session or tracking changed | reconcile by hand |

Recovery is application policy. A host that must know what happened can read
device state, compare it with intent, and then decide whether to resend. CDP will
not do that automatically, because it cannot know whether a physical action is
safe to repeat.

## 5. Building and testing

```text
cargo test --workspace          # core, derives, service, schema
cargo check -p cdp --features embassy
cargo run -p motor-host -- /dev/ttyUSB0 move 10 -5
```

The device-side crate for a real ESP32 is intentionally absent: the platform
glue depends on your toolchain, and you are building the application.
