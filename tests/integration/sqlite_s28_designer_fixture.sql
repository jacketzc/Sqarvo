CREATE TABLE design_parent (
    parent_a INTEGER NOT NULL,
    parent_b INTEGER NOT NULL,
    PRIMARY KEY (parent_b, parent_a)
) WITHOUT ROWID;

CREATE TABLE design_structures (
    a INTEGER NOT NULL,
    b INTEGER NOT NULL,
    payload TEXT NOT NULL,
    normalized TEXT GENERATED ALWAYS AS (lower(payload)) STORED,
    PRIMARY KEY (b, a),
    UNIQUE (payload, a),
    CONSTRAINT fk_s28_parent FOREIGN KEY (b, a)
        REFERENCES design_parent (parent_b, parent_a)
        ON UPDATE CASCADE ON DELETE RESTRICT,
    CONSTRAINT ck_s28_payload CHECK (length(payload) > 0)
) WITHOUT ROWID;

CREATE INDEX idx_s28_normal ON design_structures (b DESC, payload COLLATE NOCASE);
CREATE UNIQUE INDEX uq_s28_pair ON design_structures (a, b DESC);
CREATE INDEX idx_s28_expression ON design_structures ((length(payload))) WHERE a > 0;

CREATE TABLE design_strict (id INTEGER PRIMARY KEY, payload ANY) STRICT;
CREATE TABLE design_editable (a INTEGER NOT NULL, b INTEGER NOT NULL, payload TEXT, PRIMARY KEY (b, a));
CREATE INDEX idx_s28_editable ON design_editable (a, b DESC);
