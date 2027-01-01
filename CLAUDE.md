# Instructions for agents

Never merge, tag, or change repository settings without the complete understanding and approval of
the user. Pushing a `v*` tag publishes a release.

- Work on a branch and open a pull request. `main` only accepts pull requests that pass CI.
- Before pushing, run the checks in [CONTRIBUTING.md](CONTRIBUTING.md#checks).
- Read [docs/architecture.md](docs/architecture.md) before changing code, and keep to its design
  rules. Above all, the logger and `capture` only ever read from the car.
- Recordings and logs hold the car's VIN. Never commit anything from `captures/` or `logs/`. Clean
  a recording with `evoke-obd deidentify` before using it as a fixture.
- Add new findings at the end of [docs/findings.md](docs/findings.md), and never renumber them.
