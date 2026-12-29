//! evoke-obd: talk to a vehicle over OBD-II through an ELM327-compatible adapter.
//!
//! Layering (each layer only knows about the one below it):
//! - [`transport`]: moves bytes. Real serial port, or a replayed [`transcript`].
//! - [`adapter`]: speaks the ELM327 AT command set (plus STN `ST` extensions) over a transport.
//! - [`support`]: finds out which data each ECU offers, with requests that can only read.
//! - [`poll`]: asks the engine ECU for its data on a schedule, and checks every reply.
//! - (later) `obd`: OBD-II modes / PIDs / DTCs on top of the adapter.
//!
//! [`capture`] records labelled transcripts from a real vehicle using the adapter layer.
//! [`deidentify`] removes what identifies the car from them, so they can be shared.

pub mod adapter;
pub mod capture;
pub mod deidentify;
pub mod poll;
pub mod support;
pub mod transcript;
pub mod transport;
