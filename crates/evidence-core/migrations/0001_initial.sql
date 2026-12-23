-- Session 1: core evidence schema.
-- UUIDs are stored as hyphenated TEXT and timestamps as RFC 3339 TEXT so that
-- every row stays human-readable in sqlite3.

CREATE TABLE clusters (
    id                  TEXT PRIMARY KEY NOT NULL,
    name                TEXT,
    synthesis           TEXT,
    cross_source_status TEXT NOT NULL
        CHECK (cross_source_status IN ('sufficient', 'insufficient_cross_source_evidence')),
    created_at          TEXT NOT NULL
) STRICT;

CREATE TABLE evidence_units (
    id                     TEXT PRIMARY KEY NOT NULL,
    source_url             TEXT NOT NULL CHECK (length(source_url) > 0),
    source_platform        TEXT NOT NULL
        CHECK (source_platform IN ('HackerNews', 'Reddit', 'GitHubIssue', 'ProductHunt', 'Other')),
    source_timestamp       TEXT NOT NULL,
    verbatim_quote         TEXT NOT NULL CHECK (length(verbatim_quote) > 0),
    pain_intensity         INTEGER NOT NULL CHECK (pain_intensity BETWEEN 0 AND 10),
    workaround_description TEXT,
    wtp_signal             INTEGER CHECK (wtp_signal IN (0, 1)),
    wtp_quote              TEXT,
    competitor_mentions    TEXT CHECK (competitor_mentions IS NULL OR json_valid(competitor_mentions)),
    cluster_id             TEXT REFERENCES clusters (id) ON DELETE SET NULL,
    extraction_model       TEXT NOT NULL CHECK (length(extraction_model) > 0),
    created_at             TEXT NOT NULL,
    -- A willingness-to-pay quote cannot exist without the signal it supports.
    CHECK (wtp_quote IS NULL OR wtp_signal IS NOT NULL)
) STRICT;

CREATE INDEX idx_evidence_source_platform ON evidence_units (source_platform);
CREATE INDEX idx_evidence_pain_intensity  ON evidence_units (pain_intensity);
CREATE INDEX idx_evidence_cluster_id      ON evidence_units (cluster_id);

CREATE TABLE opportunity_assessments (
    id                      TEXT PRIMARY KEY NOT NULL,
    cluster_id              TEXT NOT NULL REFERENCES clusters (id),
    confidence_score        REAL NOT NULL CHECK (confidence_score BETWEEN 0.0 AND 1.0),
    supporting_evidence_ids TEXT NOT NULL CHECK (json_valid(supporting_evidence_ids)),
    disconfirming_signals   TEXT NOT NULL CHECK (json_valid(disconfirming_signals)),
    recommended_next_step   TEXT NOT NULL CHECK (recommended_next_step IN ('interview', 'discard')),
    created_at              TEXT NOT NULL
) STRICT;

CREATE INDEX idx_assessments_cluster_id ON opportunity_assessments (cluster_id);
