-- Session 4: Stage 3 (cluster) storage.

-- One embedding per unit per embedding model. Vectors are little-endian f32.
CREATE TABLE evidence_embeddings (
    evidence_id     TEXT NOT NULL REFERENCES evidence_units (id),
    embedding_model TEXT NOT NULL,
    dimensions      INTEGER NOT NULL CHECK (dimensions > 0),
    vector          BLOB NOT NULL CHECK (length(vector) = dimensions * 4),
    created_at      TEXT NOT NULL,
    PRIMARY KEY (evidence_id, embedding_model)
) STRICT;

-- Clusters from different embedding spaces must never be mixed.
ALTER TABLE clusters ADD COLUMN embedding_model TEXT;
-- Which model wrote name/synthesis (NULL while the cluster has no conclusion).
ALTER TABLE clusters ADD COLUMN synthesis_model TEXT;
-- Evidence the synthesis cites; re-validated in Rust to span 2+ platforms.
ALTER TABLE clusters ADD COLUMN cited_evidence_ids TEXT
    CHECK (cited_evidence_ids IS NULL OR json_valid(cited_evidence_ids));
ALTER TABLE clusters ADD COLUMN updated_at TEXT;

CREATE INDEX idx_clusters_embedding_model ON clusters (embedding_model);
