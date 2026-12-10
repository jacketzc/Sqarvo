-- Load on a disposable loopback MariaDB instance initialized with the sqarvo_test account.
USE sqarvo_test;
CREATE DATABASE IF NOT EXISTS sqarvo_test_b;
GRANT ALL ON sqarvo_test_b.* TO 'sqarvo_test'@'%';
CREATE TABLE IF NOT EXISTS sqarvo_test.customers (
    id INT PRIMARY KEY, name VARCHAR(80) NOT NULL, status VARCHAR(20) DEFAULT 'active'
) COMMENT 'Phase 4 synthetic primary catalog';
CREATE TABLE IF NOT EXISTS sqarvo_test_b.customers (
    id INT PRIMARY KEY, peer_only VARCHAR(80) NOT NULL
) COMMENT 'Phase 4 synthetic peer catalog';
INSERT INTO sqarvo_test.customers
    SELECT seq, CONCAT('MariaDB demo ', seq), 'active' FROM seq_1_to_520;
INSERT INTO sqarvo_test_b.customers VALUES (1, 'MariaDB B only');
CREATE TABLE sqarvo_test.orders (
    id INT PRIMARY KEY,
    customer_id INT NOT NULL,
    amount DECIMAL(10,2) NOT NULL,
    CONSTRAINT fk_customer FOREIGN KEY (customer_id) REFERENCES sqarvo_test.customers(id)
);
INSERT INTO sqarvo_test.orders VALUES (1, 1, 19.95), (2, 2, 49.50);
CREATE SQL SECURITY INVOKER VIEW sqarvo_test.active_customers AS
    SELECT id, name FROM sqarvo_test.customers WHERE status = 'active';
