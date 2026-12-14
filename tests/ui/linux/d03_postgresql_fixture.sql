\set ON_ERROR_STOP on

\if :primary
CREATE SCHEMA d03_primary_schema;
CREATE SCHEMA d03_alternate_schema;
CREATE TABLE d03_primary_schema.d03_same(id integer PRIMARY KEY, payload text NOT NULL);
CREATE TABLE d03_alternate_schema.d03_same(id integer PRIMARY KEY, payload text NOT NULL);
INSERT INTO d03_primary_schema.d03_same VALUES (1, 'primary-schema');
INSERT INTO d03_alternate_schema.d03_same VALUES (1, 'alternate-schema');
\else
CREATE SCHEMA d03_peer_schema;
CREATE TABLE d03_peer_schema.d03_same(id integer PRIMARY KEY, payload text NOT NULL, peer_only integer);
INSERT INTO d03_peer_schema.d03_same(id, payload) VALUES (1, 'peer-schema');
CREATE VIEW d03_peer_schema.d03_view AS
SELECT id, 'peer-view'::text AS payload FROM d03_peer_schema.d03_same;
CREATE MATERIALIZED VIEW d03_peer_schema.d03_materialized AS SELECT 42 AS physical_peer;
\endif
