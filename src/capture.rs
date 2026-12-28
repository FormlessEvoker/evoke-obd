//! Recording labelled transcripts from a real vehicle (`evoke-obd capture`).
//!
//! The command list is a fixed allowlist ([`PLAN`]): a capture only reads. It never
//! sends mode `04` (clear DTCs), which also resets readiness monitors.

use std::fmt;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use jiff::ZonedDateTime;

use crate::adapter::{AdapterInfo, CommandError, Elm, INIT_SETTINGS, Response};
use crate::transport::Transport;

/// Bumped when the header fields, the command plan or the transcript lines change shape.
///
/// 2: timeouts are recorded as `!` lines (format 1 only wrote a `# timeout:` comment).
/// 3: mode 06 queries added to the plan. Some development captures labelled format 2
/// already contain them.
/// 4: late replies are recorded as `~` lines, commands sent to recover from a timeout
/// appear in the transcript, and each reply has a comment with its timing.
pub const FORMAT_VERSION: u32 = 4;

/// Ignition state, as declared by the person running the capture (never inferred).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ignition {
    /// Key in, not turned.
    Off,
    /// Key on, engine off.
    On,
    /// Engine running.
    Running,
}

impl Ignition {
    pub const ALL: [Ignition; 3] = [Ignition::Off, Ignition::On, Ignition::Running];

    pub fn as_str(self) -> &'static str {
        match self {
            Ignition::Off => "off",
            Ignition::On => "on",
            Ignition::Running => "running",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Ignition::Off => "key in, not turned",
            Ignition::On => "key on, engine off",
            Ignition::Running => "engine running",
        }
    }

    /// What to tell the person before they press Enter.
    pub fn instruction(self) -> &'static str {
        match self {
            Ignition::Off => {
                "Put the key in the ignition (or the fob in the car) but do not turn it on \
                 or press start."
            }
            Ignition::On => {
                "Turn the ignition on (dashboard lights up) without starting the engine."
            }
            Ignition::Running => {
                "Start the engine and let it idle, in park with the parking brake on, \
                 outdoors or with good ventilation."
            }
        }
    }
}

impl fmt::Display for Ignition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, thiserror::Error)]
#[error("unknown ignition state {0:?} (expected off, on or running)")]
pub struct ParseIgnitionError(String);

impl FromStr for Ignition {
    type Err = ParseIgnitionError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim();
        Ignition::ALL
            .into_iter()
            .find(|i| i.as_str().eq_ignore_ascii_case(s))
            .ok_or_else(|| ParseIgnitionError(s.to_string()))
    }
}

/// Make, model and year as entered by the person running the capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Vehicle {
    make: String,
    model: String,
    year: u16,
}

#[derive(Debug, thiserror::Error)]
pub enum InvalidVehicle {
    #[error("make {0:?} has no letters or digits")]
    Make(String),
    #[error("model {0:?} has no letters or digits")]
    Model(String),
}

impl Vehicle {
    pub fn new(make: &str, model: &str, year: u16) -> Result<Self, InvalidVehicle> {
        let (make, model) = (make.trim(), model.trim());
        if slug(make).is_empty() {
            return Err(InvalidVehicle::Make(make.into()));
        }
        if slug(model).is_empty() {
            return Err(InvalidVehicle::Model(model.into()));
        }
        Ok(Self {
            make: make.into(),
            model: model.into(),
            year,
        })
    }

    pub fn make(&self) -> &str {
        &self.make
    }
    pub fn model(&self) -> &str {
        &self.model
    }
    pub fn year(&self) -> u16 {
        self.year
    }

    /// OBD-II became mandatory for US cars in model year 1996; anything after next
    /// year is probably a typo. Callers should warn, not reject.
    pub fn year_is_plausible(&self, current_year: i16) -> bool {
        (1996..=i32::from(current_year) + 1).contains(&i32::from(self.year))
    }
}

/// Lowercase ASCII letters and digits; every run of anything else becomes one `-`.
pub fn slug(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// Everything recorded in a capture's header.
#[derive(Debug, Clone)]
pub struct Metadata {
    pub vehicle: Vehicle,
    pub ignition: Ignition,
    pub started: ZonedDateTime,
}

impl Metadata {
    /// `<year>_<make>_<model>_<ignition>_<YYYYMMDD-HHMM>`, without extension.
    pub fn file_stem(&self) -> String {
        format!(
            "{}_{}_{}_{}_{}",
            self.vehicle.year,
            slug(&self.vehicle.make),
            slug(&self.vehicle.model),
            self.ignition,
            self.started.strftime("%Y%m%d-%H%M"),
        )
    }

    /// Name of the in-progress file, so an interrupted run is obviously incomplete.
    /// The process ID keeps a leftover from a crashed run in the same second from
    /// blocking a new one.
    pub fn temp_name(&self) -> String {
        format!(
            ".tmp-{}-{}.txt",
            self.started.strftime("%Y%m%d-%H%M%S"),
            std::process::id()
        )
    }

    /// Transcript header, as comment text (one field per line, no `#`).
    ///
    /// The date carries the UTC offset but not the time zone name.
    pub fn header(&self) -> String {
        format!(
            "evoke-obd capture (format {FORMAT_VERSION})\n\
             Vehicle and ignition values were entered by the person running the capture.\n\
             make: {}\n\
             model: {}\n\
             year: {}\n\
             ignition: {} ({})\n\
             date: {}\n\
             tool: evoke-obd {}",
            self.vehicle.make,
            self.vehicle.model,
            self.vehicle.year,
            self.ignition,
            self.ignition.description(),
            self.started.strftime("%Y-%m-%dT%H:%M:%S%:z"),
            env!("CARGO_PKG_VERSION"),
        )
    }
}

/// Give `tmp` its final name `<stem><suffix>.txt` in `dir`, adding `-2`, `-3`, ... until
/// the name is free. Never replaces an existing file.
pub fn finalize(tmp: &Path, dir: &Path, stem: &str, suffix: &str) -> io::Result<PathBuf> {
    for n in 1u32.. {
        let name = match n {
            1 => format!("{stem}{suffix}.txt"),
            n => format!("{stem}{suffix}-{n}.txt"),
        };
        let target = dir.join(name);
        // A hard link fails atomically if the target exists; rename would replace it.
        let moved = match fs::hard_link(tmp, &target) {
            Ok(()) => fs::remove_file(tmp),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(e),
            // Filesystem without hard links (e.g. exFAT).
            Err(_) => reserve_and_rename(tmp, &target),
        };
        match moved {
            Ok(()) => return Ok(target),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    unreachable!("ran out of suffixes")
}

/// Rename `from` to `to`, failing with `AlreadyExists` if `to` exists.
///
/// Rename alone would replace an existing capture, so the name is first claimed by
/// atomically creating an empty file, and the rename then replaces only that. Being
/// interrupted in between leaves an obviously empty `to` and an intact `from`; copying
/// the contents instead could leave a truncated file that looks complete.
fn reserve_and_rename(from: &Path, to: &Path) -> io::Result<()> {
    drop(File::create_new(to)?);
    let renamed = fs::rename(from, to);
    if renamed.is_err() {
        let _ = fs::remove_file(to);
    }
    renamed
}

/// One titled group of commands in a capture.
#[derive(Debug)]
pub struct Section {
    pub title: &'static str,
    pub commands: &'static [&'static str],
    /// Sent after `commands` to undo adapter state they set. If the section fails
    /// partway, these are still attempted (best effort) before the error is returned,
    /// so the state doesn't leak into a later session that skips `ATZ`.
    pub restore: &'static [&'static str],
}

/// The fixed command sequence a capture sends after `init()`.
pub const PLAN: &[Section] = &[
    Section {
        title: "identity",
        commands: &["ATI", "STI", "ATRV"],
        restore: &[],
    },
    Section {
        title: "protocol, headers on",
        commands: &["ATH1", "ATSP0", "0100", "ATDP"],
        restore: &[],
    },
    Section {
        title: "functional queries (all ECUs)",
        commands: &[
            "0120", "0140", "0160", "0101", "03", "07", "0902", "0904", "010C", "010D", "0105",
        ],
        restore: &[],
    },
    Section {
        title: "on-board monitor results (mode 06)",
        // Support bitmaps for every MID range (a fixed plan can't follow them), then
        // misfire general data (A1) and cylinders 1-4 (A2-A5). Unsupported MIDs answer
        // NO DATA.
        commands: &[
            "0600", "0620", "0640", "0660", "0680", "06A0", "06C0", "06E0", "06A1", "06A2", "06A3",
            "06A4", "06A5",
        ],
        restore: &[],
    },
    Section {
        title: "targeted query: engine ECU 7E0, replies from 7E8 only",
        commands: &["ATSH 7E0", "ATCRA 7E8", "0902", "0101", "03"],
        // ATAR drops the receive filter; ATSH 7DF restores the functional address.
        restore: &["ATAR", "ATSH 7DF"],
    },
];

/// Progress reported by [`run`] as it goes.
#[derive(Debug)]
pub enum Event<'a> {
    Section(&'a str),
    Sent {
        command: &'a str,
        response: &'a Response,
    },
    /// The adapter gave no prompt in time. The transcript gets a `!` line with the
    /// partial response, and the capture continues.
    Timeout {
        command: &'a str,
        partial: &'a str,
    },
}

/// What a completed capture saw.
#[derive(Debug, Default)]
pub struct Summary {
    pub adapter: Option<AdapterInfo>,
    /// Commands that got a response (including `NO DATA`, `?` and adapter errors),
    /// counting the ones `init()` sends.
    pub answered: usize,
    pub timeouts: Vec<String>,
    /// CAN IDs of the ECUs that answered the headers-on `0100`, in arrival order.
    pub responders: Vec<String>,
}

/// Run `init()` and then every command in [`PLAN`], annotating the transcript with
/// section markers and the adapter identity.
///
/// Adapter replies such as `NO DATA` or `UNABLE TO CONNECT` are data, not failures.
/// Timeouts are recorded and skipped. `init()` failing, an I/O error, or an adapter that
/// stays silent after a timeout ends the capture with `Err` (after attempting the failed section's [`Section::restore`] commands);
/// whatever was recorded until then stays in the transcript.
pub fn run<T: Transport>(
    elm: &mut Elm<T>,
    mut on_event: impl FnMut(Event),
) -> Result<Summary, CommandError> {
    let mut summary = Summary::default();

    on_event(Event::Section("init"));
    elm.annotate("--- init ---")?;
    elm.init()?;
    // init() only succeeds if the reset and every setting were answered.
    summary.answered += 1 + INIT_SETTINGS.len();

    for section in PLAN {
        on_event(Event::Section(section.title));
        if let Err(e) = run_section(elm, section, &mut summary, &mut on_event) {
            restore_after_error(elm, section.restore);
            return Err(e);
        }
    }
    Ok(summary)
}

fn run_section<T: Transport>(
    elm: &mut Elm<T>,
    section: &Section,
    summary: &mut Summary,
    on_event: &mut impl FnMut(Event),
) -> Result<(), CommandError> {
    elm.annotate(&format!("--- {} ---", section.title))?;
    let mut elm_id = None;
    let mut stn_id = None;
    for &command in section.commands.iter().chain(section.restore) {
        let response = match elm.command(command) {
            Ok(r) => r,
            Err(CommandError::Timeout { partial, .. }) => {
                on_event(Event::Timeout {
                    command,
                    partial: &partial,
                });
                summary.timeouts.push(command.to_string());
                continue;
            }
            Err(e) => return Err(e),
        };
        summary.answered += 1;
        if let Response::Text(lines) = &response {
            match command {
                "ATI" => elm_id = lines.first().cloned(),
                "STI" => stn_id = lines.first().cloned(),
                "0100" if summary.responders.is_empty() => {
                    summary.responders = lines.iter().filter_map(|l| responder(l)).collect();
                }
                _ => {}
            }
        }
        on_event(Event::Sent {
            command,
            response: &response,
        });
    }
    if let Some(elm_id) = elm_id {
        elm.annotate(&format!(
            "adapter: {elm_id} / {}",
            stn_id.as_deref().unwrap_or("not STN")
        ))?;
        summary.adapter = Some(AdapterInfo { elm_id, stn_id });
    }
    Ok(())
}

/// Best effort: send every command and ignore the results, so the original error is the
/// one reported. A recorder failure doesn't stop this: `send_raw` records only after the
/// adapter has answered, so the command has still been applied.
fn restore_after_error<T: Transport>(elm: &mut Elm<T>, commands: &[&str]) {
    if commands.is_empty() {
        return;
    }
    let _ = elm.annotate("restoring adapter state after the error");
    for command in commands {
        let _ = elm.command(command);
    }
}

/// The header of a headers-on `41 00` line: `7E8 06 41 00 ...` gives `7E8`, a 29-bit
/// `18 DA F1 10 06 41 00 ...` gives `18 DA F1 10`. `None` without a header.
fn responder(line: &str) -> Option<String> {
    let tokens: Vec<&str> = line.split_whitespace().collect();
    let at = tokens.windows(2).position(|w| w == ["41", "00"])?;
    // tokens[at - 1] is the frame's length byte.
    let header = tokens.get(..at.checked_sub(1)?)?;
    (!header.is_empty()).then(|| header.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta() -> Metadata {
        Metadata {
            vehicle: Vehicle::new("Land Rover", "Range Rover (L322)", 2008).unwrap(),
            ignition: Ignition::On,
            started: "2026-11-17T09:05:07-08:00[America/Los_Angeles]"
                .parse()
                .unwrap(),
        }
    }

    #[test]
    fn slugs() {
        assert_eq!(slug("Land Rover"), "land-rover");
        assert_eq!(slug("  Range Rover (L322) "), "range-rover-l322");
        assert_eq!(slug("F-150 / XLT"), "f-150-xlt");
        assert_eq!(slug("Citroën"), "citro-n");
        assert_eq!(slug("--"), "");
    }

    #[test]
    fn vehicle_rejects_empty_slugs() {
        assert!(matches!(
            Vehicle::new(" ", "x", 2000),
            Err(InvalidVehicle::Make(_))
        ));
        assert!(matches!(
            Vehicle::new("x", "()", 2000),
            Err(InvalidVehicle::Model(_))
        ));
    }

    #[test]
    fn plausible_years() {
        let v = |y| Vehicle::new("a", "b", y).unwrap();
        assert!(v(1996).year_is_plausible(2026));
        assert!(v(2027).year_is_plausible(2026));
        assert!(!v(1995).year_is_plausible(2026));
        assert!(!v(2028).year_is_plausible(2026));
    }

    #[test]
    fn ignition_parses() {
        assert_eq!("Running".parse::<Ignition>().unwrap(), Ignition::Running);
        assert_eq!(" off ".parse::<Ignition>().unwrap(), Ignition::Off);
        assert!("acc".parse::<Ignition>().is_err());
    }

    #[test]
    fn names_and_header() {
        let m = meta();
        assert_eq!(
            m.file_stem(),
            "2008_land-rover_range-rover-l322_on_20261117-0905"
        );
        assert_eq!(
            m.temp_name(),
            format!(".tmp-20261117-090507-{}.txt", std::process::id())
        );
        let h = m.header();
        assert!(h.contains("\nmake: Land Rover\n"), "{h}");
        assert!(h.contains("\nignition: on (key on, engine off)\n"), "{h}");
        assert!(h.contains("\ndate: 2026-11-17T09:05:07-08:00\n"), "{h}");
        assert!(!h.contains("America"), "zone name is left out: {h}");
    }

    #[test]
    fn finalize_never_overwrites() {
        let dir = std::env::temp_dir().join(format!("evoke-obd-fin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mk = |body: &str| {
            let p = dir.join(".tmp");
            std::fs::write(&p, body).unwrap();
            p
        };
        let a = finalize(&mk("a"), &dir, "s", "").unwrap();
        let b = finalize(&mk("b"), &dir, "s", "").unwrap();
        let c = finalize(&mk("c"), &dir, "s", "-partial").unwrap();
        assert_eq!(a.file_name().unwrap(), "s.txt");
        assert_eq!(b.file_name().unwrap(), "s-2.txt");
        assert_eq!(c.file_name().unwrap(), "s-partial.txt");
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "a");
        assert!(!dir.join(".tmp").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The fallback for filesystems without hard links.
    #[test]
    fn reserve_and_rename_never_overwrites() {
        let dir = std::env::temp_dir().join(format!("evoke-obd-reserve-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (src, dst) = (dir.join("src"), dir.join("dst"));
        std::fs::write(&src, "new").unwrap();
        reserve_and_rename(&src, &dst).unwrap();
        assert_eq!(std::fs::read_to_string(&dst).unwrap(), "new");
        assert!(!src.exists());

        std::fs::write(&src, "newer").unwrap();
        let err = reserve_and_rename(&src, &dst).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(&dst).unwrap(), "new");
        assert!(src.exists(), "source kept on failure");

        let other = dir.join("other");
        reserve_and_rename(&dir.join("missing"), &other).unwrap_err();
        assert!(!other.exists(), "reservation removed when the rename fails");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn responder_ids() {
        assert_eq!(
            responder("7E8 06 41 00 BE 3F A8 13").as_deref(),
            Some("7E8")
        );
        assert_eq!(
            responder("18 DA F1 10 06 41 00 BE 3F A8 13").as_deref(),
            Some("18 DA F1 10")
        );
        assert_eq!(responder("41 00 BE 3F A8 13"), None);
        assert_eq!(responder("7E8 03 41 0D 00"), None);
    }

    fn obd_commands() -> impl Iterator<Item = &'static str> {
        PLAN.iter()
            .flat_map(|s| s.commands.iter().chain(s.restore).copied())
            .filter(|c| !c.starts_with("AT") && !c.starts_with("ST"))
    }

    #[test]
    fn plan_never_clears_codes() {
        for cmd in obd_commands() {
            assert!(
                cmd.chars().all(|c| c.is_ascii_hexdigit()),
                "{cmd:?} is not a plain OBD request"
            );
            assert!(!cmd.starts_with("04"), "{cmd:?} is mode 04 (clear DTCs)");
        }
    }

    #[test]
    fn plan_restores_functional_addressing() {
        assert!(PLAN.iter().any(|s| !s.restore.is_empty()));
        for s in PLAN {
            let targets = s
                .commands
                .iter()
                .any(|c| c.starts_with("ATSH") || c.starts_with("ATCRA"));
            if targets {
                assert_eq!(s.restore, ["ATAR", "ATSH 7DF"], "{}", s.title);
            }
        }
    }
}
