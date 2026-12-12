CREATE TABLE IF NOT EXISTS alexa_root_pins (
  chain_url TEXT PRIMARY KEY,
  root_spki_sha256 TEXT NOT NULL,
  pinned_at INTEGER NOT NULL
);
