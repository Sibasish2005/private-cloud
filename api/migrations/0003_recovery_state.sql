CREATE TABLE recovery_state (
    id INTEGER PRIMARY KEY NOT NULL CHECK (id = 1),
    epoch TEXT NOT NULL CHECK (length(epoch) = 36)
);
