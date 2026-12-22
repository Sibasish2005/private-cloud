CREATE TABLE device_contacts (
    id TEXT PRIMARY KEY NOT NULL,
    device_id TEXT NOT NULL REFERENCES devices(id) ON DELETE RESTRICT,
    contact_key TEXT NOT NULL,
    display_name TEXT NOT NULL CHECK (length(display_name) BETWEEN 1 AND 200),
    phone_numbers_json TEXT NOT NULL,
    emails_json TEXT NOT NULL,
    updated_ms INTEGER NOT NULL,
    UNIQUE (device_id, contact_key)
);

CREATE INDEX idx_device_contacts_device_name
    ON device_contacts(device_id, display_name COLLATE NOCASE ASC, id ASC);

CREATE TABLE device_call_logs (
    id TEXT PRIMARY KEY NOT NULL,
    device_id TEXT NOT NULL REFERENCES devices(id) ON DELETE RESTRICT,
    call_key TEXT NOT NULL,
    phone_number TEXT NOT NULL CHECK (length(phone_number) BETWEEN 1 AND 64),
    contact_name TEXT,
    call_type TEXT NOT NULL CHECK (call_type IN ('incoming', 'outgoing', 'missed', 'other')),
    called_ms INTEGER NOT NULL,
    duration_sec INTEGER NOT NULL CHECK (duration_sec >= 0),
    UNIQUE (device_id, call_key)
);

CREATE INDEX idx_device_call_logs_device_called
    ON device_call_logs(device_id, called_ms DESC, id DESC);
