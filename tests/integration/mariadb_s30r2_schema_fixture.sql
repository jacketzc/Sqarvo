-- Load after mariadb_s26_schema_fixture.sql on the disposable loopback instance.
CREATE USER 's30r2_schema_writer'@'127.0.0.1';
GRANT SELECT, CREATE, DROP, INDEX, LOCK TABLES ON s26_schema_rpc.*
    TO 's30r2_schema_writer'@'127.0.0.1';
GRANT PROCESS ON *.* TO 's30r2_schema_writer'@'127.0.0.1';
