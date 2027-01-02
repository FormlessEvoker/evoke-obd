//! Makes the logs of `evoke-obd-logger` readable. They are only read, never changed.
//!
//! - [`log`]: reads a log, decodes its replies and works out when they were recorded.
//! - [`summary`]: what a log holds, as text.
//! - [`csv`]: every live reading, for spreadsheets and charts.
//! - [`database`]: many logs in a SQLite database, for comparing them.
//!
//! Only the database has the car's VIN, to tell cars apart.

pub mod csv;
pub mod database;
pub mod log;
pub mod summary;
