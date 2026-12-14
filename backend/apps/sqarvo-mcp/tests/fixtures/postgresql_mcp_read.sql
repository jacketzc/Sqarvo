-- Run as the administrator of a fresh, disposable TLS test database only.
-- Apply this file in both the default and the alternate test database.
\set ON_ERROR_STOP on
BEGIN;
SELECT 'CREATE ROLE sqarvo_mcp_fixture_reader LOGIN'
WHERE NOT EXISTS (SELECT FROM pg_catalog.pg_roles WHERE rolname = 'sqarvo_mcp_fixture_reader')
\gexec
SELECT 'CREATE ROLE sqarvo_mcp_fixture_owner LOGIN'
WHERE NOT EXISTS (SELECT FROM pg_catalog.pg_roles WHERE rolname = 'sqarvo_mcp_fixture_owner')
\gexec
REVOKE TEMPORARY ON DATABASE :"DBNAME" FROM PUBLIC;
CREATE SCHEMA mcp_fixture;
CREATE TABLE mcp_fixture.samples (id integer PRIMARY KEY, payload text NOT NULL);
COMMENT ON COLUMN mcp_fixture.samples.id IS :'DBNAME';
INSERT INTO mcp_fixture.samples
SELECT id, pg_catalog.repeat('x', 700) FROM pg_catalog.generate_series(1, 4) AS id;
ALTER TABLE mcp_fixture.samples ENABLE ROW LEVEL SECURITY;
CREATE POLICY visible_rows ON mcp_fixture.samples FOR SELECT USING (id <= 3);
GRANT USAGE ON SCHEMA mcp_fixture TO sqarvo_mcp_fixture_reader, sqarvo_mcp_fixture_owner;
GRANT CREATE ON SCHEMA mcp_fixture TO sqarvo_mcp_fixture_owner;
ALTER TABLE mcp_fixture.samples OWNER TO sqarvo_mcp_fixture_owner;
REVOKE CREATE ON SCHEMA mcp_fixture FROM sqarvo_mcp_fixture_owner;
CREATE VIEW mcp_fixture.session_info AS
SELECT pg_catalog.pg_backend_pid() AS pid,
       pg_catalog.current_setting('server_version_num')::integer AS version_number,
       pg_catalog.current_setting('transaction_read_only') = 'on' AS read_only,
       pg_catalog.current_setting('standard_conforming_strings') = 'on' AS standard_strings,
       pg_catalog.current_setting('row_security') = 'on' AS row_security;
CREATE VIEW mcp_fixture.slow AS
SELECT 1 AS id FROM pg_catalog.pg_sleep(12);
CREATE VIEW mcp_fixture.slow_tail AS
SELECT id, CASE WHEN id < 25 THEN pg_catalog.repeat('x', 700)
                ELSE pg_catalog.pg_sleep(12)::text END AS payload
FROM pg_catalog.generate_series(1, 25) AS id;
GRANT SELECT ON mcp_fixture.samples, mcp_fixture.session_info, mcp_fixture.slow,
                mcp_fixture.slow_tail
TO sqarvo_mcp_fixture_reader;
ANALYZE mcp_fixture.samples;
CREATE SCHEMA " mcp metadata ";
CREATE TABLE " mcp metadata ".samples (ref integer REFERENCES mcp_fixture.samples (id));
GRANT USAGE ON SCHEMA " mcp metadata " TO sqarvo_mcp_fixture_reader;
GRANT SELECT ON " mcp metadata ".samples TO sqarvo_mcp_fixture_reader;
CREATE SCHEMA mcp_metadata_before_rename;
CREATE TABLE mcp_metadata_before_rename."  " (id integer);
ALTER SCHEMA mcp_metadata_before_rename RENAME TO " ";
CREATE SCHEMA mcp_metadata_before_rename;
GRANT USAGE ON SCHEMA " ", mcp_metadata_before_rename TO sqarvo_mcp_fixture_reader;
GRANT SELECT ON " "."  " TO sqarvo_mcp_fixture_reader;
COMMIT;
