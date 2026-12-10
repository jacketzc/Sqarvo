-- Use only in a disposable, loopback-only MariaDB fixture.
CREATE DATABASE q1_dispatch;
CREATE TABLE q1_dispatch.fixture_identity (marker VARCHAR(32) PRIMARY KEY) ENGINE=InnoDB;
INSERT INTO q1_dispatch.fixture_identity VALUES ('q1_dispatch_only');
CREATE TABLE q1_dispatch.insert_receipt (
    id INT AUTO_INCREMENT PRIMARY KEY,
    note VARCHAR(32) NOT NULL DEFAULT 'committed-once'
) ENGINE=InnoDB;
CREATE USER 'q1_dispatch_writer'@'127.0.0.1' IDENTIFIED BY 'q1_synthetic_dispatch_only';
GRANT SELECT, INSERT, CREATE ON q1_dispatch.* TO 'q1_dispatch_writer'@'127.0.0.1';
