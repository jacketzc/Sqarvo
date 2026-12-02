-- Load with a local administrator on a fresh disposable MariaDB instance.
CREATE DATABASE s25_review;
CREATE DATABASE s25_peer;
CREATE USER 's25_owner'@'127.0.0.1' IDENTIFIED BY 's25_test_only';
CREATE USER 's25_limited'@'127.0.0.1' IDENTIFIED BY 's25_test_only';
GRANT ALL ON s25_review.* TO 's25_owner'@'127.0.0.1';
GRANT ALL ON s25_peer.* TO 's25_owner'@'127.0.0.1';
GRANT SELECT ON s25_review.* TO 's25_limited'@'127.0.0.1';

USE s25_review;
CREATE TABLE s25_items(id INT PRIMARY KEY, value VARCHAR(48) NOT NULL);
INSERT INTO s25_items VALUES (1, 'sample'), (2, 'review');
CREATE VIEW s25_summary AS SELECT id, value FROM s25_items;
CREATE TABLE s25_disposable(id INT PRIMARY KEY);
CREATE DEFINER='s25_owner'@'127.0.0.1' TRIGGER s25_check
  BEFORE INSERT ON s25_disposable FOR EACH ROW SET NEW.id = NEW.id + 1;
CREATE DEFINER='s25_owner'@'127.0.0.1' FUNCTION s25_check()
  RETURNS INT DETERMINISTIC RETURN 29;
CREATE DEFINER='s25_owner'@'127.0.0.1' PROCEDURE s25_check() SELECT 31;
GRANT EXECUTE ON FUNCTION s25_review.s25_check TO 's25_limited'@'127.0.0.1';
GRANT EXECUTE ON PROCEDURE s25_review.s25_check TO 's25_limited'@'127.0.0.1';

USE s25_peer;
CREATE TABLE s25_items(id INT PRIMARY KEY);
CREATE DEFINER='s25_owner'@'127.0.0.1' FUNCTION s25_check()
  RETURNS INT DETERMINISTIC RETURN 59;

-- A long catalog name drives the real narrow-window category overflow.
CREATE DATABASE `s25_peer_窄窗复核窄窗复核窄窗复核窄窗复核窄窗复核窄窗复核窄窗复核窄窗复核窄窗复核窄窗复核窄窗复核窄窗复核`;
GRANT ALL ON `s25_peer_窄窗复核窄窗复核窄窗复核窄窗复核窄窗复核窄窗复核窄窗复核窄窗复核窄窗复核窄窗复核窄窗复核窄窗复核`.* TO 's25_owner'@'127.0.0.1';
CREATE DEFINER='s25_owner'@'127.0.0.1' FUNCTION `s25_peer_窄窗复核窄窗复核窄窗复核窄窗复核窄窗复核窄窗复核窄窗复核窄窗复核窄窗复核窄窗复核窄窗复核窄窗复核`.s25_check()
  RETURNS INT DETERMINISTIC RETURN 59;
