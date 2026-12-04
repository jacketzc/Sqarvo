-- Use a fresh test-only instance bound to 127.0.0.1, with TLS disabled for the proxy.
CREATE DATABASE s29_recovery;
CREATE USER 's29_recovery'@'127.0.0.1' IDENTIFIED BY 's29_fixture_only';
GRANT SELECT, CREATE, ALTER, DROP, CREATE VIEW, SHOW VIEW ON s29_recovery.* TO 's29_recovery'@'127.0.0.1';
CREATE TABLE s29_recovery.recovery_seed (id INT PRIMARY KEY) ENGINE=InnoDB;
INSERT INTO s29_recovery.recovery_seed VALUES (7);

-- Separate synthetic schema for a batch whose second target changes after preview.
CREATE DATABASE s29_partial;
CREATE USER 's29_partial_writer'@'127.0.0.1' IDENTIFIED BY 's29_fixture_only';
GRANT SELECT, SHOW VIEW, TRIGGER, EVENT, PROCESS ON *.* TO 's29_partial_writer'@'127.0.0.1';
GRANT LOCK TABLES ON mysql.* TO 's29_partial_writer'@'127.0.0.1';
GRANT DROP, LOCK TABLES ON s29_partial.* TO 's29_partial_writer'@'127.0.0.1';
CREATE TABLE s29_partial.partial_first (id INT PRIMARY KEY) ENGINE=InnoDB;
CREATE TABLE s29_partial.partial_second (id INT PRIMARY KEY) ENGINE=InnoDB;
CREATE TABLE s29_partial.keep_table (id INT PRIMARY KEY) ENGINE=InnoDB;
INSERT INTO s29_partial.partial_second VALUES (23);
INSERT INTO s29_partial.keep_table VALUES (47);
