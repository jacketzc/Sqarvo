-- Load only into a fresh loopback MariaDB test instance.
CREATE DATABASE v02_reconnect;
CREATE USER 'v02_fixture'@'127.0.0.1' IDENTIFIED BY 'v02_fixture_only';
GRANT SELECT, UPDATE ON v02_reconnect.* TO 'v02_fixture'@'127.0.0.1';

CREATE TABLE v02_reconnect.reconnect_items (
    id INT NOT NULL PRIMARY KEY,
    qty INT NOT NULL
);
INSERT INTO v02_reconnect.reconnect_items VALUES (1, 10), (2, 20);
