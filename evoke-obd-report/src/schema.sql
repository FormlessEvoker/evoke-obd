-- The tables that `import` fills. All of this can be made again from the logs, so there are no
-- migrations: after a change here, raise VERSION in database.rs and import the logs again.
--
-- t_ms counts from the start of the run, as in the logs. Add started_ms of the log for the date, in
-- milliseconds since 1970 (UTC).

CREATE TABLE vehicles (
    id INTEGER PRIMARY KEY,
    vin TEXT NOT NULL UNIQUE
) STRICT;

CREATE TABLE logs (
    id INTEGER PRIMARY KEY,
    -- NULL if the car didn't give its VIN.
    vehicle_id INTEGER REFERENCES vehicles (id),
    -- As it was last imported. What identifies a log is in its header, see the index below.
    file_name TEXT NOT NULL,
    -- Files count up in the order they were created, even if the clock was wrong.
    number INTEGER NOT NULL,
    -- Empty if unknown.
    boot_id TEXT NOT NULL,
    -- When the run started, by the clock at that time.
    noted_start_ms INTEGER NOT NULL,
    -- The same, by what the clock said last.
    started_ms INTEGER NOT NULL,
    -- 0 if the clock was never set, so the dates are probably wrong.
    clock_set INTEGER NOT NULL CHECK (clock_set IN (0, 1)),
    -- What went wrong while logging, as counts. Other problems have their own table.
    rejected INTEGER NOT NULL,
    timeouts INTEGER NOT NULL,
    dropped INTEGER NOT NULL,
    -- The last line is incomplete, which is normal after a power cut.
    cut_short INTEGER NOT NULL CHECK (cut_short IN (0, 1))
) STRICT;
-- What identifies a log. The car is part of it, because two loggers can use the same numbers, and
-- the boot may be unknown. NULLs would all count as different.
CREATE UNIQUE INDEX logs_by_origin
    ON logs (noted_start_ms, boot_id, number, coalesce(vehicle_id, 0));
CREATE INDEX logs_by_vehicle ON logs (vehicle_id);

CREATE TABLE problems (
    log_id INTEGER NOT NULL REFERENCES logs (id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('error', 'undecoded', 'broken line')),
    message TEXT NOT NULL
) STRICT;
CREATE INDEX problems_by_log ON problems (log_id);

-- One signal can have several units: a value that can't be scaled is stored as raw bytes.
CREATE TABLE signals (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    -- Empty if it has none.
    unit TEXT NOT NULL,
    UNIQUE (name, unit)
) STRICT;

-- Live values, one per row.
CREATE TABLE readings (
    log_id INTEGER NOT NULL REFERENCES logs (id) ON DELETE CASCADE,
    session INTEGER NOT NULL,
    t_ms INTEGER NOT NULL,
    signal_id INTEGER NOT NULL REFERENCES signals (id),
    number REAL,
    text TEXT,
    CHECK ((number IS NULL) <> (text IS NULL))
) STRICT;
CREATE INDEX readings_by_log ON readings (log_id, signal_id, t_ms);

-- Conditions when a code was stored. t_ms is when they were read, which is later.
CREATE TABLE freeze_frames (
    log_id INTEGER NOT NULL REFERENCES logs (id) ON DELETE CASCADE,
    session INTEGER NOT NULL,
    t_ms INTEGER NOT NULL,
    signal_id INTEGER NOT NULL REFERENCES signals (id),
    number REAL,
    text TEXT,
    CHECK ((number IS NULL) <> (text IS NULL))
) STRICT;
CREATE INDEX freeze_frames_by_log ON freeze_frames (log_id);

-- Every time the codes were read, also if there were none. That isn't the same as not reading them.
CREATE TABLE code_reads (
    id INTEGER PRIMARY KEY,
    log_id INTEGER NOT NULL REFERENCES logs (id) ON DELETE CASCADE,
    session INTEGER NOT NULL,
    t_ms INTEGER NOT NULL,
    -- 'freeze frame' is the code that the freeze frame belongs to.
    kind TEXT NOT NULL CHECK (kind IN ('stored', 'pending', 'freeze frame'))
) STRICT;
CREATE INDEX code_reads_by_log ON code_reads (log_id);

CREATE TABLE codes (
    read_id INTEGER NOT NULL REFERENCES code_reads (id) ON DELETE CASCADE,
    code TEXT NOT NULL
) STRICT;
CREATE INDEX codes_by_read ON codes (read_id);

CREATE TABLE misfires (
    log_id INTEGER NOT NULL REFERENCES logs (id) ON DELETE CASCADE,
    session INTEGER NOT NULL,
    t_ms INTEGER NOT NULL,
    cylinder INTEGER NOT NULL,
    -- Counted since the driving cycle began. NULL if the car didn't say.
    this_cycle INTEGER,
    -- Average of the last 10 driving cycles. NULL if the car didn't say.
    average INTEGER
) STRICT;
CREATE INDEX misfires_by_log ON misfires (log_id);

-- Live values with their names and dates, for looking around.
CREATE VIEW named_readings AS
SELECT
    logs.vehicle_id,
    readings.log_id,
    logs.number AS log_number,
    readings.session,
    readings.t_ms,
    strftime('%Y-%m-%d %H:%M:%f', (logs.started_ms + readings.t_ms) / 1000.0, 'unixepoch')
        AS time_utc,
    logs.clock_set,
    signals.name AS signal,
    signals.unit,
    readings.number,
    readings.text
FROM readings
JOIN logs ON logs.id = readings.log_id
JOIN signals ON signals.id = readings.signal_id;
