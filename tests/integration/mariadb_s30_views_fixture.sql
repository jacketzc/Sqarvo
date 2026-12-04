-- Apply only to the isolated loopback MariaDB test instance.
CREATE DATABASE s30_schema_rpc;
CREATE USER 's30_view_writer'@'127.0.0.1';
GRANT SELECT, SHOW VIEW, CREATE VIEW, DROP ON s30_schema_rpc.* TO 's30_view_writer'@'127.0.0.1';
CREATE USER 's30_view_reader'@'127.0.0.1';
GRANT SELECT, SHOW VIEW ON s30_schema_rpc.* TO 's30_view_reader'@'127.0.0.1';
CREATE TABLE s30_schema_rpc.source (id INTEGER PRIMARY KEY, qty INTEGER);
INSERT INTO s30_schema_rpc.source VALUES (17, 9);
