-- Apply once after the d06-mysql UI fixture setup, on the disposable servers only.
-- The primary catalog is readable but the fixture account has DDL grants only on the peer.
GRANT PROCESS ON *.* TO 'd06_ui_fixture'@'%';
GRANT CREATE, ALTER, INDEX, LOCK TABLES, CREATE VIEW, SHOW VIEW, DROP
  ON d06_mysql_peer.* TO 'd06_ui_fixture'@'%';

CREATE TABLE d06_mysql_primary.d06_structure (
  id INT NOT NULL PRIMARY KEY,
  primary_marker VARCHAR(32) NOT NULL
) ENGINE=InnoDB;
CREATE TABLE d06_mysql_peer.d06_structure (
  id INT NOT NULL PRIMARY KEY,
  peer_marker VARCHAR(32) NOT NULL
) ENGINE=InnoDB;
INSERT INTO d06_mysql_primary.d06_structure VALUES (1, 'primary');
INSERT INTO d06_mysql_peer.d06_structure VALUES (1, 'peer');

CREATE TABLE d06_mysql_primary.d06_edit (
  id INT NOT NULL,
  tenant INT NOT NULL,
  payload VARCHAR(40) NOT NULL,
  PRIMARY KEY (id, tenant)
) ENGINE=InnoDB;
CREATE TABLE d06_mysql_peer.d06_edit LIKE d06_mysql_primary.d06_edit;
INSERT INTO d06_mysql_primary.d06_edit VALUES (1, 1, 'primary-edit');
INSERT INTO d06_mysql_peer.d06_edit VALUES (1, 1, 'peer-edit'), (1, 2, 'peer-other');

CREATE DATABASE d02_ui_revoked;
CREATE TABLE d02_ui_revoked.d06_structure (id INT PRIMARY KEY) ENGINE=InnoDB;
GRANT SELECT ON d02_ui_revoked.* TO 'd06_ui_fixture'@'%';

CREATE DATABASE d02_ui_view_revoked;
CREATE TABLE d02_ui_view_revoked.sample (id INT PRIMARY KEY) ENGINE=InnoDB;
CREATE SQL SECURITY INVOKER VIEW d02_ui_view_revoked.d02_initial_failure
  AS SELECT id FROM d02_ui_view_revoked.sample;
GRANT SELECT ON d02_ui_view_revoked.* TO 'd06_ui_fixture'@'%';
