//! Logs what [`evoke_obd::poll`] reports, for the length of a drive.
//!
//! - [`record`]: what a line of a log file holds.
//! - [`log`]: puts records into files, so that a power cut costs only the last few seconds.
//! - [`run`]: what identifies one run of the logger.

pub mod log;
mod number;
pub mod record;
pub mod run;
