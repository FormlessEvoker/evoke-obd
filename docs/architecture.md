# Architecture

How the parts of evoke-obd fit together, and the rules they follow. For the details of a
module, see the library's own documentation: `cargo doc --workspace --no-deps --open`. Numbered
findings are measurements from real cars, in [Findings](findings.md). What comes next is in the
[Roadmap](roadmap.md).

## The parts

The repository is one Cargo workspace with three crates:

| Part | Where | Job |
|---|---|---|
| Library | `src/lib.rs` | Talks to the adapter and car, and checks and decodes replies |
| `evoke-obd` | `src/main.rs` | Command-line tool, a thin layer over the library |
| `evoke-obd-logger` | `evoke-obd-logger/` | Keeps polling sessions going and writes the logs |
| `evoke-obd-report` | `evoke-obd-report/` | Reads the logs, and shows, exports or imports what they hold |

The library knows nothing about log files or the Raspberry Pi. The logger never builds a
request to the car: it runs the library's poller and stores what that reports.

Inside the library, each layer uses the ones below it:

```text
 capture      poll           record everything once / ask on a schedule
     │         │
     └─ support ┘            what the car offers, as read-only requests
          │
       adapter               ELM327 commands, timeouts, recovery
          │
      transport              bytes: a serial port, or a recording
```

Three modules sit beside these. `transcript` is the text format for recordings, which the
adapter layer writes and the replay transport reads. `deidentify` cleans such recordings. `decode`
turns replies into values, and never talks to the car. It checks them with the same code as `poll`,
in `message`.

## Terms

- **ECU:** one of the car's computers. The engine ECU answers with the CAN ID `7E8`.
- **Request:** a mode, usually followed by what to read. `010C` is mode `01` (live data),
  signal `0C` (engine speed).
- **Prompt:** the `>` that the adapter sends when it is done answering.
- **Session:** one stretch of polling, from setting up the adapter until something fails or
  the logger is stopped. One log can hold several.

## From a request to a line in the log

1. **Schedule.** `Poller::step` picks the request that is due next and waits until the rate
   limit allows it. (`src/poll.rs`)
2. **Send.** `Elm::exchange` writes the request and reads until the prompt, noting the time of
   sending, of the first data and of the prompt. (`src/adapter/mod.rs`)
3. **Check.** A reply counts as a sample only if every line came from the engine ECU, the
   message is complete, and it holds exactly what was asked for. (`src/poll.rs`)
4. **Report.** The poller hands an `Event` to its caller: a sample, a rejected reply, a timeout
   and so on, with the raw text.
5. **Queue.** The logger's `Writer` adds the current time and puts the event in a queue, so a
   slow SD card can't delay polling. (`evoke-obd-logger/src/writer.rs`)
6. **Write.** A second thread turns it into a line of JSON and appends it to the file. Every
   five seconds it forces the file to the card, and then flashes the light if that saved new
   samples. (`evoke-obd-logger/src/log.rs`, `light.rs`)

Before regular polling, a session reads the VIN, asks the engine ECU what it supports and
reads each live signal once to learn its length. This takes about 15 seconds. The lengths are
needed because later requests ask for up to six signals at once, and the combined reply can
only be split by knowing how long each one is (findings 23 and 32).

## What is polled

Engine health comes first and fuel economy second. The logger asks for everything live that the
engine ECU supports, about 40 signals on the first car tested:

| Every | What | Requests per second |
|---|---|---|
| 1 s | Engine speed, load, vehicle speed, intake pressure, airflow, throttle | 1 |
| 5 s | Every other live signal, six per request | About 1.2 |
| 10 s | Misfire counts, one request per cylinder | 0.4 with four cylinders |
| 1 min | Stored and pending trouble codes | Under 0.1 |
| Once per session | VIN, what is supported, odometer, freeze frame (conditions stored with a code) | |

That is under 3 requests per second. The limit of 5 can't be raised, and is well below the 20 or
so that the adapter and ECU can sustain (finding 24). If a car needs more than 80% of the limit,
all intervals are stretched by the same factor.

## What a capture does

`capture` records as much as it can once, as a labelled test recording. It sets up the adapter,
asks every ECU what it supports, reads the trouble codes, and then requests everything listed, one
item at a time. Finally it asks the engine ECU alone, with up to six signals per request, to show
whether the car supports that. If no ECU answers, it ends early.

The requests have changed between versions, so older recordings can't all be replayed through
`capture`. They still work with `raw --replay` and as test data.

## From a log to values

1. **Read.** `evoke-obd-report` goes through a log line by line. It decodes only samples, and counts
   everything that went wrong. (`evoke-obd-report/src/log.rs`)
2. **Correct the dates.** They are worked out from `t_ms` and what the clock said last, so times
   from before it was set are right too. If it never was, the report says so.
3. **Check and split.** The library checks each reply again. Signal lengths are learned from the
   single replies at the start of each session, as the poller did. (`src/decode/mod.rs`)
4. **Decode.** A table has the name, unit and formula of each signal. One that isn't in the table,
   or has an unexpected length, is passed on as raw bytes. So is one whose scale the car changes
   with signal `4F` or `50`, or may change, until those are read. (`src/decode/signals.rs`)
5. **Report.** As a summary, or as a CSV file with a row per reply. Values are never carried over
   to other rows, so those in one row were always read together. (`summary.rs`, `csv.rs`)
6. **Import.** Or into a SQLite database, for many logs together. A log is recognized by its header,
   not its file name, and replaced as a whole, so importing it again is safe and picks up fixes to
   the decoder. (`database.rs`, `schema.sql`)

To add a signal, check its formula against the sources below and add it to the table, with a worked
example in the test below it.

### Sources

The meaning of each signal is defined by SAE J1979, and since 2010 by its digital annex, J1979-DA.
It has to be bought, and hasn't been used here. The formulas in `src/decode/signals.rs` were checked
against these free sources instead, in January 2027:

- [OBDb, SAEJ1979](https://github.com/OBDb/SAEJ1979), by the OBDb contributors (CC BY-SA 4.0). The
  only source for the formulas of `9D` and the gear in `A4`, and for the fuel system states of
  bank 2.
- [OBD-II PIDs](https://en.wikipedia.org/wiki/OBD-II_PIDs), by Wikipedia contributors (CC BY-SA 4.0).

That `4F` and `50` change the scale of other signals, and of which ones, is from general knowledge
of the standard. The sources only say what the two hold.

Use these to check facts, such as a formula or what a code stands for, and write names and
descriptions in your own words. Don't copy their tables, text or code: this project is under the MIT
license, and theirs have other conditions.

## When something goes wrong

| Problem | What happens |
|---|---|
| A reply is damaged or not what was asked for | It is logged as rejected, and the next request waits longer |
| No reply in time | It is logged as a timeout. Before sending anything else, the adapter layer makes sure that a late reply can't be taken for the next one |
| 10 failures in a row, or the adapter restarted | The session ends |
| The session ended, or the adapter is missing | The logger waits 2 to 10 seconds, opens the port again and starts a new session |
| The log can't be written, or the queue is full | The logger exits with an error, and systemd starts it again |
| The logger is stuck, in polling or in writing | It stops signalling systemd, which kills it after 60 seconds and starts it again. This can't help if the adapter itself hangs, or the whole Pi |
| The power is cut | About the last five seconds are lost. The next start begins a new file |

## Design rules

- **Only read.** Everything the poller and `capture` ask the car is a `ReadRequest`, a type
  with no way to express clearing codes. Only the `raw` command bypasses it.
- **A gap is better than a doubtful reading.** Replies don't say which request they answer, so
  anything uncertain is kept as evidence but never as a sample.
- **Store raw, decode later.** Logs hold the replies as received, so a mistake in the
  decoder can't damage the data.
- **Power can go at any moment.** Files are only appended to and never reopened. At worst, the
  last line is incomplete.
- **Ask, don't assume.** What a car supports, and how long its signals are, is learned in each
  session.
- **Don't mix cars.** A log file never holds two different VINs.
- **The light can't lie.** It is worked by the thread that writes the log, and only signals
  "saving" once samples are on the card.

## Why it is built this way

- **Files of JSON lines, not SQLite.** SQLite also survives power cuts, but the logger only
  appends, and separate files that never change are easier to copy, upload and recover. SQLite
  suits analysis, so the report tool imports logs into it.
- **The database has no migrations.** Everything in it comes from the logs, so after a change to the
  tables they are imported again into a new file.
- **SQLite is the usual C library**, built by Cargo. Versions in Rust weren't ready in January 2027.
  Only the report tool uses it, so the Pi's package doesn't need a C compiler.
- **No "unfinished" file names.** Almost every run ends with a power cut, so nearly all files
  would keep such a name.
- **Files are numbered.** A Pi without a network often has the wrong time, so dates alone can't
  put them in order (finding 46).
- **A session without a VIN gets its own file** if the current file has one, since it may be
  another car.
- **One process owns the adapter**, which handles one request at a time and keeps its settings
  between requests.
- **No silent resets.** After a timeout the adapter isn't reset, because that would undo the
  settings that limit it to the engine ECU.
- **Only the engine ECU is polled.** Several ECUs answer the same request, with slightly different
  values and in varying order (findings 13 and 17).
- **The logger is one Rust program under systemd.** Supervising it from Elixir was considered, but
  adds parts without solving a current problem.
- **The library and command-line tool share a crate.** Splitting them can wait until something
  needs it.

## The log format

A log has one JSON object per line. The first is a header with the VIN, adapter, settings and
clock status. This is a sample, a reply to `010C`:

```json
{"t_ms":2000,"at":"2026-01-02T03:04:07.000Z","session":1,"type":"sample","request":"010C","reply":"7E8 04 41 0C 13 51 \r\r","sent_ms":2000,"first_data_ms":2011,"complete_ms":2040}
```

`t_ms` and the other `_ms` times count from the start of the run, and stay right even if the
clock is wrong, as it often is on a Pi without a network. The header says whether the clock could
be trusted, and a later change to it is logged, which corrects the dates of the whole run.

A program that reads logs should skip an incomplete last line, which is normal after a power cut,
but report a broken line anywhere else, since the card may be damaged. All record types are defined
in [`record.rs`](../evoke-obd-logger/src/record.rs).

## How it is tested

No test needs hardware. Recordings from real cars, in `tests/fixtures/`, feed simulated
adapters and cars that can also be late, go silent or restart. The clock can be replaced too,
so tests of long sessions finish quickly.
