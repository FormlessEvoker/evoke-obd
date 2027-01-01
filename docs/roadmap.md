# Roadmap

What is planned, and what is still unknown. For how the finished parts work, see
[Architecture](architecture.md). Numbered findings are in [Findings](findings.md).

| Step | Outcome | Status |
|---|---|---|
| Capture | Labelled recordings of everything a car offers | Done |
| Plug-in logger | A Raspberry Pi logs raw replies during a drive | Works while parked; first drives are next |
| Decoding and trends | Readable values and trouble codes, then analysis of logged drives | |
| Permanent install | The Pi and adapter stay in the car | Optional |
| Hold-up power | The Pi rides through cranking and shuts down cleanly | |
| Upload and home server | Logs are copied and stored automatically | Needs a server |

Decoding doesn't have to wait for the logger's refinements or a permanent install. Hold-up power
mainly matters for a permanent install.

**Why logging came before decoding.** Raw replies can be decoded later, and again if a decoder
turns out to be wrong. The first vehicle is due for an engine replacement on an unknown date, and
data from its present engine can't be collected afterwards.

## Next: first drives

- Log real drives, as described in the [Raspberry Pi guide](raspberry-pi.md#on-a-drive). The
  same regular route is more useful for trends than occasional random ones. Laptops are for
  development and short tests while parked, not for drives.
- Try the status light on the Pi.
- On the bench: boot with no adapter and look for the double flash, kill the logger and see it
  restart, and cut the Pi's power repeatedly while it writes. So far a log has survived one
  power cut (finding 47).
- Add a clock module. The Pi 3B has no battery-backed clock and boots offline in the car, and
  trends need dates. The logger needs no change. Prefer a DS3231 board made for a
  non-rechargeable coin cell.

## Logger refinements

- **Watchdog:** have systemd also restart a logger that freezes without exiting.
- **Tuning:** adjust the polling intervals to the timings seen on drives.
- **Slowing down with the car:** poll less often when a request type stays well above its own
  usual response time, then recover gradually. Set the thresholds from logged drives. Response
  time includes the adapter, USB and the Pi, so it only hints at strain on the ECU, and a short
  one never justifies going faster.
- **A settings file**, once the rate and intervals need tuning, such as
  `/etc/evoke-obd/logger.toml`:
  - Priority: command-line flag, environment variable, file, default. Unknown keys and invalid
    values stop startup with a clear message.
  - It can lower the maximum rate but not raise it above 5 per second, and can't add commands.
  - What the car supports and signal lengths are still learned at every start, never saved: they
    can change with the car or its engine.
  - A `setup` command finds the adapter, confirms it with `ATI` and writes the file in one step.
    It opens only USB ports that look like an adapter. `check-config` checks edits made by hand.

## Decoding and trends

Build the decoding layer against the real recordings, in this order:

1. **Framing:** check the `41 <pid>` echo, handle `NO DATA`, and return a list of replies per
   ECU, attributed by header because the order varies (finding 13). Put multi-frame replies back
   together by CAN ID and cut them to the length in the first frame (finding 15).
2. **Live signals**, splitting combined replies by each signal's length, as seen in that car's
   single replies (findings 23 and 32). If several ECUs answer, prefer the engine ECU
   (finding 17).
3. **Trouble codes** from modes 03 and 07 as `P`/`C`/`B`/`U` codes, including the count byte
   (finding 16), plus the count and check engine light from `0101`. Three or more codes make a
   multi-frame reply. Say which ECUs answered. If 7E8 is missing, ask 7E0 directly and report
   "engine ECU not responding" rather than "no codes" (finding 11).
4. **Misfire counts** per cylinder from mode 06 (findings 20 to 22). Decoding all of mode 06 is
   left for later: it needs the full unit and scaling table, and many test IDs are specific to
   the manufacturer.
5. **Freeze frame** (mode 02): the conditions stored when a code was set.
6. **VIN and calibration IDs** (mode 09).

Base the tests on the de-identified captures, and retire `synthetic_elm327_info.txt`.

Then import the logs into SQLite, on a laptop at first, decode them and look for trends. Decoded
values can always be rebuilt from the raw replies.

- **Compare like with like:** fuel trims at warm idle, time to warm up, voltage while running.
  This removes most of the effect of how the car was driven. Allow for air temperature. Warm-up
  data will be patchy, since most cold starts are missed.
- **Fuel trims only mean much in closed loop**, when the engine corrects its mixture from the
  oxygen sensor. The fuel system status (`0103`) shows that.
- **Distance since codes were cleared** (`0131`) lets trends be plotted by distance as well as
  date. It restarts whenever codes are cleared.
- **Fuel economy has to be estimated** from airflow and mixture, because the engine ECU doesn't
  list the fuel rate (`5E`).
- **One session can span several engine runs** (finding 41). Tell them apart by the run-time
  counter (`011F`).
- **The misfire can skew other readings**, such as fuel trims. The baseline for a healthy engine
  is the replacement's first few weeks.
- **Record maintenance as dated events.** In particular, treat the engine replacement as a break,
  so that trends don't run straight across it.

## Permanent install (optional)

Only worth doing if plugging in for each drive becomes a nuisance. The Pi would be powered from a
socket that switches off with the ignition, and the adapter would stay connected.

- Check the adapter's sleep current first. The OBD port usually stays live with the ignition off,
  and the first vehicle's resting battery voltage already looks low (finding 19).
- Recover without help from anything a person would otherwise fix by replugging.
- Protect the SD card: a read-only system partition if practical, with the logs on their own.
- Check heat ratings for the Pi, SD card and clock battery, and keep them out of the sun.
- Get data off without removing the Pi: a Wi-Fi hotspot or an automatic copy to a USB stick.
- Known limits: the start of each drive is missed while the Pi boots, and cranking may briefly
  cut its power.

## Hold-up power

A battery or supercapacitor board that carries the Pi through cranking and keeps it up briefly
after the ignition goes off. It should signal the loss of input power so the logger can finish and
shut down. Supercapacitors usually tolerate heat in a parked car better than lithium cells, but may
not last long enough for an upload. It doesn't remove the boot delay at the start of a drive.

## Upload and home server

A log from an earlier run never changes, so a file is the unit to upload. Uploads must be
resumable and safe to repeat without creating duplicates, and nothing is deleted from the Pi until
the server confirms receipt. Wi-Fi where the car is parked is unreliable, so uploads must cope with
short, broken connections. The server's design is open until one exists.

## Possible future work

- A config file for `capture` with a default make and model.
- Looking up the vehicle online from its VIN, e.g. with NHTSA vPIC. Opt-in, because it sends the
  VIN to a third party.
- Comparing the declared ignition state with the data, and warning on a mismatch. Voltage is the
  most reliable sign so far, and RPM isn't one (finding 18). Prefer the engine ECU's voltage
  (`0142`), since `ATRV` can be wrong (finding 38).
- Letting someone choose what a capture collects.
- De-identifying the logger's files, not only recordings.
- A live data view, clearing codes (with an explicit confirmation, since it also resets readiness
  monitors), and manufacturer-specific STN features.
- Other adapters than STN2232 and non-CAN protocols (ISO 9141, KWP), driven by real captures.

## Open questions

- Do polling, combined requests and request times hold up while driving, and on other cars? Parked
  they do (findings 31, 40 to 42 and 44).
- Is echo on again after a real `LV RESET`? The poller relies on it to notice a restart whose
  message was never read. If it isn't, the session ends only after 10 failed requests.
  `examples/poll.rs` can show it, but the adapter didn't restart while cranking (finding 39).
- Does recovery after a timeout work on a real adapter? No timeout has happened in a car yet.
- Does the first vehicle's 7E8 reliably answer when the ignition is turned on after a long stop
  with the key left in (finding 43)?
- How often does the ECU update its misfire counts? That limits how closely misfires can be tied
  to driving conditions.
- How consistently do other cars order their replies, and which ECUs wake with the key off
  (findings 13 and 36)?
- Why does `ATRV` sometimes read `0.0V` (finding 38)?
- Do `ATSH 7E0` and `ATCRA 7E8` behave the same on non-STN adapters?
- Is a permanent install worth it, once plugging in for each drive has been tried?

## Next captures

Captures are done in bulk, so collect what is needed here and remove what is done.

- **First vehicle, key off, after standing for several hours** and before turning the key any
  further: does 7E9 still answer (finding 36)?
- **Second vehicle, running and fully warm**, after a drive. The latest one was at 59 °C.
- **Second vehicle, key off**, in capture format 6: does the capture end early on a real car?
- **Every run:** compare `ATRV` with `0142`. If `ATRV` reads `0.0V`, replug the adapter and run
  again.
