CREATE DATABASE sqarvo_q1_export_gui;
CREATE DATABASE sqarvo_q1_export_replay;
CREATE USER 'q1_export_gui'@'127.0.0.1' IDENTIFIED BY 'q1_export_fixture_only';
GRANT SELECT ON sqarvo_q1_export_gui.* TO 'q1_export_gui'@'127.0.0.1';

USE sqarvo_q1_export_gui;
CREATE TABLE export_keyed(id INT PRIMARY KEY, payload VARCHAR(64) NOT NULL) ENGINE=InnoDB;
INSERT INTO export_keyed SELECT seq, CONCAT('fixture ', seq) FROM seq_1_to_1102;
CREATE TABLE export_no_key ENGINE=InnoDB AS SELECT * FROM export_keyed;
