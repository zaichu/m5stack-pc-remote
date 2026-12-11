CREATE TABLE IF NOT EXISTS pending_command (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  command TEXT NOT NULL,
  created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS seen_nonces (
  nonce TEXT PRIMARY KEY,
  created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_seen_nonces_created_at ON seen_nonces (created_at);
CREATE TABLE IF NOT EXISTS alexa_certs (
  url TEXT PRIMARY KEY,
  pem TEXT NOT NULL,
  fetched_at INTEGER NOT NULL
);
