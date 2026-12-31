# Findings and roadmap

Status as of 2026-12-31, after the logger's first run on a Raspberry Pi in a real car (the
first vehicle, parked). What to record next is listed in section 12.

## 1. Where the project stands

`evoke-obd` is a Rust library and CLI for talking to a car over OBD-II through an
ELM327/STN adapter. Implemented so far:

- `transport`: byte pipe trait, `SerialTransport`, `ReplayTransport`.
- `transcript`: plain-text `> cmd` / `< response` format, `Recorder`, `load`/`parse`.
- `adapter`: `Elm<T>` with `exchange` (reply and timing), `send_raw`, `command`, `init`, `identify`, `voltage`, `protocol`;
  `Response` parser (`Ok`, `NoData`, `Unknown`, `Error`, `Text`). After a timeout it gets
  back in step with the adapter before sending anything else (section 6).
- `support`: finds out which data each ECU offers, and builds requests that can only read.
- `poll`: asks the engine ECU for its data on a schedule and checks every reply (section 6).
- `capture`: labelled, read-only capture runs of everything a car offers (section 4).
- `deidentify`: writes a copy of a transcript without the VIN, calibration IDs and other
  identifying data (section 4).
- `examples/poll.rs`: checks the adapter's voltage while cranking and runs polling
  sessions on a car.
- CLI: `ports`, `raw` (interactive, `--record`, `--replay`), `info`, `capture`,
  `deidentify`.
- `evoke-obd-logger`, a second crate in the same workspace: the record format and the file
  writer, and the program that keeps sessions going (section 6).
- A Debian package for a 64-bit Raspberry Pi with both programs and a systemd service, and
  releases made by pushing a tag (`docs/raspberry-pi.md`).
- CI on pull requests and `main`, for both crates: formatting, clippy, tests, and building,
  installing, upgrading and removing the package. `tests/fixture_privacy.rs` fails if a fixture holds a VIN other than the
  fake one, names the vehicle or date, or has anything else `deidentify` would replace.

Not implemented: anything OBD-level (modes, PIDs, DTCs, VIN, multi-frame handling).
`tests/capture.rs` runs captures against a simulated car that answers from the fixtures;
`tests/replay.rs` still uses
the synthetic `synthetic_elm327_info.txt`.

**Direction (revised 2026-12-27).** The long-term goal is to log OBD data over months, to
study trends. The first version is plugged in for each drive; one that stays installed in
the car may follow. Section 5 has the overall plan and the order of the phases.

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

### Combined requests and a second vehicle

On 2026-12-28 three more recordings were made with capture format 4, which includes timings,
all with the engine running and without timeouts: a capture and a `raw` session on the first
vehicle (`tests/fixtures/combined_requests.txt`), and a capture on a second one with six
cylinders (`tests/fixtures/capture_second_vehicle_running.txt`, de-identified).

| Request to the engine ECU | Time to complete |
|---|---|
| One signal (`010C`) | 119 ms the first time, then 37 ms |
| Three signals (`010C0D04`) | 52 and 51 ms |
| Six signals (`010C0D040B1006`) | 60 and 47 ms |
| Unsupported (`NO DATA`) | 111 ms |

23. **One request can ask for six signals.** The reply is a single ISO-TP message with one
    `41`, then each PID followed by its data, so splitting it needs every PID's length.
    Six signals take about as long as one. Tried only on the first vehicle, while parked.
24. **A typical request takes about 47 ms** on both vehicles, so about 20 per second is
    the ceiling when sent one after another. Times cluster near multiples of 15 ms, which
    probably comes from the USB serial link. They were measured on a laptop, so the Pi may
    differ.
25. **Automatic protocol search takes 3.4 s.** The first `0100` after `ATSP0` showed
    `SEARCHING...` on both vehicles. That is within the 5 s timeout, but without much
    room.
26. **Freeze-frame data works on the first vehicle.** `020200` returned `42 02 00 03 04`,
    so a frame is stored for P0304. The mask from `020000` (`7E 3F 80 03`) lists PIDs `02`
    to `07`, `0B` to `11` and `1F`, which include load, coolant temperature, fuel trims
    and RPM.
27. **The second vehicle behaves the same way at this level:** 7E8 and 7E9 answer in
    varying order, `7E0` can be queried alone, and only 7E8 answers mode 06. It had no
    codes, and no misfires on cylinders 1 to 4.
28. **What is supported differs per vehicle, and the masks say how.** `06A0` returned `FE`
    on the second vehicle: MIDs `A1` to `A7`, general misfire data and cylinders 1 to 6.
    `capture` stopped at `A5` then, so cylinders 5 and 6 weren't read. Its engine ECU doesn't
    list intake pressure (`0B`) either.
29. **A calibration ID reply can hold several IDs.** The second vehicle's engine ECU sent
    two (`49 04 02`, then 16 bytes each) in six frames, interleaved with 7E9's reply.
30. **The first vehicle's misfire is still confined to cylinder 4:** 190 in this driving
    cycle and an average of 860, against 0 to 2 for the other cylinders.

### Adaptive capture on both vehicles

Format 5 ran on the first vehicle (key off, key on, running) and the second (key on,
running; the key-off run was cancelled). No command timed out. Every mask had a usable
answer the first time in the running and key-on runs listed here, and everything listed was
requested. One more key-on run on the second vehicle is not used: its ECUs went silent
partway, probably because the ignition was not fully on. De-identified fixtures, in
`tests/fixtures/`:

- `capture_second_vehicle_everything.txt`: engine running, no codes.
- `capture_first_vehicle_freeze_frame.txt`: key on, with P0304 and its freeze frame.
- `capture_first_vehicle_key_off.txt`: only 7E9 awake.

31. **Combined requests work on both vehicles**, parked. Every reply held all requested
    signals, in the order asked, with nothing left over. Values match the single replies,
    apart from readings that change from moment to moment. On the second vehicle six signals
    took about 44 ms, against 47 ms for one; on the first, about 60 ms.
32. **The length of a signal can differ from what a table says.** The first vehicle sends
    one byte for `55` and `56`, where two were assumed. With the lengths from its own single
    replies, every combined reply splits cleanly.
33. **The second vehicle has no misfires on cylinders 5 and 6**, and all 10-cycle averages
    are 0. Cylinder 2 counted 2 shortly after a cold start and no more in the next 13
    minutes.
34. **The first vehicle's freeze frame is saved.** All 35 items were answered, the same in
    each run. P0304 is also a permanent code (`0A`). It was no longer pending in the last
    key-on run, although cylinder 4 had counted 68 misfires in that driving cycle, so "not
    pending" doesn't mean "not misfiring".
35. **Without a freeze frame, asking for its data is wasted time.** `020200` returned code
    `00 00` from both ECUs of the second vehicle, and the 40 other items `NO DATA`, at
    111 ms each.
36. **With the key off, no ECU of the second vehicle answers.** The adapter reports
    `UNABLE TO CONNECT` and searches again for 3.4 s on every request. On the first vehicle
    7E9 answers and offers 17 live signals. Whether it is powered in that key position or
    only stays awake for a while after use is unknown.
37. **ECUs can say what they are.** `090A` gives a name: 7E9 is `TCM` (transmission) on both
    vehicles, which confirms finding 12, and 7E8 is `ECM` on the second.
38. **`ATRV` can be wrong.** It returned `0.0V` in two runs on the first vehicle, while the
    engine ECU reported 11.6 V and 14.1 V (`0142`). Later runs were normal. The cause is
    unknown.

### First polling on a real car

On 2026-12-29 `examples/poll.rs` ran on the first vehicle, parked: one cranking check and
three runs of polling sessions.

39. **The adapter rode through cranking.** Asked for its voltage about every 16 ms, it went
    down to 7.1 V without restarting, timing out or reading `0.0V`. Whether echo comes back
    on after a restart is therefore still unknown.
40. **Polling holds up while parked.** In a run of 10 minutes: 1548 samples, about 2.7 per
    second as scheduled, and no rejected replies, timeouts, late replies or split requests.
    The time per sample was 51 ms at the median and 111 ms at most. Setup took 15.7 s,
    close to the calculated 15 s. Revving did not disturb it.
41. **A session can outlast an engine restart.** After two short stops with the ignition
    off, of a few seconds and about 12 s, replies resumed after 3 and 5 `NO DATA`, within
    the same session. The run-time counter (`011F`) started over after each restart. One
    session is therefore not necessarily one engine run.
42. **A new session recovers from a longer stop.** With the ignition off for about 80 s, the
    session ended 32 s after its first `NO DATA`, at the 10th failure. New sessions failed
    until the ignition was on again, then one set up in 15.6 s. For about 45 s after the
    ignition went off only 7E9 answered, then nothing did (`UNABLE TO CONNECT`). The key
    was taken out during this stop.
43. **Turning the ignition on once did not wake 7E8.** After sessions with the key off, in
    which only 7E9 answered, turning to on brought no connection until the key was taken
    out and put back. This was seen once, as the driver reported it; the transcript doesn't
    show key positions. A restart within seconds, with the key left in, worked.

The cylinder 4 misfire is still there: about 300 counts in the driving cycle of the
10-minute run.

### First run on the Raspberry Pi

On 2026-12-31 the package was installed on the Pi and the logger ran on the first vehicle,
parked with the engine running. It wrote three logs, about 7 minutes in all.

44. **The logger works on the Pi.** 1265 samples, and no rejected replies, timeouts, late
    replies or split requests. The time per sample was 50 ms at the median and 68 ms at
    most. The fast signals came every 1.0 s, never more than 1.04 s apart.
45. **It starts by itself and is soon ready.** After both boots the program started about 30 s
    after the kernel. Regular polling began about 14 s later, so a drive's first 45 s or so
    have no regular samples.
46. **The clock is wrong until the network sets it.** It was about 8 minutes behind after one
    boot and 5 after the next, and was set about 24 s into each run. The logs recorded both
    changes. The third file's name has an earlier time than the second's, but the file numbers
    kept them in order.
47. **A log survived a power cut, and logging resumed by itself.** The power was cut while the
    second log was being written. All its lines are complete, though how much was lost at the
    end is unknown. When the car was started again, the Pi booted and began the third log
    without anyone touching it. This was tried once.

The cylinder 4 misfire count rose from 78 to 591 over the first two logs, while the engine
warmed up at idle.

## 4. Phase 1: `capture` subcommand

**Status: implemented** (`src/capture.rs`, `evoke-obd capture`), with the amendments
noted inline below. Formats 1 to 5 ran on real vehicles (section 3); format 5 was the first
to adapt to the vehicle. Format 6 adds two shortcuts (steps 1 and 4 below), so far only
tested against a simulated car.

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

**Command sequence** (since format 5; never includes mode `04`):

1. Setup and identity: `init()`, `ATI`, `STI`, `ATRV`, then `ATH1`, `ATSP0`, `0100`, `ATDP`.
   If the adapter can't connect to any ECU, `0100` is sent once more, and if that fails too
   the capture ends there (finding 36). That is a complete capture, not a partial one.
2. The support masks of modes 01, 02, 06 and 09, following each chain (finding 28).
3. Trouble codes: `03`, `07` and `0A` (permanent codes).
4. Everything any ECU lists, one request each: live data, freeze-frame data, monitor
   results including every cylinder, and vehicle information. A few basics, such as RPM,
   coolant temperature and the VIN, are requested even if they aren't listed. Freeze-frame
   data is skipped if every ECU that offers it says that no frame is stored (finding 35). If
   an answer is missing or unclear, it is requested anyway.
5. **Targeted ECU section:** `ATSH 7E0`, `ATCRA 7E8`, then `0902`, `0101`, `03`, then the
   engine ECU's live data again with six signals per request, to show whether the car
   supports that. Then `ATAR` to clear the receive filter and `ATSH 7DF` to restore
   functional addressing (adapter state persists across sessions, see finding 5).

A mask without a usable answer is requested once more. If that fails too, the summary says
so, and the capture carries on with the next range. Requests to the car are built by a type
that can only express reads (`ReadRequest`), so mode `04` can't be sent.

Formats 1 to 4 used a fixed list, and format 5 lacks the shortcuts, so those recordings can't
all be replayed through `capture` any more. They still work with `raw --replay` and as test data.

A command that times out is recorded as a `!` line holding the partial response
(capture format 2; format 1 only wrote a `# timeout:` comment, so its timeouts can't be
replayed). The capture warns and continues, and replaying the transcript reproduces the
timeout. Since format 4, a reply that arrives late is added as a `~` line, commands sent to
recover are recorded like any other, and each reply has a comment with its timing.
`init()` failing, an I/O error or an adapter that stays silent after a timeout ends the
run as `-partial`; if that happens in
the targeted section, `ATAR` and `ATSH 7DF` are still attempted first.

Ctrl-C is not handled: an interrupted run leaves its `.tmp-*` file, and the next
`capture` lists any such leftovers when it starts.

The capture does its own `ATH1` step after `init()`, so the existing `init()` and its
tests are unchanged.

**Out of scope for phase 1:** online vehicle lookup, `capture.cfg`, VIN redaction or
promotion into `tests/fixtures/`, and inferring the scenario from the data.

### De-identifying a transcript

**Status: implemented** (`src/deidentify.rs`). `evoke-obd deidentify <file> [-o <new file>]`
writes a cleaned copy and never changes the original. Clean every recording this way before
committing it.

- The VIN and calibration IDs become fake values. Other vehicle information, replies to
  manufacturer-specific requests and unfamiliar adapter text are overwritten with zeros.
- Make, model, year, date and any comment the tool doesn't recognize are removed.
- Lengths, layout and timings are kept, so the copy still replays.
- **If part of a reply can't be read, nothing is written** and the line numbers are listed.
  That includes incomplete replies, commands it doesn't know (they can hold data too), bus
  monitoring and non-CAN cars.
- Without `-o`, the copy is named `deidentified.txt`, because `capture` puts the vehicle and
  date in its file names.
- `capture` requests every kind of vehicle information. Kinds the tool doesn't know are
  zeroed until someone decides that they are harmless.
- The odometer (`01A6`) is zeroed, since a reading is close to unique. `capture` never
  combines it with other signals, so that it can be found.

## 5. Plan: long-term telemetry

| Phase | Outcome | Status |
|---|---|---|
| 1. Capture | Labelled snapshots (section 4) | Done |
| 2a. Plug-in logger: first drives | Plug in a Raspberry Pi for a drive and it logs timed raw replies (section 6) | In progress |
| 2b. Plug-in logger: refinements | Freeze detection, tuned polling (section 6) | |
| 3. Permanent install | The Pi and adapter stay in the car (section 7) | Optional |
| 4. Decoding and trends | OBD layer, then analysis of logged drives (section 8) | |
| 5. Hold-up power | Rides through cranking, shuts down cleanly (section 9) | |
| 6. Upload and home server | Automatic transfer and storage (section 9) | Needs a server |

Phase 4 can overlap with phase 2 and doesn't depend on phase 3. Phase 5 mainly matters for a
permanent install.

**Why logging comes before decoding.** Raw replies stored with their request and timing
can be decoded later, and decoded again if a decoder turns out to be wrong. The current
vehicle is due for an engine replacement on an unknown date, and data from the present
engine can't be collected afterwards, so basic logging should start as soon as possible.
The cost is no readable output at first, and the signals to log have to be chosen up
front.

**Principles.**
- The car comes first. The logger sends only read requests from a fixed allowlist, never
  mode `04`, one at a time and at a modest rate, and backs off on errors.
- Power can be lost at any moment, including mid-write. Clean shutdown is a bonus, never
  a requirement.
- Vehicle-agnostic within reason: ask the car what it supports instead of assuming it, and
  keep anything specific to one vehicle out of the code. The cars at hand come first, and
  others are added as real captures show what they need.
- No phone, permanent connectivity or third-party cloud is needed.

**Structure.** Three parts in this repository, as separate crates of one Cargo workspace:

| Part | Owns |
|---|---|
| OBD library | The adapter, recovery, timed polling, checking replies, and later the decoders. It hands back samples and errors |
| `evoke-obd` CLI | `ports`, `info`, `raw` and `capture` |
| `evoke-obd-logger` | Which signals to poll and how often, log files, boot IDs, wall-clock time, the status light and running under systemd |

- The library knows nothing about log files, drives or the Pi. The logger never builds an
  adapter command: it asks for signals, and the library offers only read requests, which
  keeps the "never clear codes" rule in one place.
- The adapter handles one request at a time and keeps its settings between requests, so a
  single process owns the port.
- The library and CLI still share one crate, with the logger as a second one. Splitting them
  can wait until something needs it. Separate repositories would only make sense if others start using the library or
  the two need separate releases.
- On the Pi the logger is one Rust binary run by systemd. Elixir there (supervising the
  binary through a Port, or under Nerves) was considered and dropped: it adds parts without
  solving a current problem. A NIF was rejected because a native crash can take down the
  whole VM. Elixir remains an option for the home server.

## 6. Phase 2: plug-in logger

The Pi and adapter are connected for a drive and removed after parking. Compared with a
permanent install, this avoids battery drain and heat while parked, and voltage dips during
cranking. The cost is missed cold starts, some unlogged drives and wear on the OBD
connector (a short extension cable can take the wear). Logging the same regular route is
more useful for trends than logging occasional random ones.

**Routine.** Only while parked, with cables clear of the pedals:
1. Start the engine, plug in the adapter, then power the Pi.
2. Wait for the status light before driving off.
3. After parking, unplug the Pi, then the adapter.

Unplugging is still an abrupt power cut, so crash-safe writes are required from the start.

### Phase 2a: first drives

1. Late replies after a timeout. **Implemented** (`src/adapter/sync.rs`), tested against a
   simulated adapter. Normal use works on the car, but no timeout has happened there yet,
   so the recovery itself is untested on hardware. Replies don't say which command they
   answer, so a late one could be recorded against the next command. After a timeout, the
   adapter layer waits briefly for the old reply. If none comes, it interrupts the adapter
   and sends a harmless probe (`ATI`, `ATRV` or `ATDPN`) whose answer can't be confused
   with an old one. If that fails too, the next command isn't sent and the caller gets an
   error; it can try again, call `init()` or reopen the port. The adapter is never reset
   silently, since that would lose the headers and filters.
   **Rule: a gap is better than a doubtful reading.** A late reply is kept as evidence, with
   its latency, but is never a reading.
2. Support check, in the library. **Implemented** (`src/support.rs`): read the masks per
   ECU for modes 01, 02, 06 and 09, following the chain (findings 14, 20 and 28). `capture`
   uses it, and the logger will.
   Requests built from the masks are of a type that can only express reads, so mode `04`
   can't be produced.
3. Polling session, in the library. **Implemented** (`src/poll.rs`), tested against a
   simulated car that answers from the fixtures, and tried on a real one while parked
   (findings 40 to 43), also on the Pi (finding 44), but not yet while driving.
   - Headers on, engine ECU only (`ATSH 7E0`, `ATCRA 7E8`; finding 10). Addressing is
     restored on exit, also after an error.
   - It reads the VIN first and reports it, so that every log can say which car it is from.
     Without one, polling goes on.
   - Then it reads the masks and each live signal alone, to learn its length
     (finding 32). Those replies are reported like all others, so that combined ones can be
     split later. This takes about 16 s on the first vehicle, including the protocol search
     (finding 40), so a drive that starts right away has no samples at first.
   - Then up to six signals per request (finding 23), at the intervals below. A combined
     request that fails twice without ever having worked is split into single ones.
   - The freeze frame is read once, in the gaps of the schedule.
   - A reply counts as a sample only if every line is from 7E8, the message is complete and
     it holds exactly what was asked for. Anything else is reported as an error, with the
     raw reply.
   - The configured rate is never exceeded, and can't be set above 5 per second. If the
     schedule needs more than 80% of it, all intervals are stretched by the same factor. The
     pause doubles with each failure, up to 5 s, and halves with each good reply.
   - After 10 failures in a row, or a voltage reset of the adapter (also one reported late,
     or noticed because echo is on again), the session ends with an error. The logger should
     then start a new one, which sets up the adapter again.
   - A signal that is listed but couldn't be read at the start is requested alone, with the
     codes, for the rest of the session.
   - The odometer is read only once, at the start.
4. Storage in `evoke-obd-logger`, as described under "Log files" below. **Implemented**
   (`evoke-obd-logger/src/log.rs`), with the program around it, tested against a simulated
   car and tried on the Pi with a real one while parked (findings 44 to 47).
   - When a session ends, it waits, opens the port again and starts a new one. The wait
     doubles from 2 s to 10 s, and starts over once a session got as far as polling.
   - Files are written on a separate thread, so that a slow SD card can't delay polling. If
     writing fails, or falls 1000 records behind, the program exits with an error.
   - Asked to stop (SIGTERM or Ctrl-C), it ends the session, which can take until its setup
     is done, and forces the log to the card.

   One session can span an engine restart (finding 41), so engine
   runs have to be told apart from the data, e.g. by the run-time counter.
5. Raspberry Pi 3B on 64-bit Raspberry Pi OS Lite, with the adapter on USB. Installed from
   the package that CI builds, since compiling on a Pi 3B is slow (`docs/raspberry-pi.md`).
   CI tries the package on an ARM machine, and it works on the Pi (finding 44).
6. Automatic start and status light, both below. **Implemented**, but the light has not been
   tried on the Pi yet.
7. First drives. Until the clock module is fitted, note each drive's date and start time by
   hand, or let the Pi join a phone hotspot during the drive so that it sets its own time.
8. Clock module, when it arrives; nothing waits for it, and the logger needs no change. The
   Pi 3B has no battery-backed clock and boots offline in the car, and trends need dates.
   Prefer a DS3231 board made for a non-rechargeable coin cell; it draws nothing from the car
   while parked.

There are no laptop drives: a laptop is for development and, at most, short tests while
parked.

**Log files.** Line-delimited JSON (LDJSON), one file per run.
- One record per line. `evoke-obd-logger/src/record.rs` defines them.
- The first line is a header: VIN, tool and format version, adapter, boot ID, start time and
  settings. If the VIN couldn't be read, the header says so and the car is logged anyway.
- **A file never holds two VINs.** Another VIN starts a new file. So does a session in which
  the VIN couldn't be read, once it has a sample, if the current file has a VIN: it may be
  another car. If it was the same one after all, its drive is spread over several files.
- Every line has the monotonic time since the run started, the wall-clock time and the number
  of its polling session. Signal lengths are learned per session, so splitting combined
  replies needs that number.
- A sample holds the request, the raw reply, and the monotonic times when the request was
  sent, the first data arrived and the reply was complete. Failures, late replies and jumps
  of the wall clock have records of their own.
- Files are named by number, UTC time and the start of the boot ID, such as
  `000042_20261229T183005Z_3f9a1c.ldjson`. The VIN stays out of the name.
- The number keeps files in order when the Pi's time is wrong. The last one is kept in a file
  called `counter` in the log folder, so logs can be deleted once copied. If it is lost, the
  highest number among the logs is used.
- The header says whether the Pi has a working hardware clock and whether its time was set
  from the network, with both times of that check, since the clock can be set between a
  record and the check. If neither, don't trust the dates, unless a clock change follows:
  that corrects the whole run.
- Logs identify the car. `deidentify` only handles transcripts, so don't share them.
- Append whole lines and force them to the card (`fsync`) every few seconds. Linux can
  otherwise hold writes in memory for a while, so a power cut would lose more than the
  last line.
- Start a new file each run and never reopen an old one, so a damaged file affects only one
  run. Create it when the first sample arrives, so that booting indoors leaves no empty
  files. The latest 200 records from before that are kept in memory and written then. There is no `.part` naming, because almost every run ends with a power cut and
  would never be renamed.
- A broken last line is expected: readers skip it and nothing repairs it. A broken line
  anywhere else is reported, since it could mean card damage.
- Logs live in a git-ignored folder.

SQLite on the Pi was considered. It also survives power cuts, but the logger only appends,
and separate files that never change are easier to copy, upload and recover. SQLite remains
a good place to import logs for analysis (section 8).

**Settings.** The port and baud rate are environment variables, which systemd reads from
`/etc/evoke-obd/logger.env`. Without a valid port the logger stops with a clear message, but
a misspelled name goes unnoticed. That is enough while the port is all that has to be set.

Once the rate and intervals need tuning, one TOML file, e.g. `/etc/evoke-obd/logger.toml`,
with those, the port and the log folder:
- Priority: command-line flag, environment variable, file, default. Unknown keys and invalid
  values stop startup with a clear message.
- It can lower the maximum rate but not raise it above 5 per second, and can't add commands.
- Each log starts with the settings in effect.
- What the car supports and signal lengths are learned at every start, never saved: they can
  change with the car or its engine.
- A `setup` command finds the adapter, confirms it with `ATI`,
  and writes the file in one step (write a new file, then swap it in). It opens only USB
  ports that look like an adapter. A `check-config` command checks edits made by hand.

**Making sure it runs.**
- **systemd** starts the logger at boot and restarts it whenever it exits, with the start
  limit turned off so it never gives up. It must not depend on the network, because the Pi
  boots offline in the car.
- **The logger** waits and retries, rather than exiting, when the adapter is missing or the
  engine ECU doesn't answer. It opens the adapter by its fixed `/dev/serial/by-id/` path,
  since `/dev/ttyUSB0` can change.
- **The status light** (`evoke-obd-logger/src/light.rs`) shows whether data is being saved.
  The thread that writes the log blinks it, and only after samples have been forced to the
  card, so neither a crash nor logged errors can leave it looking healthy:

| Light | Meaning |
|---|---|
| One blink every few seconds | Saving data |
| Quick double blink | Running, but waiting for the adapter or car |
| Neither pattern | Something is wrong |

It is the Pi's green activity LED. If that is hard to see in the car, a setting switches to an
LED on the GPIO pins (`docs/raspberry-pi.md`).

### Phase 2b: refinements

- systemd watchdog, so that a logger that freezes without exiting is restarted too.
- Tune the intervals below using the timings measured in 2a.
- Latency-based throttling: slow down when a request type stays well above its own usual
  latency, then recover gradually to the maximum rate. Set the thresholds from logged
  drives. Latency also includes the adapter, USB and the Pi, so it is a hint of strain on
  the ECU, not a measurement, and low latency never justifies going faster.

### Getting data off

Bring the Pi indoors, let it join the home network and copy over SSH. It must therefore
boot normally with no adapter attached. Delete nothing from the Pi until the copy has been
checked.

### Tests

- Extend replay with a simulated adapter that can delay, disconnect and go silent.
- On the bench: boot with no adapter and look for the double blink, kill the logger and see
  it restart, and cut the Pi's power repeatedly mid-write.

### Proposed signals

**Priority: engine health first, fuel economy second.** For health, the most useful trends
are fuel trims, misfires per cylinder, and airflow and intake pressure at warm idle, then
coolant temperature and charging voltage. Fuel economy has to be estimated from airflow and
mixture, because the engine ECU doesn't list the fuel rate PID (`5E`).

The logger records every live signal the engine ECU supports, about 40 on the first vehicle.
Combined requests make this cheap. The intervals are starting points:

| Interval | Signals | Requests per second |
|---|---|---|
| About 1 s | RPM `0C`, load `04`, speed `0D`, intake pressure `0B`, airflow `10`, throttle `11` | 1 |
| About 5 s | Every other supported mode 01 signal, six per request | About 1.2 |
| About 10 s | Misfire counts for each supported cylinder (`06A2` onward) | 0.4 |
| About 1 min | Stored codes `03`, pending codes `07` | Under 0.1 |
| Once per session | VIN, support masks, freeze-frame data (mode `02`) | |

That is under 3 requests per second. The maximum stays at 5, well below what the adapter and
ECU can sustain (finding 24). Signals a vehicle doesn't support are skipped.

- A timeout on a combined request loses all its signals at once. That is an acceptable gap.
- Distance since codes were cleared (`0131`) lets trends be plotted by distance as well as
  date. It restarts whenever codes are cleared.
- Fuel trims only mean much when the fuel system status (`0103`) shows closed loop, that
  is, when the engine is correcting its mixture from the oxygen sensor.
- Codes are checked every minute so that one appearing mid-drive isn't missed until the
  next drive.
- Freeze-frame data is logged raw now, because the current engine's may be gone by phase 4.

## 7. Phase 3: permanent install (optional)

Only worth doing if plugging in for each drive becomes a nuisance. The Pi would be powered
from a socket that switches off with the ignition, and the adapter would stay connected.

- Check the adapter's sleep current first. The OBD port usually stays live with the
  ignition off, and the resting battery voltage already looks low (finding 19).
- Recover without help from anything a person would otherwise fix by replugging.
- Protect the SD card: read-only system partition if practical, with the log on its own
  partition.
- Check heat ratings for the Pi, SD card and clock battery, and keep them out of the sun.
- Get data off without removing the Pi: a Wi-Fi hotspot or an automatic copy to a USB stick.
- Known limits: the start of each drive is missed while the Pi boots, and cranking may
  briefly cut its power.

## 8. Phase 4: decoding and trends

Build the OBD layer against the real transcripts, in this order:

1. Response framing: check the `41 <pid>` echo, handle `NO DATA`, return a list of per-ECU
   responses (using headers to attribute them; order is not stable, finding 13). Include
   ISO-TP multi-frame reassembly keyed by CAN ID and cut to the first-frame length
   (finding 15); steps 4, 5 and 7 need it.
2. Supported-PID discovery: moved to phase 2a.
3. Decoders for the logged signals (section 6), splitting combined replies by each PID's
   length, as seen in that car's single replies (findings 23 and 32). When several ECUs answer a PID, prefer the engine ECU (finding
   17).
4. Mode 03/07 DTC parsing into `P`/`C`/`B`/`U` codes, including the CAN count byte
   (finding 16), plus the count and MIL bit from `0101`. Three or more codes make a
   multi-frame reply. Report which ECUs answered so that a partial responder set is
   visible. If 7E8 is missing, query 7E0 directly and report "engine ECU not responding"
   rather than "no codes" (finding 11).
5. Mode 06 misfire counts per cylinder (MIDs `A2` onward, TIDs `0B` and `0C`; findings 20
   to 22). General mode 06 decoding is left for later: it needs the full unit and scaling
   table, and many test IDs are manufacturer-specific.
6. Freeze-frame data (mode 02), from the raw replies logged since phase 2a: the conditions
   stored when a code was set.
7. Mode 09 VIN and calibration IDs.
8. Base the OBD tests on `capture_key_on_engine_off.txt` (format 1, no mode 06) and
   `capture_engine_running.txt`, plus a de-identified key-off capture, and retire
   `synthetic_elm327_info.txt` from `tests/replay.rs`.

Then import the log files into SQLite, decode them and look for trends, on a laptop at
first. Decoded values are derived from the raw replies and can always be rebuilt.

- Compare like with like: fuel trims at warm idle, time to warm up, voltage while running.
  This matters more than drive summaries, because it removes most of the effect of how the
  car was driven. Allow for air temperature. Warm-up data will be patchy, since most cold
  starts are missed.
- Data from the current engine includes its misfire, which can skew other readings such as
  fuel trims. The baseline for a healthy engine is the replacement's first few weeks.
- Record maintenance as dated events. In particular, treat the engine replacement as a
  break, so that trends don't run straight across it.

## 9. Phases 5 and 6: hold-up power, upload and home server

**Hold-up power.** A battery or supercapacitor board that carries the Pi through cranking
and keeps it up briefly after the ignition goes off. It should signal the loss of input
power so the logger can finish and shut down. Heat in a parked car matters: supercapacitors
usually tolerate it better than lithium cells, but may not last long enough for an upload.
It does not remove the boot delay at the start of a drive.

**Upload and home server.** A log file from an earlier run never changes, so a file is the
unit to upload. Uploads must be resumable and safe to repeat without creating duplicates,
and nothing is deleted from the Pi until the server confirms receipt. Wi-Fi where the car
is parked is unreliable, so uploads must cope with short, broken connections. Hold-up
power would widen the window after a drive. The server's design is open until one exists.

## 10. Possible future work

- `capture.cfg` (TOML): default make/model, default answer for the vehicle lookup.
- Opt-in online vehicle lookup (e.g. NHTSA vPIC) from the VIN. Opt-in because it sends the
  VIN to a third party; if declined, fall through to the make/model/year prompts.
- Scenario sanity checks: compare the declared ignition state against the data and warn
  on a mismatch, noting that the declared value stays authoritative. Voltage is the most
  reliable signal so far; responder set may help per vehicle; RPM does not (finding 18).
  Prefer the engine ECU's voltage (`0142`), since `ATRV` can be wrong (finding 38).
- Let someone choose what a capture collects, instead of everything the car supports.
- Live data view, DTC clear (with an explicit confirmation, since it also resets readiness
  monitors), and manufacturer-specific STN features.
- Support for adapters other than STN2232 and for non-CAN protocols (ISO 9141, KWP),
  driven by more real captures.

## 11. Open questions

- Whether a permanent install is worth it once plugging in for each drive has been tried.
- How combined requests and request times hold up while driving and on other
  cars.
- Whether polling holds up while driving. Parked it does (findings 40 to 42 and 44).
- Whether echo is on again after a real `LV RESET`. The poller relies on it to notice a
  restart whose message was never read. If it isn't, the session ends only after 10 failed
  requests. `examples/poll.rs` can show it, but the adapter didn't restart while cranking
  (finding 39).
- Whether the first vehicle's 7E8 reliably answers when the ignition is turned on after a
  long stop with the key left in (finding 43).
- How often the ECU updates its mode 06 misfire counts, which limits how closely misfires
  can be tied to driving conditions.
- ~~Whether ECU roles (engine vs. transmission) can be identified from CAN IDs and PID
  masks alone, or only guessed.~~ Partly answered (finding 12): a targeted `7E0` query
  confirms the engine ECU, and `090A` names an ECU that supports it (finding 37).
- How consistently other cars order responders and which ECUs wake with the key off. On
  the first vehicle, order varies per request and only 7E9 answers with the key off. On the
  second, order also varies and none answers (finding 36).
- Why `ATRV` sometimes reads `0.0V` (finding 38).
- Whether `ATSH 7E0` / `ATCRA 7E8` behave the same on non-STN adapters.

## 12. Next capture session

Captures are done in bulk, so collect what is needed here and remove what is done.

- **First vehicle, key off, after standing for several hours** and before turning the key any
  further: does 7E9 still answer (finding 36)?
- **Second vehicle, running and fully warm**, after a drive. The latest one was at 59 °C.
- **Second vehicle, key off**, in format 6: does the capture end early on a real car?
- **Every run:** compare `ATRV` with `0142`. If `ATRV` reads `0.0V`, replug the adapter and
  run again.

Done: the first vehicle's freeze frame, before its codes are cleared or its engine replaced.
