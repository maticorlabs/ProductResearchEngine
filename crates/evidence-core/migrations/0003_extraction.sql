-- Session 3: Stage 2 (extract) storage.

-- Idempotency key: the same quote from the same source is stored once, however
-- many snapshots or re-runs see it.
CREATE UNIQUE INDEX uq_evidence_source_quote ON evidence_units (source_url, verbatim_quote);

-- Failed extractions are kept, never silently dropped.
CREATE TABLE extraction_dead_letters (
    id               TEXT PRIMARY KEY NOT NULL,
    raw_document_id  TEXT NOT NULL REFERENCES raw_documents (id),
    -- Item permalink for unit-level failures; NULL when a whole batch failed.
    source_url       TEXT,
    extraction_model TEXT NOT NULL,
    failure_kind     TEXT NOT NULL
        CHECK (failure_kind IN ('model_call', 'unparseable_output', 'invalid_unit')),
    error            TEXT NOT NULL,
    -- Exactly what was sent to the model (or the rejected unit's source text).
    raw_input        TEXT NOT NULL,
    model_output     TEXT,
    created_at       TEXT NOT NULL
) STRICT;

CREATE INDEX idx_dead_letters_kind ON extraction_dead_letters (failure_kind);

-- Progress ledger: an item (comment/story) already processed by a model is not
-- sent to that model again.
CREATE TABLE extracted_items (
    source_url       TEXT NOT NULL,
    extraction_model TEXT NOT NULL,
    raw_document_id  TEXT NOT NULL REFERENCES raw_documents (id),
    outcome          TEXT NOT NULL CHECK (outcome IN ('units', 'no_evidence', 'rejected')),
    units_inserted   INTEGER NOT NULL CHECK (units_inserted >= 0),
    processed_at     TEXT NOT NULL,
    PRIMARY KEY (source_url, extraction_model)
) STRICT;
