-- Session 2: Stage 1 (ingest) output. Bodies are stored verbatim and never parsed here.
-- A duplicate is the same source_url with a byte-identical body; a re-fetch whose
-- body changed (e.g. new comments) is a new snapshot and is kept.

CREATE TABLE raw_documents (
    id              TEXT PRIMARY KEY NOT NULL,
    -- Canonical, human-clickable discussion URL that Evidence Units will cite.
    source_url      TEXT NOT NULL CHECK (length(source_url) > 0),
    -- The URL actually requested (e.g. an API endpoint).
    fetch_url       TEXT NOT NULL CHECK (length(fetch_url) > 0),
    source_platform TEXT NOT NULL
        CHECK (source_platform IN ('HackerNews', 'Reddit', 'GitHubIssue', 'ProductHunt', 'Other')),
    fetched_at      TEXT NOT NULL,
    http_status     INTEGER NOT NULL,
    content_type    TEXT,
    raw_body        TEXT NOT NULL CHECK (length(raw_body) > 0),
    body_sha256     TEXT NOT NULL CHECK (length(body_sha256) = 64),
    UNIQUE (source_url, body_sha256)
) STRICT;

CREATE INDEX idx_raw_documents_fetched_at ON raw_documents (fetched_at);
