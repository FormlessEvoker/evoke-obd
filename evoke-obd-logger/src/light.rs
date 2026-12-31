//! Shows on an LED whether data is being saved, since there is no screen in the car.
//!
//! - One flash: samples were just forced to the disk.
//! - Two quick flashes, repeated: running, but no samples have been saved for a while.
//! - Anything else, such as dark or always on: not running, or stuck.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::thread::sleep;
use std::time::{Duration, Instant};

use crate::log::SYNC_INTERVAL;

/// Without newly saved samples for this long, they no longer count as being saved. Leaves room
/// for a sync that is a little late.
const STALE: Duration = Duration::from_secs(2 * SYNC_INTERVAL.as_secs() + 2);
/// Between the starts of two double flashes.
const WAITING_INTERVAL: Duration = Duration::from_secs(2);
const LONG: Duration = Duration::from_millis(250);
const SHORT: Duration = Duration::from_millis(100);
const GAP: Duration = Duration::from_millis(150);

/// An LED that Linux offers as a folder in `/sys/class/leds/`.
pub struct Light {
    /// `None` after an error.
    brightness: Option<File>,
    /// When to show the next double flash, unless samples are saved before.
    waiting_at: Instant,
}

impl Light {
    /// Take over the LED in `folder`, and turn it off.
    pub fn open(folder: &Path, now: Instant) -> io::Result<Self> {
        let path = folder.join("brightness");
        let mut brightness = OpenOptions::new().write(true).open(path)?;
        // This also ends what Linux used it for, such as showing disk activity.
        set(&mut brightness, false)?;
        Ok(Self {
            brightness: Some(brightness),
            waiting_at: now,
        })
    }

    /// Flash if it is time to. Call this often. `saved` is whether samples were forced to the
    /// disk since the last call.
    ///
    /// Takes as long as the flashes do, under half a second. Never fails: logging matters more.
    pub fn update(&mut self, saved: bool, now: Instant) {
        let result = if saved {
            self.waiting_at = now + STALE;
            self.flash(&[LONG])
        } else if now >= self.waiting_at {
            self.waiting_at = now + WAITING_INTERVAL;
            self.flash(&[SHORT, SHORT])
        } else {
            return;
        };
        if let Err(e) = result {
            eprintln!("the status light stopped working: {e}");
            self.brightness = None;
        }
    }

    fn flash(&mut self, flashes: &[Duration]) -> io::Result<()> {
        let Some(brightness) = &mut self.brightness else {
            return Ok(());
        };
        for (i, duration) in flashes.iter().enumerate() {
            if i > 0 {
                sleep(GAP);
            }
            set(brightness, true)?;
            sleep(*duration);
            set(brightness, false)?;
        }
        Ok(())
    }
}

fn set(brightness: &mut File, on: bool) -> io::Result<()> {
    // Linux lowers it to the LED's maximum. One write each, since each is a command.
    brightness.write_all(if on { b"255\n" } else { b"0\n" })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const ONE: &str = "255\n0\n";
    const TWO: &str = "255\n0\n255\n0\n";

    /// A folder with a file in place of the LED, which collects everything written to it.
    fn led() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("brightness"), "").unwrap();
        dir
    }

    #[test]
    fn shows_whether_samples_are_saved() {
        let (dir, start) = (led(), Instant::now());
        let mut light = Light::open(dir.path(), start).unwrap();
        let mut expected = "0\n".to_string();
        let steps = [
            (0, false, TWO), // Waiting from the start.
            (1, false, ""),
            (2, false, TWO),
            (3, true, ONE),
            (8, true, ONE),
            (19, false, ""), // The next sync is late.
            (20, false, TWO),
            (21, false, ""),
            (22, false, TWO),
            (23, true, ONE),
            (25, false, ""),
        ];
        for (seconds, saved, flashes) in steps {
            light.update(saved, start + Duration::from_secs(seconds));
            expected += flashes;
            let written = fs::read_to_string(dir.path().join("brightness")).unwrap();
            assert_eq!(written, expected, "after {seconds} s");
        }
    }

    #[test]
    fn a_missing_led_is_an_error_and_creates_nothing() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Light::open(dir.path(), Instant::now()).is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn an_error_later_on_is_survived() {
        let (dir, now) = (led(), Instant::now());
        let read_only = File::open(dir.path().join("brightness")).unwrap();
        let mut light = Light {
            brightness: Some(read_only),
            waiting_at: now,
        };
        light.update(true, now);
        assert!(light.brightness.is_none());
        light.update(true, now);
    }
}
