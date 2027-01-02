#!/bin/bash
# Installs, upgrades and removes the package the way a Raspberry Pi would, without an adapter.
# Usage: test-package.sh evoke-obd_VERSION_arm64.deb
#
# Changes the computer it runs on, so only use it on one that is thrown away afterwards.
set -euo pipefail

[ "${CI:-}" = true ] || { echo "only for CI" >&2; exit 1; }
deb=$(realpath "$1")
work=$(mktemp -d)
unit=evoke-obd-logger
settings=/etc/evoke-obd/logger.env
logs=/var/lib/evoke-obd
adapter=/dev/evoke-obd-test
led=$logs/test-led # Where the service may write.

fail() {
    echo "FAILED: $*" >&2
    systemctl status "$unit" --no-pager >&2 || true
    sudo journalctl -u "$unit" --no-pager -n 50 >&2 || true
    exit 1
}
state() { systemctl show "$unit" --value --property "$1"; }
expect() { # what, wanted, found
    [ "$2" = "$3" ] || fail "$1: expected '$2', found '$3'"
    echo "ok: $1"
}
# Wait for a line in the journal of the current run of the service.
expect_message() {
    local id
    for _ in $(seq 20); do
        id=$(state InvocationID)
        if sudo journalctl "_SYSTEMD_INVOCATION_ID=$id" --no-pager -o cat | grep -F -- "$1"; then
            return
        fi
        sleep 1
    done
    fail "no message with '$1'"
}
install() { sudo apt-get install -y -q --allow-downgrades "$1" > "$work/apt.log" 2>&1 || { cat "$work/apt.log"; fail "installing $1"; }; }

# The programs print Cargo's version. The package's differs for pre-releases: 0.3.0~rc.1 for 0.3.0-rc.1.
manifest=$(dirname "$0")/../Cargo.toml
cargo_version=$(cargo metadata --locked --no-deps --format-version 1 --manifest-path "$manifest" | jq -r '.packages[].version' | sort -u)
version=$(dpkg-deb -f "$deb" Version)
dpkg-deb -R "$deb" "$work/next"
sed -i "s/^Version: .*/Version: $version+next/" "$work/next/DEBIAN/control"
dpkg-deb --root-owner-group -b "$work/next" "$work/next.deb" > /dev/null
chmod 755 "$work"

echo "== New installation"
install "$deb"
expect "logger version" "evoke-obd-logger $cargo_version" "$(evoke-obd-logger --version)"
expect "tool version" "evoke-obd $cargo_version" "$(evoke-obd --version)"
evoke-obd ports
expect "starts at boot" enabled "$(systemctl is-enabled "$unit")"
expect "not started yet" inactive "$(state ActiveState)"

echo "== No port set"
sudo systemctl start "$unit" || true
expect_message "--port"
expect "gives up" failed "$(state ActiveState)"

echo "== Adapter missing"
echo "EVOKE_OBD_PORT=$adapter" | sudo tee -a "$settings" > /dev/null
sudo systemctl restart "$unit"
expect_message "opening $adapter"
expect "keeps trying" active "$(state ActiveState)"
expect "user" evoke-obd "$(ps -o user:20= -p "$(state MainPID)" | tr -d ' ')"
expect "log folder" "evoke-obd evoke-obd 750" "$(sudo stat -c '%U %G %a' "$logs")"

echo "== Status light"
expect_message "no status light"
sudo mkdir "$led"
sudo touch "$led/brightness" # Only root can write to it, as with a real one.
echo "EVOKE_OBD_LED=$led" | sudo tee -a "$settings" > /dev/null
sudo systemctl restart "$unit"
for _ in $(seq 20); do
    sudo grep -q 255 "$led/brightness" && break
    sleep 1
done
sudo grep -q 255 "$led/brightness" || fail "the light doesn't flash"
echo "ok: flashes"

echo "== Adapter present but silent"
# Its permissions are those of a real serial port. Getting past opening it is what counts.
sudo python3 - "$adapter" <<'PY' &
import grp, os, sys, time
_, port = os.openpty()
name = os.ttyname(port)
os.chown(name, 0, grp.getgrnam("dialout").gr_gid)
os.chmod(name, 0o660)
os.symlink(name, sys.argv[1])
time.sleep(60)
PY
expect_message "setting up the adapter"

echo "== Restart after a crash"
pid=$(state MainPID)
sudo kill -KILL "$pid"
for _ in $(seq 20); do
    [ "$(state ActiveState)" = active ] && [ "$(state MainPID)" != "$pid" ] && break
    sleep 1
done
expect "runs again" active "$(state ActiveState)"
[ "$(state MainPID)" != "$pid" ] || fail "not restarted"

echo "== Restart when stuck"
expect "time limit" 1min "$(state WatchdogUSec)"
limit=/run/systemd/system/$unit.service.d/test.conf
sudo mkdir -p "$(dirname "$limit")"
printf '[Service]\nWatchdogSec=5\n' | sudo tee "$limit" > /dev/null
sudo systemctl daemon-reload
sudo systemctl restart "$unit"
pid=$(state MainPID)
sleep 20 # Several times the limit.
expect "waiting isn't being stuck" "$pid" "$(state MainPID)"
sudo kill -STOP "$pid"
for _ in $(seq 30); do
    [ "$(state ActiveState)" = active ] && [ "$(state MainPID)" != "$pid" ] && break
    sleep 1
done
expect "runs again" active "$(state ActiveState)"
[ "$(state MainPID)" != "$pid" ] || fail "not restarted"
sudo journalctl -u "$unit" --no-pager -o cat | grep -F "Watchdog timeout" || fail "restarted for another reason"
sudo rm "$limit"
sudo systemctl daemon-reload
sudo systemctl restart "$unit"

echo "== Upgrade and rollback"
sudo -u evoke-obd touch "$logs/000001_test.ldjson"
sudo cp "$settings" "$work/settings"
for package in "$work/next.deb" "$deb"; do
    pid=$(state MainPID)
    install "$package"
    expect "installed version" "$(dpkg-deb -f "$package" Version)" "$(dpkg-query -W -f '${Version}' evoke-obd)"
    expect "still runs" active "$(state ActiveState)"
    [ "$(state MainPID)" != "$pid" ] || fail "still runs the old program"
    sudo cmp "$settings" "$work/settings" || fail "settings changed"
done

echo "== Removal"
sudo apt-get purge -y -q evoke-obd > "$work/apt.log" 2>&1 || { cat "$work/apt.log"; fail "removing"; }
expect "stopped" inactive "$(state ActiveState)"
[ ! -e "$settings" ] || fail "settings left"
sudo test -e "$logs/000001_test.ldjson" || fail "logs deleted"
echo "ok: logs kept"
