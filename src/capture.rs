//! Recording labelled transcripts from a real vehicle (`evoke-obd capture`).
//!
//! A capture asks the car what it supports and then requests all of it. It only reads:
//! every request to the car is a [`ReadRequest`], which can't express mode `04` (clear
//! DTCs, which also resets readiness monitors).

use std::fmt;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use jiff::ZonedDateTime;

use crate::adapter::{AdapterError, AdapterInfo, CommandError, Elm, INIT_SETTINGS, Response};
use crate::support::{FREEZE_FRAME_CODE, MAX_COMBINED, ReadRequest, Service, Support};
use crate::transport::Transport;

/// Bumped when the header fields, the command plan or the transcript lines change shape.
///
/// 2: timeouts are recorded as `!` lines (format 1 only wrote a `# timeout:` comment).
/// 3: mode 06 queries added to the plan. Some development captures labelled format 2
/// already contain them.
/// 4: late replies are recorded as `~` lines, commands sent to recover from a timeout
/// appear in the transcript, and each reply has a comment with its timing.
/// 5: the requests depend on what the car supports, instead of being a fixed list.
/// 6: ends early if no ECU answers, and skips the freeze-frame data if none is stored.
pub const FORMAT_VERSION: u32 = 6;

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

/// Titles of the parts of a capture, in order. Each starts with a `--- title ---` comment.
pub const SECTIONS: [&str; 9] = [
    IDENTITY,
    PROTOCOL,
    SUPPORT,
    CODES,
    LIVE_DATA,
    FREEZE_FRAME,
    MONITORS,
    VEHICLE_INFO,
    TARGETED,
];
const IDENTITY: &str = "identity";
const PROTOCOL: &str = "protocol, headers on";
const SUPPORT: &str = "what each ECU supports";
const CODES: &str = "trouble codes";
const LIVE_DATA: &str = "live data (mode 01)";
const FREEZE_FRAME: &str = "freeze frame (mode 02)";
const MONITORS: &str = "on-board monitor results (mode 06)";
const VEHICLE_INFO: &str = "vehicle information (mode 09)";
const TARGETED: &str = "targeted query: engine ECU 7E0, replies from 7E8 only";

/// Requested even if no mask lists them, so a capture has the basics when the masks can't
/// be read, and shows how the car answers when they are unsupported. The code that stored a
/// freeze frame is always requested too.
const ALWAYS: &[(Service, &[u8])] = &[
    (Service::LiveData, &[0x01, 0x05, 0x0C, 0x0D]),
    (Service::VehicleInfo, &[0x02, 0x04]),
];

/// The odometer. Requested alone, never combined with other signals, so that it can be
/// found and removed when a capture is de-identified.
pub(crate) const ODOMETER: u8 = 0xA6;

/// ATAR drops the receive filter; ATSH 7DF restores the functional address.
const RESTORE_ADDRESSING: [&str; 2] = ["ATAR", "ATSH 7DF"];

/// Noted in the transcript when [`run`] leaves something out.
pub(crate) const NO_ECU: &str = "no ECU answered, so nothing else was requested";
pub(crate) const NO_FREEZE_FRAME: &str = "no freeze frame stored, so its data was not requested";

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
    /// The adapter found no ECU to talk to, so the capture ended early.
    pub no_ecu: bool,
    /// What the ECUs said they support.
    pub support: Support,
}

/// Run `init()`, find out what the car supports and request all of it, annotating the
/// transcript with section markers and the adapter identity.
///
/// Adapter replies such as `NO DATA` or `UNABLE TO CONNECT` are data, not failures.
/// If the adapter can't connect to any ECU, even when asked again, the capture ends early
/// with `Ok`: it would search for several seconds on every further request.
/// Timeouts are recorded and skipped. `init()` failing, an I/O error, or an adapter that
/// stays silent after a timeout ends the capture with `Err`. If that happens while only the
/// engine ECU is addressed, the commands that undo it are still attempted (best effort), so
/// the state doesn't leak into a later session that skips `ATZ`. Whatever was recorded until
/// then stays in the transcript.
pub fn run<T: Transport>(
    elm: &mut Elm<T>,
    mut on_event: impl FnMut(Event),
) -> Result<Summary, CommandError> {
    on_event(Event::Section("init"));
    elm.annotate("--- init ---")?;
    elm.init()?;
    let mut run = Run {
        elm,
        // init() only succeeds if the reset and every setting were answered.
        summary: Summary {
            answered: 1 + INIT_SETTINGS.len(),
            ..Summary::default()
        },
        on_event,
    };
    run.identity()?;
    if !run.protocol()? {
        run.elm.annotate(NO_ECU)?;
        run.summary.no_ecu = true;
        return Ok(run.summary);
    }
    run.support()?;

    run.section(CODES)?;
    for request in [
        ReadRequest::stored_codes(),
        ReadRequest::pending_codes(),
        ReadRequest::permanent_codes(),
    ] {
        run.send(request.as_str())?;
    }
    for (title, service) in [
        (LIVE_DATA, Service::LiveData),
        (FREEZE_FRAME, Service::FreezeFrame),
        (MONITORS, Service::Monitors),
        (VEHICLE_INFO, Service::VehicleInfo),
    ] {
        run.section(title)?;
        let mut ids = run.summary.support.ids(service);
        let always = ALWAYS.iter().filter(|(s, _)| *s == service);
        ids.extend(always.flat_map(|(_, ids)| *ids));
        if service == Service::FreezeFrame {
            // The code that stored the frame comes first: it says whether there is one.
            ids.remove(&FREEZE_FRAME_CODE);
            let code = run.send(ReadRequest::item(service, FREEZE_FRAME_CODE).as_str())?;
            if code.is_some_and(|r| run.summary.support.no_freeze_frame(&r)) {
                run.elm.annotate(NO_FREEZE_FRAME)?;
                continue;
            }
        }
        for id in ids {
            run.send(ReadRequest::item(service, id).as_str())?;
        }
    }

    if let Err(e) = run.targeted() {
        restore_after_error(run.elm, &RESTORE_ADDRESSING);
        return Err(e);
    }
    Ok(run.summary)
}

struct Run<'a, T: Transport, F> {
    elm: &'a mut Elm<T>,
    summary: Summary,
    on_event: F,
}

impl<T: Transport, F: FnMut(Event)> Run<'_, T, F> {
    fn section(&mut self, title: &str) -> Result<(), CommandError> {
        (self.on_event)(Event::Section(title));
        self.elm.annotate(&format!("--- {title} ---"))?;
        Ok(())
    }

    /// Send one command and report it. `None` if it timed out.
    fn send(&mut self, command: &str) -> Result<Option<Response>, CommandError> {
        match self.elm.command(command) {
            Ok(response) => {
                self.summary.answered += 1;
                (self.on_event)(Event::Sent {
                    command,
                    response: &response,
                });
                Ok(Some(response))
            }
            Err(CommandError::Timeout { partial, .. }) => {
                (self.on_event)(Event::Timeout {
                    command,
                    partial: &partial,
                });
                self.summary.timeouts.push(command.to_string());
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    fn identity(&mut self) -> Result<(), CommandError> {
        self.section(IDENTITY)?;
        let mut first_line = |command: &str| {
            Ok::<_, CommandError>(match self.send(command)? {
                Some(Response::Text(lines)) => lines.into_iter().next(),
                _ => None,
            })
        };
        let elm_id = first_line("ATI")?;
        let stn_id = first_line("STI")?;
        self.send("ATRV")?;
        if let Some(elm_id) = elm_id {
            let stn = stn_id.as_deref().unwrap_or("not STN");
            self.elm.annotate(&format!("adapter: {elm_id} / {stn}"))?;
            self.summary.adapter = Some(AdapterInfo { elm_id, stn_id });
        }
        Ok(())
    }

    /// Connect to the car. `false` if the adapter can't, which it is asked twice.
    fn protocol(&mut self) -> Result<bool, CommandError> {
        self.section(PROTOCOL)?;
        self.send("ATH1")?;
        self.send("ATSP0")?;
        // Any request makes the adapter search for the protocol.
        let first = ReadRequest::item(Service::LiveData, 0x00);
        let failed = Some(Response::Error(AdapterError::UnableToConnect));
        let mut reply = self.send(first.as_str())?;
        if reply == failed {
            reply = self.send(first.as_str())?;
        }
        if let Some(Response::Text(lines)) = &reply {
            self.summary.responders = lines.iter().filter_map(|l| responder(l)).collect();
        }
        self.send("ATDP")?;
        Ok(reply != failed)
    }

    fn support(&mut self) -> Result<(), CommandError> {
        self.section(SUPPORT)?;
        let mut support = Support::default();
        for service in Service::ALL {
            support.discover(service, |request| self.send(request.as_str()))?;
        }
        self.summary.support = support;
        Ok(())
    }

    /// Queries to the engine ECU alone: some basics, then its live data again with several
    /// signals per request, to show whether the car supports that.
    fn targeted(&mut self) -> Result<(), CommandError> {
        self.section(TARGETED)?;
        self.send("ATSH 7E0")?;
        self.send("ATCRA 7E8")?;
        for request in [
            ReadRequest::item(Service::VehicleInfo, 0x02),
            ReadRequest::item(Service::LiveData, 0x01),
            ReadRequest::stored_codes(),
        ] {
            self.send(request.as_str())?;
        }
        let pids = self.summary.support.ids_of(Service::LiveData, "7E8");
        let pids: Vec<u8> = pids.into_iter().filter(|&p| p != ODOMETER).collect();
        for request in pids.chunks(MAX_COMBINED).filter_map(ReadRequest::live_data) {
            self.send(request.as_str())?;
        }
        for command in RESTORE_ADDRESSING {
            self.send(command)?;
        }
        Ok(())
    }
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
}
