-- Load into the dedicated loopback instance using its local test administrator.
CREATE DATABASE s30r1_view_ui CHARACTER SET utf8mb4 COLLATE utf8mb4_general_ci;
CREATE USER 's30r1_view_ui'@'127.0.0.1' IDENTIFIED BY 's30r1_fixture_only';
CREATE USER 's30r1_limited'@'127.0.0.1' IDENTIFIED BY 's30r1_fixture_only';
GRANT SELECT, CREATE VIEW, SHOW VIEW, LOCK TABLES ON s30r1_view_ui.* TO 's30r1_view_ui'@'127.0.0.1';
CREATE TABLE s30r1_view_ui.sample (id INT PRIMARY KEY, label VARCHAR(32) NOT NULL) ENGINE=InnoDB;
INSERT INTO s30r1_view_ui.sample SELECT seq, CONCAT('maria-', LPAD(seq, 3, '0'))
    FROM s30r1_view_ui.seq_1_to_145;
CREATE TABLE s30r1_view_ui.private_sample (id INT PRIMARY KEY, label VARCHAR(32) NOT NULL) ENGINE=InnoDB;
INSERT INTO s30r1_view_ui.private_sample VALUES (77, 'private-fixture-value');
CREATE ALGORITHM=MERGE SQL SECURITY INVOKER VIEW s30r1_view_ui.observed (saved_id)
    AS SELECT id FROM s30r1_view_ui.sample WHERE id=7 WITH LOCAL CHECK OPTION;
CREATE SQL SECURITY INVOKER VIEW s30r1_view_ui.observed_query
    AS SELECT id FROM s30r1_view_ui.sample WHERE id=7;
CREATE ALGORITHM=MERGE SQL SECURITY DEFINER VIEW s30r1_view_ui.observed_definer
    AS SELECT id, label FROM s30r1_view_ui.private_sample;
GRANT SELECT ON s30r1_view_ui.sample TO 's30r1_limited'@'127.0.0.1';
GRANT SELECT, SHOW VIEW ON s30r1_view_ui.observed_definer TO 's30r1_limited'@'127.0.0.1';
GRANT LOCK TABLES ON s30r1_view_ui.* TO 's30r1_limited'@'127.0.0.1';
-- Same function name, different native resolution. This routine only returns a constant.
CREATE FUNCTION s30r1_view_ui.`count` (n INT) RETURNS INT DETERMINISTIC NO SQL RETURN 914;
GRANT EXECUTE ON FUNCTION s30r1_view_ui.`count` TO 's30r1_view_ui'@'127.0.0.1';
