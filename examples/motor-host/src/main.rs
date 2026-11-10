//! Drives a CDP motor device from a serial port.
//!
//! ```text
//! cargo run -p motor-host -- /dev/ttyUSB0 move 10 -5
//! cargo run -p motor-host -- /dev/ttyUSB0 stop
//! ```
//!
//! The application-specific parts are the argument parsing and the two commands;
//! everything about the protocol lives in `cdp` and `cdp-host`.

use std::process::ExitCode;
use std::time::Duration;

use cdp::{CdpMessage, CdpValue};
use cdp_host::{session_from_entropy, Acceptance, BaudRate, Config, Connection, SerialTransport};
use motor_schema::{DeviceCommand, MoveTo, Position, Stop};

/// How long to wait for setup, and for a command to be accepted.
const SETUP_TIMEOUT: Duration = Duration::from_secs(3);
const ACCEPTANCE_TIMEOUT: Duration = Duration::from_secs(1);

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let command = Command::from_args()?;

    let transport = SerialTransport::open(&command.port, BaudRate::B115200)?;
    let config = Config::new(session_from_entropy());
    let mut link = Connection::<DeviceCommand, _>::new(transport, config)?;

    if !link.connect(SETUP_TIMEOUT)? {
        return Err("setup did not complete; is the device running CDP?".into());
    }

    match command.action {
        Action::MoveTo(target) => {
            let acceptance = link.submit(MoveTo::ID, &encode(&target), ACCEPTANCE_TIMEOUT)?;
            report(acceptance);
        }
        Action::Stop => {
            let acceptance = link.submit(Stop::ID, &[], ACCEPTANCE_TIMEOUT)?;
            report(acceptance);
        }
    }
    Ok(())
}

/// Reports acceptance without pretending to know whether motion finished.
fn report(acceptance: Acceptance) {
    match acceptance {
        Acceptance::Confirmed(sequence) => {
            println!("accepted (sequence {})", sequence.value());
        }
        Acceptance::Rejected { reason, .. } => {
            println!("rejected: {reason:?}");
        }
        Acceptance::Unconfirmed { reason, .. } => {
            println!("not confirmed: {reason:?}; the device may still have acted");
        }
    }
}

/// Encodes a command payload the way the wire expects.
fn encode<T: CdpValue>(value: &T) -> Vec<u8> {
    let mut buffer = [0u8; 64];
    let length = value
        .encode_to_slice(&mut buffer)
        .expect("command payloads fit the scratch buffer");
    buffer[..length].to_vec()
}

/// The parsed command line.
struct Command {
    port: String,
    action: Action,
}

enum Action {
    MoveTo(MoveTo),
    Stop,
}

impl Command {
    fn from_args() -> Result<Self, String> {
        let mut args = std::env::args().skip(1);
        let port = args.next().ok_or_else(usage)?;
        let verb = args.next().ok_or_else(usage)?;

        let action = match verb.as_str() {
            "move" => {
                let x: f32 = args
                    .next()
                    .and_then(|value| value.parse().ok())
                    .ok_or_else(usage)?;
                let y: f32 = args
                    .next()
                    .and_then(|value| value.parse().ok())
                    .ok_or_else(usage)?;
                Action::MoveTo(MoveTo {
                    target: Position { x, y },
                })
            }
            "stop" => Action::Stop,
            _ => return Err(usage()),
        };
        Ok(Self { port, action })
    }
}

fn usage() -> String {
    "usage: motor-host <serial-port> <move X Y | stop>".to_string()
}
