# The logger on a Raspberry Pi

For a Raspberry Pi 3B or later with 64-bit Raspberry Pi OS (Trixie). `evoke-pi` stands for
the Pi's name or address.

## Install

On the Pi, download the package from a
[release](https://github.com/FormlessEvoker/evoke-obd/releases) and install it. It goes in
`/tmp` because `apt` shows a harmless notice for packages in a home folder.

```sh
wget -P /tmp https://github.com/FormlessEvoker/evoke-obd/releases/download/v0.3.0/evoke-obd_0.3.0_arm64.deb
sudo apt install /tmp/evoke-obd_0.3.0_arm64.deb
sudo adduser "$USER" evoke-obd     # to read the logs; log out and in again
ls /dev/serial/by-id/              # with the adapter plugged in
sudo nano /etc/evoke-obd/logger.env
sudo systemctl restart evoke-obd-logger
```

In `logger.env`, remove the `#` before `EVOKE_OBD_PORT` and set it to the full path, such as
`/dev/serial/by-id/usb-...`. Until then the service stops with an error at every start.
Names like `/dev/ttyUSB0` can change, so don't use them.

From now on the logger starts whenever the Pi does, and waits for the adapter and the car.

## Status light

The Pi's green light shows whether data is being saved:

| Light | Meaning |
|---|---|
| One flash about every 5 seconds | Saving data from the car |
| Two quick flashes every 2 seconds or so | Running, but waiting for the adapter or car |
| Dark, always on or flickering | Not logging: still starting, stopped or stuck |

Until the logger starts, the light flickers with the SD card's activity. Once stopped, the
logger leaves it dark until the Pi restarts.

To use another light, set `EVOKE_OBD_LED` in `logger.env` to its folder in `/sys/class/leds/`,
or to nothing for none. An LED on a GPIO pin, here 17, gets such a folder from this line in
`/boot/firmware/config.txt`, after a restart: `dtoverlay=gpio-led,gpio=17,label=evoke-obd`.

## Check

```sh
systemctl status evoke-obd-logger
journalctl -u evoke-obd-logger -f
```

`polling` means that the car answers, and `logging to` names the log file. It only appears
once there is data.

Without a network, the Pi's clock is wrong after it was off, and so are the dates in the logs.
Let it join a phone hotspot during the drive, or note the date and start time by hand. If the
clock is set while logging, the log records by how much, but the file name keeps the old time.

The package also has the command-line tool. Only one program can use the adapter, so stop
the logger first:

```sh
sudo systemctl stop evoke-obd-logger
evoke-obd info --port /dev/serial/by-id/usb-...
sudo systemctl start evoke-obd-logger
```

## Copy the logs

They are in `/var/lib/evoke-obd` and hold the VIN, so don't share them. On your computer:

```sh
scp 'evoke-pi:/var/lib/evoke-obd/*.ldjson' logs/
```

Delete nothing from the Pi until the copies have been checked, and leave the file `counter`,
which numbers the logs.

## Upgrade, roll back, remove

Install another version's package in the same way. The logger restarts, and the settings and
logs stay. An older version needs `sudo apt install --allow-downgrades /tmp/evoke-obd_...deb`.

`sudo apt remove evoke-obd` keeps the settings and logs, and `sudo apt purge evoke-obd` keeps
only the logs.

## Make a release

1. Set the version in `Cargo.toml` under `[workspace.package]`, run `cargo build` to update
   `Cargo.lock`, and merge that. Both programs, the library and the package share it.
2. Tag the merged commit:

   ```sh
   git switch main && git pull
   git tag v0.3.0
   git push origin v0.3.0
   ```

`.github/workflows/release.yml` then checks that the tag matches the version, runs all of CI
and publishes the package. A version such as `0.3.0-rc.1` becomes a pre-release.

To try a change before releasing it, download the package that CI built for its pull request
on your computer, since that needs a GitHub login, and copy it over:

```sh
gh run download RUN_ID --repo FormlessEvoker/evoke-obd --name package
scp evoke-obd_0.3.0_arm64.deb evoke-pi:/tmp/
```

Then install it as above. It has the version from `Cargo.toml`, so if that is already
installed, add `--reinstall`.

To build it yourself, on Linux or macOS:

```sh
rustup target add aarch64-unknown-linux-musl
cargo install --locked cargo-deb
cargo build --release --workspace --target aarch64-unknown-linux-musl
cargo deb --no-build --package evoke-obd-logger --target aarch64-unknown-linux-musl
```
