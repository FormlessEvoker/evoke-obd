//! Talk to a car over OBD-II through an ELM327-compatible adapter.
//!
//! The library finds out what a car offers, asks for it and checks the replies. It doesn't
//! decode them into values yet: they are returned as the adapter sent them.
//!
//! # Polling a car
//!
//! [`poll::Poller`] asks the engine ECU for everything it supports, on a schedule, and reports
//! each reply as an [`poll::Event`]:
//!
//! ```no_run
//! use evoke_obd::adapter::Elm;
//! use evoke_obd::poll::{Event, PollConfig, Poller};
//! use evoke_obd::transport::SerialTransport;
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let transport = SerialTransport::open("/dev/ttyUSB0", 115_200)?;
//! let mut elm = Elm::new(transport);
//!
//! // Sets up the adapter and learns what the car supports, which takes about 15 seconds.
//! let mut poller = Poller::start(&mut elm, &PollConfig::default(), |event| {
//!     if let Event::Sample { request, reply } = event {
//!         println!("{request}: {:?}", reply.text);
//!     }
//! })?;
//! for _ in 0..100 {
//!     poller.step()?; // waits until the next request is due
//! }
//! poller.finish()?;
//! # Ok(())
//! # }
//! ```
//!
//! # Without a car
//!
//! A recorded [`transcript`] can stand in for the adapter, as long as the same commands are
//! sent in the same order:
//!
//! ```
//! use std::path::Path;
//!
//! use evoke_obd::adapter::Elm;
//! use evoke_obd::transcript;
//! use evoke_obd::transport::ReplayTransport;
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let recording = transcript::load(Path::new("tests/fixtures/engine_running.txt"))?;
//! let mut elm = Elm::new(ReplayTransport::new(recording));
//!
//! elm.init()?;
//! assert_eq!(elm.identify()?.elm_id, "ELM327 v1.4b");
//! assert_eq!(elm.voltage()?, 14.2);
//! # Ok(())
//! # }
//! ```
//!
//! # Modules
//!
//! Each layer builds on the ones before it:
//! - [`transport`]: moves bytes. Real serial port, or a replayed [`transcript`].
//! - [`adapter`]: speaks the ELM327 AT command set (plus STN `ST` extensions) over a transport,
//!   and gets back in step after a timeout.
//! - [`support`]: finds out which data each ECU offers, with requests that can only read.
//! - [`poll`]: asks the engine ECU for its data on a schedule, and checks every reply.
//!
//! For recordings:
//! - [`transcript`]: the text format, with a reader and a recorder.
//! - [`capture`]: records everything a car offers, labelled with the car and ignition state.
//! - [`deidentify`]: removes what identifies the car, so that a recording can be shared.
//!
//! # Safety for the car
//!
//! [`poll`] and [`capture`] only read: everything they ask the car is a
//! [`support::ReadRequest`], which can't express clearing trouble codes. The methods of
//! [`adapter::Elm`] that take a command, such as [`adapter::Elm::send_raw`], have no such limit
//! and send whatever they are given.

pub mod adapter;
pub mod capture;
pub mod deidentify;
pub mod poll;
pub mod support;
pub mod transcript;
pub mod transport;
