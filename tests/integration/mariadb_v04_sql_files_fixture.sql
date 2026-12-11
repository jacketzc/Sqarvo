CREATE DATABASE sqarvo_v04_source;
CREATE DATABASE sqarvo_v04_restore;
CREATE DATABASE sqarvo_v04_ephemeral;
CREATE USER 'v04_fixture'@'127.0.0.1' IDENTIFIED BY 'v04_synthetic_fixture_only';
GRANT SELECT ON sqarvo_v04_source.* TO 'v04_fixture'@'127.0.0.1';
GRANT CREATE, INSERT, SELECT ON sqarvo_v04_restore.* TO 'v04_fixture'@'127.0.0.1';

USE sqarvo_v04_source;
CREATE TABLE export_sample(id INT PRIMARY KEY, payload VARCHAR(64) NOT NULL) ENGINE=InnoDB;
INSERT INTO export_sample VALUES
    (1, 'quoted ; delimiter'), (2, 'it''s a sample'), (3, '数据库');

USE sqarvo_v04_restore;
CREATE TABLE settlement_probe(id INT PRIMARY KEY) ENGINE=InnoDB;
DELIMITER //
CREATE PROCEDURE v04_result_sets()
BEGIN
    SELECT 'first' AS procedure_result;
    SELECT 'second' AS procedure_result;
END//
DELIMITER ;
GRANT EXECUTE ON PROCEDURE sqarvo_v04_restore.v04_result_sets TO 'v04_fixture'@'127.0.0.1';

GRANT INSERT ON sqarvo_v04_ephemeral.* TO 'v04_fixture'@'127.0.0.1';
