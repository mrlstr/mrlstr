CREATE TABLE spaces (
  id TEXT PRIMARY KEY, name TEXT NOT NULL, slug TEXT NOT NULL UNIQUE,
  path TEXT NOT NULL, icon TEXT NOT NULL, color TEXT NOT NULL,
  confirm_deletes INTEGER NOT NULL CHECK (confirm_deletes IN (0, 1))
);
CREATE TABLE lists (
  id TEXT NOT NULL, space_id TEXT NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
  name TEXT NOT NULL, kind TEXT NOT NULL, path TEXT NOT NULL,
  completable INTEGER NOT NULL CHECK (completable IN (0, 1)),
  PRIMARY KEY (space_id, id), UNIQUE (space_id, path)
);
CREATE TABLE fields (
  space_id TEXT NOT NULL, list_id TEXT NOT NULL,
  key TEXT NOT NULL, name TEXT NOT NULL, type TEXT NOT NULL,
  options_json TEXT NOT NULL, sort TEXT,
  secret INTEGER NOT NULL CHECK (secret IN (0, 1)),
  PRIMARY KEY (space_id, list_id, key),
  FOREIGN KEY (space_id, list_id) REFERENCES lists(space_id, id) ON DELETE CASCADE
);
CREATE TABLE items (
  id TEXT NOT NULL, space_id TEXT NOT NULL, list_id TEXT NOT NULL,
  title TEXT NOT NULL, done INTEGER CHECK (done IN (0, 1)), sort TEXT NOT NULL,
  created TEXT NOT NULL, created_instant TEXT NOT NULL, body TEXT NOT NULL, fields_json TEXT NOT NULL,
  path TEXT NOT NULL, blob_oid TEXT NOT NULL,
  PRIMARY KEY (space_id, id),
  FOREIGN KEY (space_id, list_id) REFERENCES lists(space_id, id) ON DELETE CASCADE,
  UNIQUE (space_id, list_id, path)
);
CREATE TABLE item_fields (
  space_id TEXT NOT NULL, item_id TEXT NOT NULL,
  key TEXT NOT NULL, kind TEXT NOT NULL, text_value TEXT, num_value REAL,
  date_value TEXT, bool_value INTEGER CHECK (bool_value IN (0, 1)),
  PRIMARY KEY (space_id, item_id, key),
  FOREIGN KEY (space_id, item_id) REFERENCES items(space_id, id) ON DELETE CASCADE
);
CREATE TABLE context_entries (
  space_id TEXT NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
  key TEXT NOT NULL, author TEXT NOT NULL, updated TEXT NOT NULL, expires TEXT,
  body TEXT NOT NULL, path TEXT NOT NULL, blob_oid TEXT NOT NULL,
  PRIMARY KEY (space_id, key)
);
CREATE TABLE meta (
  space_id TEXT PRIMARY KEY REFERENCES spaces(id) ON DELETE CASCADE,
  format INTEGER NOT NULL, head_oid TEXT,
  state TEXT NOT NULL CHECK (state IN ('committed', 'dirty', 'stale'))
);
