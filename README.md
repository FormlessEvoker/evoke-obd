# evoke-obd

[![CI](https://github.com/FormlessEvoker/evoke-obd/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/FormlessEvoker/evoke-obd/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/FormlessEvoker/evoke-obd)](https://github.com/FormlessEvoker/evoke-obd/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

Record what your car's engine computer reports, drive after drive, and keep the data yourself.

evoke-obd reads a car's OBD-II data through an ELM327/STN-compatible adapter. It comes as:

- **A logger for the Raspberry Pi** that records whole drives by itself.
- **A command-line tool** for checking an adapter, exploring what a car offers and recording it.
- **A report tool** that turns the logs into readable values, trouble codes and CSV files.

No phone, account or internet connection is needed in the car.

## Status

Early, but working. The tool has recorded data from two cars, and the logger has run on a
Raspberry Pi in both, including on short drives in one of them. Its status light hasn't been
tried on a drive yet.

Data is stored exactly as the car sent it, and decoded separately. Following trends over many
drives is a later step in the [roadmap](docs/roadmap.md).

## What you need

- A car that uses OBD-II over CAN.
- An adapter that shows up as a serial port. Only one with an STN2232 chip has been tested so
  far. Others that understand ELM327 commands may work.
- For the logger, a Raspberry Pi 3B or later with 64-bit Raspberry Pi OS (Trixie).

Connect the adapter while parked, and keep the cable clear of the pedals.

## Log drives with a Raspberry Pi

Download the package from the [latest release](https://github.com/FormlessEvoker/evoke-obd/releases/latest)
and follow the [Raspberry Pi guide](docs/raspberry-pi.md). It covers installing, checking that
it works, copying the logs and upgrading.

After that, the logger:

- starts with the Pi, waits for the adapter and the car, and carries on after interruptions
- records every live signal the engine computer supports, along with trouble codes and, where
  available, misfire counts per cylinder
- saves to the SD card every few seconds, so cutting the power costs little data
- shows on the Pi's green light whether data is being saved

## Read the logs

[Copy the logs](docs/raspberry-pi.md#copy-the-logs) to your computer, and install the report tool
with [Rust](https://rustup.rs) 1.89 or later and a C compiler, from a copy of this repository:

```sh
cargo install --locked --path evoke-obd-report
evoke-obd-report summary logs/*.ldjson   # codes, misfires and the range of every signal
evoke-obd-report export logs/*.ldjson    # a CSV file next to each log
evoke-obd-report import logs/*.ldjson --db cars.db   # all of them in one SQLite database
```

The CSV has a row per reply and a column per signal. A cell is empty if that reply didn't hold the
signal. Its times are in UTC, and the summary's are local.

To look at many logs together, import them into a database and open it with any SQLite tool. The view
`named_readings` is a good start, and [`schema.sql`](evoke-obd-report/src/schema.sql) explains the
tables. Importing a log again replaces it, so there are no duplicates. The database holds the car's
VIN, so take care when sharing it.

```sh
sqlite3 cars.db "SELECT log_number, avg(number) FROM named_readings
                 WHERE signal = 'coolant temperature' GROUP BY log_id"
```

Signals without a known formula are shown as raw bytes. The logs themselves are never changed.

## Use the command-line tool

The Raspberry Pi package includes the tool. On another computer, build it with
[Rust](https://rustup.rs) 1.88 or later:

```sh
git clone https://github.com/FormlessEvoker/evoke-obd.git
cd evoke-obd
cargo install --locked --path .
```

You can try it without a car, because it can replay recorded sessions:

```console
$ evoke-obd info --replay tests/fixtures/engine_running.txt
adapter:  ELM327 v1.4b
stn:      STN2232 v5.12.4
voltage:  14.2 V
protocol: AUTO, ISO 15765-4 (CAN 11/500)
```

With an adapter plugged in, find its port and use that:

```sh
evoke-obd ports
evoke-obd info --port /dev/ttyUSB0   # on macOS, a name like /dev/cu.usbserial-...
```

To avoid repeating `--port`, set `EVOKE_OBD_PORT`. On Linux, your user usually has to be in
the `dialout` group to open the port.

| Command | What it does |
|---|---|
| `ports` | Lists serial ports |
| `info` | Shows the adapter's identity, voltage and protocol |
| `capture` | Asks the car what it supports and records all of it in a text file |
| `deidentify` | Writes a copy of a recording without the VIN and other identifying data |
| `raw` | Lets you type commands to the adapter and car yourself |

`evoke-obd help <command>` lists the options.

## Is it safe for the car?

The logger and `capture` only read. They have no way to clear trouble codes or change
anything else in the car, and the logger sends at most five requests per second.

**`raw` is different:** it sends whatever you type, including commands that clear codes.

## Privacy

Logs and recordings contain your car's VIN. They stay on your device, but take care when
sharing them. To clean a recording made with `capture`:

```sh
evoke-obd deidentify captures/my-capture.txt
```

If any part of the file can't be checked, nothing is written. The logger's files can't be
cleaned this way yet, so don't share those. Summaries and CSV files don't have the VIN, but they do
show when the car was driven.

## More documentation

- [Raspberry Pi guide](docs/raspberry-pi.md): installing and running the logger
- [Architecture](docs/architecture.md): how it works inside, and the
  [sources](docs/architecture.md#sources) for decoding
- [Contributing](CONTRIBUTING.md): building, testing and releasing
- [Findings](docs/findings.md): what real cars taught us
- [Roadmap](docs/roadmap.md): what's next, and open questions

The project is also a Rust library, which isn't on crates.io yet. For its documentation, run
`cargo doc --open` in the repository.

## License

[MIT](LICENSE)
