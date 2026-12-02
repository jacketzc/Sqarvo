-- Load as the admin of a disposable integration fixture with the two test catalogs.
CREATE TABLE sqarvo_test.s6_orders (id INT PRIMARY KEY, owner VARCHAR(20));
CREATE TABLE sqarvo_test_b.s6_orders (id INT PRIMARY KEY, owner VARCHAR(20));
INSERT INTO sqarvo_test.s6_orders VALUES (1, 'primary-fixture');
INSERT INTO sqarvo_test_b.s6_orders VALUES (1, 'peer-fixture');

CREATE DATABASE sqarvo_s8_denied;
CREATE TABLE sqarvo_s8_denied.denied (id INT);
-- List the catalog name without granting access to its contents or switching into it.
CREATE USER 'sqarvo_ui_scope'@'%' IDENTIFIED BY 'sqarvo_ui_scope_test_only';
GRANT SHOW DATABASES ON *.* TO 'sqarvo_ui_scope'@'%';
GRANT SELECT ON sqarvo_test.* TO 'sqarvo_ui_scope'@'%';
GRANT SELECT ON sqarvo_test_b.* TO 'sqarvo_ui_scope'@'%';

CREATE TABLE sqarvo_test_b.s11_grid_types (
    id INT PRIMARY KEY,
    amount DECIMAL(30,10),
    booked DATE,
    payload JSON
);
INSERT INTO sqarvo_test_b.s11_grid_types
VALUES (1, 12345678901234567890.1234567890, '2025-02-03', '{"ok":true}');

-- MyISAM supplies a deterministic large TABLE_ROWS estimate for the pager.
CREATE TABLE sqarvo_test_b.s15_pager (id INT PRIMARY KEY, payload VARCHAR(24)) ENGINE=MyISAM;
INSERT INTO sqarvo_test_b.s15_pager
SELECT seq, CONCAT('pager-', seq) FROM seq_1_to_100510;

-- S24 tests the same object name in two catalogs with distinct batch metadata.
CREATE TABLE sqarvo_test.s24_sample (id INT PRIMARY KEY) ENGINE=InnoDB
    COMMENT='Primary S24 fixture';
CREATE TABLE sqarvo_test_b.s24_sample (id INT PRIMARY KEY) ENGINE=InnoDB
    COMMENT='Peer S24 fixture';
INSERT INTO sqarvo_test.s24_sample VALUES (1);
INSERT INTO sqarvo_test_b.s24_sample VALUES (1), (2);
CREATE VIEW sqarvo_test_b.s24_summary AS SELECT id FROM sqarvo_test_b.s24_sample;
