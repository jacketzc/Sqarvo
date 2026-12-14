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
