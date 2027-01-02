//! Logs what [`evoke_obd::poll`] reports, for the length of a drive.
//!
//! - [`record`]: what a line of a log file holds.
//! - [`log`]: puts records into files, so that a power cut costs only the last few seconds.
//! - [`light`]: shows on an LED whether data is being saved.
//! - [`run`]: what identifies one run of the logger.
//! - [`writer`]: writes the log on its own thread, so that a slow disk can't delay polling.
//! - [`sessions`]: keeps polling sessions going, whatever happens to the adapter or car.
//! - [`watchdog`]: tells systemd that the logger isn't stuck.

pub mod light;
pub mod log;
mod number;
pub mod record;
pub mod run;
pub mod sessions;
pub mod watchdog;
pub mod writer;
