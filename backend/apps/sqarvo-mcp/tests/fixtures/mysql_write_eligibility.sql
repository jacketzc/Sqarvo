-- MySQL 8.0/8.4 fixture for a fresh, disposable instance. Install as a
-- definer that can see triggers and foreign keys even in hidden schemas.
-- The MCP writer needs SELECT on the view and its own target privileges.
-- The writer must have no DDL or temporary table privileges. Other accounts
-- must not be able to change approved tables or add references to them.
CREATE DATABASE sqarvo_guard;

CREATE TABLE sqarvo_guard.mysql_approved_target (
    schema_name VARCHAR(64) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NOT NULL,
    table_name VARCHAR(64) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NOT NULL,
    PRIMARY KEY (schema_name, table_name)
) ENGINE=InnoDB;

-- A DBA approves only isolated targets after reviewing column defaults and
-- generated expressions. Stop and drain MCP writes before maintenance.
CREATE SQL SECURITY DEFINER VIEW sqarvo_guard.mysql_write_eligibility AS
SELECT approved.schema_name, approved.table_name,
       NOT EXISTS (
           SELECT 1 FROM information_schema.TRIGGERS AS t
           WHERE CAST(t.EVENT_OBJECT_SCHEMA AS BINARY) = CAST(approved.schema_name AS BINARY)
             AND CAST(t.EVENT_OBJECT_TABLE AS BINARY) = CAST(approved.table_name AS BINARY)
       ) AND NOT EXISTS (
           SELECT 1 FROM information_schema.KEY_COLUMN_USAGE AS k
           WHERE k.REFERENCED_TABLE_NAME IS NOT NULL
             AND ((CAST(k.TABLE_SCHEMA AS BINARY) = CAST(approved.schema_name AS BINARY)
                   AND CAST(k.TABLE_NAME AS BINARY) = CAST(approved.table_name AS BINARY))
                  OR (CAST(k.REFERENCED_TABLE_SCHEMA AS BINARY) = CAST(approved.schema_name AS BINARY)
                      AND CAST(k.REFERENCED_TABLE_NAME AS BINARY) = CAST(approved.table_name AS BINARY)))
       ) AS eligible
FROM sqarvo_guard.mysql_approved_target AS approved;
