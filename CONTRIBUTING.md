# Contributing

You need [Rust](https://rustup.rs) 1.89 or later and a C compiler, but no car or adapter. To find your way around
the code, start with [Architecture](docs/architecture.md), then run
`cargo doc --workspace --no-deps --open`.

## Checks

CI runs these on every pull request:

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
```

It also builds the Raspberry Pi package, and tries installing, upgrading and removing it.

## Recordings from a car

Recordings from other cars and adapters are valuable, because behaviour differs. They contain
the VIN, so clean them first:

```sh
evoke-obd capture                                # asks for the car's details
evoke-obd deidentify captures/my-capture.txt     # writes captures/deidentified.txt
```

Put the cleaned copy in `tests/fixtures/`, with a file name that doesn't reveal the car or date.
A test fails if a fixture still holds identifying data. Never commit the original, or a log from
the logger.

## Try the Raspberry Pi package

CI builds the package for each pull request. Download it on your computer, since that needs a
GitHub login, and copy it to the Pi. `evoke-pi` stands for the Pi's name or address, and
`RUN_ID` for the number in the address of the CI run:

```sh
gh run download RUN_ID --repo FormlessEvoker/evoke-obd --name package
scp evoke-obd_0.3.0_arm64.deb evoke-pi:/tmp/
```

Then install it as described in the [Raspberry Pi guide](docs/raspberry-pi.md#install). It has
the version from `Cargo.toml`, so if that is already installed, add `--reinstall`.

To build it yourself, on Linux or macOS:

```sh
rustup target add aarch64-unknown-linux-musl
cargo install --locked cargo-deb
cargo build --release --package evoke-obd --package evoke-obd-logger \
    --target aarch64-unknown-linux-musl
cargo deb --no-build --package evoke-obd-logger --target aarch64-unknown-linux-musl
```

## Make a release

1. Set the version in `Cargo.toml` under `[workspace.package]`, run `cargo build` to update
   `Cargo.lock`, and merge that. Both programs, the library and the package share it. Update the
   version in the [Raspberry Pi guide](docs/raspberry-pi.md) too.
2. Tag the merged commit:

   ```sh
   git switch main && git pull
   git tag v0.3.0
   git push origin v0.3.0
   ```

`.github/workflows/release.yml` then checks that the tag matches the version, runs all of CI
and publishes the package. A version such as `0.3.0-rc.1` becomes a pre-release.
