# Architecture

How the parts of evoke-obd fit together, and the rules they follow. For the details of a
module, see the library's own documentation: `cargo doc --workspace --no-deps --open`. For the
reasons behind decisions and the measurements they rest on, see
[Findings and roadmap](findings-and-roadmap.md).

## The parts

The repository is one Cargo workspace with two crates:

| Part | Where | Job |
|---|---|---|
| Library | `src/lib.rs` | Talks to the adapter and car, and checks replies |
| `evoke-obd` | `src/main.rs` | Command-line tool, a thin layer over the library |
| `evoke-obd-logger` | `evoke-obd-logger/` | Keeps polling sessions going and writes the logs |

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

Two modules sit beside these. `transcript` is the text format for recordings, which the
adapter layer writes and the replay transport reads. `deidentify` cleans such recordings.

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
only be split by knowing how long each one is.

## When something goes wrong

| Problem | What happens |
|---|---|
| A reply is damaged or not what was asked for | It is logged as rejected, and the next request waits longer |
| No reply in time | It is logged as a timeout. Before sending anything else, the adapter layer makes sure that a late reply can't be taken for the next one |
| 10 failures in a row, or the adapter restarted | The session ends |
| The session ended, or the adapter is missing | The logger waits 2 to 10 seconds, opens the port again and starts a new session |
| The log can't be written, or the queue is full | The logger exits with an error, and systemd starts it again |
| The power is cut | About the last five seconds are lost. The next start begins a new file |

## Design rules

- **Only read.** Everything the poller and `capture` ask the car is a `ReadRequest`, a type
  with no way to express clearing codes. Only the `raw` command bypasses it.
- **A gap is better than a doubtful reading.** Replies don't say which request they answer, so
  anything uncertain is kept as evidence but never as a sample.
- **Store raw, decode later.** Logs hold the replies as received, so a mistake in a future
  decoder can't damage the data.
- **Power can go at any moment.** Files are only appended to and never reopened. At worst, the
  last line is incomplete.
- **Ask, don't assume.** What a car supports, and how long its signals are, is learned in each
  session.
- **Don't mix cars.** A log file never holds two different VINs.
- **The light can't lie.** It is worked by the thread that writes the log, and only signals
  "saving" once samples are on the card.

## The log format

A log has one JSON object per line. The first is a header with the VIN, adapter, settings and
clock status. This is a sample, a reply to `010C`:

```json
{"t_ms":2000,"at":"2026-01-02T03:04:07.000Z","session":1,"type":"sample","request":"010C","reply":"7E8 04 41 0C 13 51 \r\r","sent_ms":2000,"first_data_ms":2011,"complete_ms":2040}
```

`t_ms` and the other `_ms` times count from the start of the run, and stay right even if the
clock is wrong, as it often is on a Pi without a network. All record types are defined in
[`record.rs`](../evoke-obd-logger/src/record.rs).

## How it is tested

No test needs hardware. Recordings from real cars, in `tests/fixtures/`, feed simulated
adapters and cars that can also be late, go silent or restart. The clock can be replaced too,
so tests of long sessions finish quickly.
