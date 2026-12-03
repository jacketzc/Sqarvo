-- Load only in a disposable, loopback-bound MariaDB test instance.
CREATE DATABASE s26_schema_driver;
CREATE DATABASE s26_schema_rpc;
CREATE USER 's26_schema_fixture'@'127.0.0.1';
GRANT ALL ON s26_schema_driver.* TO 's26_schema_fixture'@'127.0.0.1';
GRANT ALL ON s26_schema_rpc.* TO 's26_schema_fixture'@'127.0.0.1';
CREATE USER 's26_schema_limited'@'127.0.0.1';
GRANT SELECT ON s26_schema_driver.* TO 's26_schema_limited'@'127.0.0.1';
GRANT SELECT ON s26_schema_rpc.* TO 's26_schema_limited'@'127.0.0.1';
