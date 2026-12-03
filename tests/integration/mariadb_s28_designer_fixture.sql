-- Load after mariadb_s27_designer_fixture.sql in a dedicated loopback instance.
CREATE TABLE s27_design.design_parent (
    parent_a INT NOT NULL,
    parent_b INT NOT NULL,
    PRIMARY KEY (parent_b, parent_a)
) ENGINE=InnoDB;

CREATE TABLE s27_design.design_structures (
    a INT NOT NULL,
    b INT NOT NULL,
    payload VARCHAR(128) NOT NULL,
    PRIMARY KEY (b, a),
    CONSTRAINT fk_s28_parent FOREIGN KEY (b, a)
        REFERENCES s27_design.design_parent (parent_b, parent_a)
        ON UPDATE CASCADE ON DELETE RESTRICT,
    CONSTRAINT ck_s28_payload CHECK (char_length(payload) > 0),
    INDEX idx_s28_normal (payload DESC, a ASC)
) ENGINE=InnoDB DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_bin
    ROW_FORMAT=DYNAMIC COMMENT='Synthetic S28 table';

CREATE TABLE s27_design.design_index_samples (
    a INT NOT NULL,
    b INT NOT NULL,
    payload VARCHAR(128) NOT NULL,
    body TEXT,
    UNIQUE KEY uq_s28_pair (b DESC, a ASC),
    INDEX idx_s28_prefix (payload(12))
) ENGINE=InnoDB DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_bin;
