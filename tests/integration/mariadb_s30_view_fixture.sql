CREATE DATABASE s30_view_ui CHARACTER SET utf8mb4 COLLATE utf8mb4_general_ci;
CREATE USER 's30_view_ui'@'127.0.0.1' IDENTIFIED BY 's30_view_fixture_only';
GRANT SELECT, CREATE VIEW, SHOW VIEW ON s30_view_ui.* TO 's30_view_ui'@'127.0.0.1';
CREATE TABLE s30_view_ui.sample (id INT NOT NULL PRIMARY KEY) ENGINE=InnoDB;
INSERT INTO s30_view_ui.sample VALUES (7);
CREATE SQL SECURITY INVOKER VIEW s30_view_ui.s30_present AS SELECT id FROM s30_view_ui.sample;
