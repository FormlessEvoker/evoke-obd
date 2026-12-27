# Findings and roadmap

Status as of 2026-12-27, after the first captures from real hardware and nine runs of
`evoke-obd capture`, five of them with mode 06.

## 1. Where the project stands

`evoke-obd` is a Rust library and CLI for talking to a car over OBD-II through an
ELM327/STN adapter. Implemented so far:

- `transport`: byte pipe trait, `SerialTransport`, `ReplayTransport`.
- `transcript`: plain-text `> cmd` / `< response` format, `Recorder`, `load`/`parse`.
- `adapter`: `Elm<T>` with `send_raw`, `command`, `init`, `identify`, `voltage`, `protocol`;
  `Response` parser (`Ok`, `NoData`, `Unknown`, `Error`, `Text`).
- `capture`: labelled, read-only capture runs (section 4).
- CLI: `ports`, `raw` (interactive, `--record`, `--replay`), `info`, `capture`.

Not implemented: anything OBD-level (modes, PIDs, DTCs, VIN, multi-frame handling).
`tests/capture.rs` replays a de-identified real capture; `tests/replay.rs` still uses
the synthetic `synthetic_elm327_info.txt`.

## 2. What the first real captures showed

The captures use a generic vehicle profile, with adapter `STN2232 v5.12.4`
reporting `ELM327 v1.4b` for `ATI`, protocol
`ISO 15765-4 (CAN 11/500)`. Three sessions were recorded: key in/off, key on/engine off,
engine running. Fixtures are in `tests/fixtures/{key_in_engine_off,key_on_engine_off,engine_running}.txt`;
vehicle and calibration identifiers are synthetic.

The key in/off and engine running fixtures were originally saved under each other's names.
This was spotted by comparing with the `capture` runs (section 3) and corrected on
2026-11-17. The table and findings below were always based on the data in each file.

| | Key in, off | Key on, engine off | Engine running |
|---|---|---|---|
| `ATRV` | 11.7 V | 11.4 V | 14.2 V |
| ECUs answering `0100` | 1 | 2 | 2 |
| `0160`, `0902` | `NO DATA` | answered | answered |
| `03` | `43 00` | `43 01 03 04` and `43 00` | same |
| RPM (`010C`) | ~899 (stale?) | 0 | ~894 and ~897 |

Findings:

1. **Several ECUs answer every functional request, in no stable order.** `0100` returned
   the two ECUs in opposite order in different sessions. Mode 01 results must be a list.
2. **A sleeping ECU is invisible, not "clean".** With the key off, only one module
   answered, and `03` returned `43 00`. The engine ECU, which holds the stored code, was
   asleep. A DTC reader must not treat "no response" or a partial set of responders as
   "no codes".
3. **`ATH0` makes multi-frame replies ambiguous.** The `0904` reply from two ECUs arrives
   as interleaved lines (`013, 0:, 013, 0:, 1:, 1:, 2:, 2:`). Frames can only be matched to
   their ECU by assuming arrival order. With `ATH1` each line carries its CAN ID
   (`7E8`/`7E9`), which removes the ambiguity.
4. **Multi-frame framing with headers off:** a line like `014` is the total length in hex;
   `0:`, `1:`, `2:` lines are the frames. The VIN is the 17 bytes after `49 02 01`.
   Data lines end in a trailing space (`ATS1`).
5. **Echo state persists across sessions.** Only the first capture shows `ATZ` echoed;
   the adapter was still in `ATE0` for the next two. The parser has to cope with both.
6. **Real `ATDP` output** is `AUTO, ISO 15765-4 (CAN 11/500)`, not bare `AUTO`.
7. **`init()` works on real hardware.** `ATZ` plus the four setup commands succeeded in
   all three sessions.
8. **The key-off RPM of ~899 contradicts the other signals** (voltage 11.7 V, engine
   off). It came from the only module awake (headers were off, so it can't be attributed;
   most likely 7E9). Coolant read 42 °C in that session, so the engine had been running
   recently. In the later key-off `capture` run, with a cold engine (26 °C), 7E9 reported
   0 RPM. Working hypothesis: the module keeps reporting the last RPM for a while after
   the engine stops. Either way, RPM can't establish the scenario; it has to be declared
   by the person running the capture.
9. **Vehicle observations:** the check engine light is on (`0101` MIL bit set, DTC
   count 1) and the stored code decodes to P0304. Battery voltage with the engine off
   (11.4 to 11.7 V) looks low; the charging system looks fine (14.2 V running). Neither
   is a project issue, but they make useful fixture content.

## 3. What the first `capture` runs showed

Three runs of `evoke-obd capture` on the same vehicle and adapter, with headers on
(`ATH1`), taken about 30 seconds apart in the order key on, key in/off, engine running.
All 30 commands answered in each run, with no timeouts. The key-on run is in
`tests/fixtures/capture_key_on_engine_off.txt`, with the VIN and calibration IDs replaced
and the vehicle and date details removed.

| | Key in, off | Key on, engine off | Engine running |
|---|---|---|---|
| `ATRV` | 11.9 V | 11.6 V | 14.0 V |
| ECUs answering `0100` | 7E9 | 7E8, 7E9 | 7E8, 7E9 |
| Targeted `ATSH 7E0` queries | `NO DATA` | answered by 7E8 | answered by 7E8 |
| `03` / `07` from 7E8 | (asleep) | P0304 / P0304 | P0304 / P0304 |
| RPM (`010C`) | 0 (7E9) | 0 | ~1553 (7E8), ~1549 (7E9) |
| Coolant (`0105`) | 26 °C | 26 °C | 28 °C |

Findings (numbered on from section 2):

10. **Targeted queries work on the STN2232.** After `ATSH 7E0` and `ATCRA 7E8`, only 7E8
    replies, and the VIN arrives as three frames with no interleaving.
11. **A sleeping engine ECU can be detected.** With the key off, the functional `03`
    returned only `7E9 02 43 00`, while the targeted `0902`, `0101` and `03` returned
    `NO DATA`. Asking 7E0 directly tells "engine ECU asleep" apart from "no codes". The
    engine ECU stopped answering within about 30 seconds of the key-on run.
12. **ECU roles on this vehicle.** 7E8 is the engine ECU: it answers when addressed as
    7E0, and it holds the VIN, the stored code and the widest PID set. 7E9 matches the
    standard transmission-module address (7E1 → 7E9) and is the only module awake with
    the key in but not turned.
13. **Responder order varies per request, not just per session.** In the key-on run,
    `0120` came back 7E9 first and `0140` came back 7E8 first. Only the headers attribute
    replies reliably.
14. **Supported-PID chaining is per ECU.** 7E9's `0140` mask ends in `00` (no `0160`
    range) and 7E8's ends in `01`. With the key off, `0160` returned `NO DATA`; with the
    key on, only 7E8 answered it.
15. **ISO-TP framing with headers on.** A first frame `10 LL` gives the payload length:
    `0x14` (20) for the VIN (`49 02 01` + 17 bytes), `0x13` (19) for a calibration ID
    (`49 04 01` + 16 bytes). Consecutive frames (`21`, `22`) show the full 8-byte CAN
    frame, including padding (the trailing `00` in the last `0904` frame), so reassembled
    data must be cut to the first-frame length. Single frames show only their declared
    length. The reassembled VIN's check digit validates.
16. **Mode 03/07 replies on CAN carry a count byte.** `43 01 03 04` is one code, `03 04`
    (P0304); `47 01 03 04` is the same code pending.
17. **Several ECUs answer the same PID independently.** Running RPM was 1553 from 7E8 and
    1549 from 7E9, and both report coolant temperature. Prefer the engine ECU's value;
    don't merge them.
18. **Signals that separate the ignition states.** Voltage above about 13 V marks
    running (alternator charging) in every capture so far. On this vehicle the responder
    set separates off (7E9 only) from on (7E8 and 7E9). RPM is unreliable (finding 8).
19. **Vehicle observations.** P0304 is now pending as well as stored; the earlier
    captures showed no pending code, so the cylinder 4 misfire is recurring. All
    readiness monitors are complete. Resting battery voltage (11.9 V, key off) is still
    low. The running capture was a cold start: fast idle around 1550 RPM, versus about
    897 RPM warm in section 2.

### Later runs, with mode 06

Six more engine-running captures were taken on the same vehicle: four in one session (A)
and two in a later one (B). All but the first include the mode 06 queries. Every command
got a reply, with no timeouts. The last run is in
`tests/fixtures/capture_engine_running.txt`, de-identified the same way.

Cylinder 4 misfire counts (MID `A5`):

| Capture | Coolant | TID `0C` (this driving cycle) | TID `0B` (10-cycle average) |
|---|---|---|---|
| A, first with mode 06 | 85 °C | 687 | 209 |
| A, 4 min later | 85 °C | 747 | 209 |
| A, 15 min later | 85 °C | 890 | 209 |
| B, cold start | 29 °C | 1 | 848 |
| B, 30 min later | 83 °C | 2396 | 848 |

20. **Only 7E8 answers mode 06**, and its support masks chain like mode 01's. `06A0`
    returns `78 00 00 00`: MIDs `A2` to `A5` (cylinders 1 to 4) are supported and `A1`
    (general misfire data) is not, so `06A1` returns `NO DATA`. So do `06C0` and `06E0`.
21. **Mode 06 reply layout on CAN.** After `46`, each result is 9 bytes: MID, TID, unit
    and scaling ID, then value, minimum and maximum (2 bytes each). Each misfire MID
    returns two results in one 19-byte ISO-TP message. Unit `24` is a plain count. The
    limits are `0000` to `FFFF`, so the pass/fail limits carry no information here. The
    TID meanings above are the standard ones, not confirmed for this vehicle.
22. **The misfire is confined to cylinder 4**, matching P0304, which was stored and
    pending in all six runs. Cylinders 1 to 3 read 0 or 1 throughout. The average rose
    from 209 to 848 between the two sessions.

## 4. Phase 1: `capture` subcommand

**Status: implemented** (`src/capture.rs`, `evoke-obd capture`), with the amendments
noted inline below. Run against a real vehicle nine times (section 3); tested against
the de-identified `tests/fixtures/capture_engine_running.txt`.

Goal: make recording a useful, labelled fixture one command.

**Invocation.** `evoke-obd capture [conn flags] [--make M] [--model M] [--year Y] [--ignition off|on|running]`.
Missing values are prompted for. Flags make it scriptable.

**Ignition values.**
- `off`: key in, not turned.
- `on`: key on, engine off.
- `running`: engine on.

The prompt tells the person to put the car in that state and press Enter.

**Files.**
- Directory `captures/` is tracked via `.gitkeep`; its contents are git-ignored.
- Written to `captures/.tmp-<timestamp>-<pid>.txt` during the run, renamed on success to
  `captures/<year>_<make>_<model>_<ignition>_<YYYYMMDD-HHMM>.txt`. Make and model are
  lowercased with non-alphanumerics turned into `-`. Never overwrite; add a suffix.
- On failure partway, rename to `...-partial.txt` rather than leaving something that
  looks complete.
- A header of `#` comments records make, model, year, ignition state (as declared),
  date, tool version and adapter ID. The transcript parser already ignores comments.

**Command sequence** (fixed allowlist; never includes mode `04`):

1. Setup and identity: `init()`, `ATI`, `STI`, `ATRV`, then `ATH1`, `ATSP0`, `0100`, `ATDP`.
2. Functional queries with headers on: `0120`, `0140`, `0160`, `0101`, `03`, `07`, `0902`,
   `0904`, `010C`, `010D`, `0105`.
3. **Mode 06 (on-board monitor results):** the support masks `0600` to `06E0`, then `06A1`
   to `06A5` for misfire data (general, cylinders 1 to 4). Added in capture format 3; the
   five development captures that already have it are labelled format 2.
4. **Targeted ECU section:** `ATSH 7E0`, `ATCRA 7E8`, then `0902`, `0101`, `03`, then
   `ATAR` to clear the receive filter and `ATSH 7DF` to restore functional addressing
   (adapter state persists across sessions, see finding 5). This shows whether the
   engine ECU can be queried alone, which sidesteps interleaving entirely.

A command that times out is recorded as a `!` line holding the partial response
(capture format 2; format 1 only wrote a `# timeout:` comment, so its timeouts can't be
replayed). The capture warns and continues, and replaying the transcript reproduces the
timeout. `init()` failing or an I/O error ends the run as `-partial`; if that happens in
the targeted section, `ATAR` and `ATSH 7DF` are still attempted first.

Ctrl-C is not handled: an interrupted run leaves its `.tmp-*` file, and the next
`capture` lists any such leftovers when it starts.

The capture does its own `ATH1` step after `init()`, so the existing `init()` and its
tests are unchanged.

**Out of scope for phase 1:** online vehicle lookup, `capture.cfg`, VIN redaction or
promotion into `tests/fixtures/`, and inferring the scenario from the data.

## 5. Phase 2: OBD layer

Build against the real transcripts, in this order:

1. Response framing: check the `41 <pid>` echo, handle `NO DATA`, return a list of per-ECU
   responses (using headers to attribute them; order is not stable, finding 13). Include
   ISO-TP multi-frame reassembly keyed by CAN ID and cut to the first-frame length
   (finding 15); steps 4 to 6 all need it.
2. Supported-PID discovery by chaining `0100`/`0120`/... bitmasks, per ECU (finding 14).
3. A few decoders: RPM, speed, coolant temperature, engine load, throttle, intake air temp.
   When several ECUs answer a PID, prefer the engine ECU (finding 17).
4. Mode 03/07 DTC parsing into `P`/`C`/`B`/`U` codes, including the CAN count byte
   (finding 16), plus the count and MIL bit from `0101`. Three or more codes make a
   multi-frame reply. Report which ECUs answered so that a partial responder set is
   visible. If 7E8 is missing, query 7E0 directly and report "engine ECU not responding"
   rather than "no codes" (finding 11).
5. Mode 06 misfire counts per cylinder (MIDs `A2` onward, TIDs `0B` and `0C`; findings 20
   to 22). General mode 06 decoding is left for later: it needs the full unit and scaling
   table, and many test IDs are manufacturer-specific.
6. Mode 09 VIN and calibration IDs.
7. Base the OBD tests on `capture_key_on_engine_off.txt` (format 1, no mode 06) and
   `capture_engine_running.txt`, plus a de-identified key-off capture, and retire
   `synthetic_elm327_info.txt` from `tests/replay.rs`.

## 6. Possible future work

- Late replies after a timeout. Input is cleared before each command, but a reply that
  arrives after that could still be recorded against the next command. Likely fix: after a
  timeout, wait for the late prompt or a short quiet period before sending anything else.
  Do this before phase 2's live queries rely on it, since a mismatched reply there is a
  wrong reading. Checking that a reply matches its request catches many cases, but not a
  repeat of the same request.
- `capture.cfg` (TOML): default make/model, default answer for the vehicle lookup.
- Opt-in online vehicle lookup (e.g. NHTSA vPIC) from the VIN. Opt-in because it sends the
  VIN to a third party; if declined, fall through to the make/model/year prompts.
- A `promote` step that copies a capture into `tests/fixtures/` with the VIN (and possibly
  calibration IDs) replaced by fake values. Replay does not check response contents, so
  redacted files still work.
- Scenario sanity checks: compare the declared ignition state against the data and warn
  on a mismatch, noting that the declared value stays authoritative. Voltage is the most
  reliable signal so far; responder set may help per vehicle; RPM does not (finding 18).
- Live data view, DTC clear (with an explicit confirmation, since it also resets readiness
  monitors), freeze-frame data (mode 02), and manufacturer-specific STN features.
- Support for adapters other than STN2232 and for non-CAN protocols (ISO 9141, KWP),
  driven by more real captures.

## 7. Open questions

- ~~Whether ECU roles (engine vs. transmission) can be identified from CAN IDs and PID
  masks alone, or only guessed.~~ Partly answered (finding 12): a targeted `7E0` query
  confirms the engine ECU. Other roles still rest on the standard address convention.
- How consistently other cars order responders and which ECUs wake with the key off. On
  this vehicle, order varies per request and only 7E9 wakes with the key off.
- Whether `ATSH 7E0` / `ATCRA 7E8` behave the same on non-STN adapters.
