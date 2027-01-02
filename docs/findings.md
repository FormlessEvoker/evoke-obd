# Findings

What recordings from real cars and the first runs on the Raspberry Pi showed. Other documents and
some test recordings refer to findings by number, so add new ones at the end and never renumber
them.

Two cars have been used, both with an STN2232 adapter. The first has four cylinders and a
misfire on cylinder 4 (code P0304). The second has six and no trouble codes. `7E8` is the engine
computer and `7E9` the transmission's.

## First recordings

The captures use a generic vehicle profile, with adapter `STN2232 v5.12.4`
reporting `ELM327 v1.4b` for `ATI`, protocol
`ISO 15765-4 (CAN 11/500)`. Three sessions were recorded: key in/off, key on/engine off,
engine running. Fixtures are in `tests/fixtures/{key_in_engine_off,key_on_engine_off,engine_running}.txt`;
vehicle and calibration identifiers are synthetic.

The key in/off and engine running fixtures were originally saved under each other's names.
This was spotted by comparing with the later `capture` runs and corrected on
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

## First `capture` runs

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

Findings:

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
    897 RPM warm in the first recordings.

## Later runs, with mode 06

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

## Combined requests and a second vehicle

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

## Adaptive capture on both vehicles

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

## First polling on a real car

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

## First run on the Raspberry Pi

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

## First drives, and decoding the logs

On 2027-01-01 the logger, version 0.2.0, made three logs in the second vehicle: two drives of about
3.4 km and about a minute of another. These and the three earlier logs were then decoded.

48. **Polling holds up while driving.** In 45 minutes, at up to 69 km/h: 8260 samples, and no
    rejected replies, timeouts, late replies or split requests. The time per sample was 44 ms at
    the median and 55 ms at most. The fast signals were never more than 1.06 s apart.
49. **Every reply in the six logs can be decoded.** All 7410 combined replies split cleanly with the
    lengths from the same session's single ones, and no signal of either vehicle is left without a
    formula.
50. **The values agree with each other.** The distance worked out from the speed was 3.4 km on both
    drives, where the car's own counter (`0131`), in whole kilometers, rose by 4 and 3. `0165` said
    "in gear" in 170 of the 171 replies that came while the car was moving.
51. **The clock can be wrong by most of a day.** It was 19 h 46 min behind in one log and 1 h 9 min
    in another, where it was set only after 9 minutes. In the third it was never set, so the date
    of that log is unknown.
