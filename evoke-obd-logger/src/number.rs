//! Numbers the log files, so that they sort in the order they were created even if the dates
//! in their names are wrong.
//!
//! The last number is kept in a small text file next to the logs, so logs can be deleted
//! without a number being used again. If that file is lost, the logs still there are enough.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;

const COUNTER: &str = "counter";
pub(crate) const EXTENSION: &str = "ldjson";

/// Take the next number for a file in `dir`. It is on the disk before this returns, so a power
/// cut can skip a number but not repeat one.
pub(crate) fn take_next(dir: &Path) -> io::Result<u32> {
    // Missing or damaged is the same: the logs have the answer.
    let counter = fs::read_to_string(dir.join(COUNTER)).ok();
    let counter = counter.and_then(|text| text.trim().parse().ok());
    let last = counter.unwrap_or(0).max(highest(dir)?);
    let next = last
        .checked_add(1)
        .ok_or_else(|| io::Error::other("no log file numbers left; check the counter file"))?;

    // Swapped in as a whole, so that there is always either the old or the new number.
    let new = dir.join("counter.tmp");
    let mut file = File::create(&new)?;
    writeln!(file, "{next}")?;
    file.sync_all()?;
    fs::rename(&new, dir.join(COUNTER))?;
    sync_dir(dir)?;
    Ok(next)
}

/// Names are stored in the folder, which has to be forced to the disk separately.
pub(crate) fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

/// The highest number of a log in `dir`, or 0.
fn highest(dir: &Path) -> io::Result<u32> {
    let mut highest = 0;
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().is_some_and(|e| e == EXTENSION) {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let number = name.split('_').next().and_then(|n| n.parse().ok());
            highest = highest.max(number.unwrap_or(0));
        }
    }
    Ok(highest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_on_whatever_is_lost() {
        let dir = tempfile::tempdir().unwrap();
        let next = || take_next(dir.path()).unwrap();
        let counter = dir.path().join(COUNTER);
        assert_eq!([next(), next()], [1, 2]);
        assert_eq!(fs::read_to_string(&counter).unwrap(), "2\n");

        // The logs are ahead of the counter, or it is gone or damaged.
        fs::write(dir.path().join("000007_x.ldjson"), "").unwrap();
        fs::write(dir.path().join("000099_x.txt"), "").unwrap();
        fs::write(dir.path().join("notes.ldjson"), "").unwrap();
        assert_eq!(next(), 8);
        fs::remove_file(&counter).unwrap();
        assert_eq!(next(), 8);
        for damaged in ["", "\0\0", "-3", "eight"] {
            fs::write(&counter, damaged).unwrap();
            assert_eq!(next(), 8, "{damaged:?}");
        }

        // The logs are gone.
        fs::remove_file(dir.path().join("000007_x.ldjson")).unwrap();
        assert_eq!(next(), 9);
        // Left over from a power cut.
        fs::write(dir.path().join("counter.tmp"), "5").unwrap();
        assert_eq!(next(), 10);

        fs::write(&counter, u32::MAX.to_string()).unwrap();
        assert!(take_next(dir.path()).is_err());
    }
}
