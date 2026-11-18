# Findings and roadmap

Status as of 2026-11-17, after the first captures from real hardware.

## 1. Where the project stands

`evoke-obd` is a Rust library and CLI for talking to a car over OBD-II through an
ELM327/STN adapter. Implemented so far:

- `transport`: byte pipe trait, `SerialTransport`, `ReplayTransport`.
- `transcript`: plain-text `> cmd` / `< response` format, `Recorder`, `load`/`parse`.
- `adapter`: `Elm<T>` with `send_raw`, `command`, `init`, `identify`, `voltage`, `protocol`;
  `Response` parser (`Ok`, `NoData`, `Unknown`, `Error`, `Text`).
- CLI: `ports`, `raw` (interactive, `--record`, `--replay`), `info`.

Not implemented: anything OBD-level (modes, PIDs, DTCs, VIN, multi-frame handling).
Tests ran only against a hand-written, synthetic fixture until the captures below.

## 2. What the first real captures showed

The captures use a generic vehicle profile, with adapter `STN2232 v5.12.4`
reporting `ELM327 v1.4b` for `ATI`, protocol
`ISO 15765-4 (CAN 11/500)`. Three sessions were recorded: key in/off, key on/engine off,
engine running. Fixtures are in `tests/fixtures/{key_in_engine_off,key_on_engine_off,engine_running}.txt`;
vehicle and calibration identifiers are synthetic.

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
   off). Probably a stale value held by the sleeping module. This is why the scenario
   cannot be inferred reliably from a single capture's data; it should be declared by
   the person running it.
9. **Vehicle observations:** the check engine light is on (`0101` MIL bit set, DTC
   count 1) and the stored code decodes to P0304. Battery voltage with the engine off
   (11.4 to 11.7 V) looks low; the charging system looks fine (14.2 V running). Neither
   is a project issue, but they make useful fixture content.

## 3. Phase 1: `capture` subcommand

**Status: implemented** (`src/capture.rs`, `evoke-obd capture`), with the amendments
noted inline below. Not yet run against a real vehicle; it is tested against the
synthetic `tests/fixtures/synthetic_capture.txt`.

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
3. **Targeted ECU section:** `ATSH 7E0`, `ATCRA 7E8`, then `0902`, `0101`, `03`, then
   `ATAR` to clear the receive filter and `ATSH 7DF` to restore functional addressing
   (adapter state persists across sessions, see finding 5). This shows whether the
   engine ECU can be queried alone, which sidesteps interleaving entirely.

A command that times out is not recorded as an exchange (`send_raw` returns the error
before recording). The capture writes a `# timeout: <cmd> (partial: "...")` comment,
warns and continues. `init()` failing or an I/O error ends the run as `-partial`.

Ctrl-C is not handled: an interrupted run leaves its `.tmp-*` file, and the next
`capture` lists any such leftovers when it starts.

The capture does its own `ATH1` step after `init()`, so the existing `init()` and its
tests are unchanged.

**Out of scope for phase 1:** online vehicle lookup, `capture.cfg`, VIN redaction or
promotion into `tests/fixtures/`, and inferring the scenario from the data.

## 4. Phase 2: OBD layer

Build against the real transcripts, in this order:

1. Mode 01 request/response framing: check the `41 <pid>` echo, handle `NO DATA`, return a
   list of per-ECU responses (using headers to attribute them).
2. Supported-PID discovery by chaining `0100`/`0120`/... bitmasks.
3. A few decoders: RPM, speed, coolant temperature, engine load, throttle, intake air temp.
4. Mode 03/07 DTC parsing into `P`/`C`/`B`/`U` codes, plus the count and MIL bit from `0101`.
   Report which ECUs answered so that a partial responder set is visible.
5. Mode 09 VIN and calibration IDs, with ISO-TP multi-frame reassembly keyed by CAN ID.
6. Replace the synthetic fixture in `tests/replay.rs` with promoted real captures.

## 5. Possible future work

- `capture.cfg` (TOML): default make/model, default answer for the vehicle lookup.
- Opt-in online vehicle lookup (e.g. NHTSA vPIC) from the VIN. Opt-in because it sends the
  VIN to a third party; if declined, fall through to the make/model/year prompts.
- A `promote` step that copies a capture into `tests/fixtures/` with the VIN (and possibly
  calibration IDs) replaced by fake values. Replay does not check response contents, so
  redacted files still work.
- Scenario sanity checks: compare the declared ignition state against the data (RPM,
  voltage) and warn on a mismatch, noting that the declared value stays authoritative.
- Live data view, DTC clear (with an explicit confirmation, since it also resets readiness
  monitors), freeze-frame data (mode 02), and manufacturer-specific STN features.
- Support for adapters other than STN2232 and for non-CAN protocols (ISO 9141, KWP),
  driven by more real captures.

## 6. Open questions

- Whether ECU roles (engine vs. transmission) can be identified from CAN IDs and PID
  masks alone, or only guessed.
- How consistently other cars order responders and which ECUs wake with the key off.
- Whether `ATSH 7E0` / `ATCRA 7E8` behave the same on non-STN adapters.
