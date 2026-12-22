-- Recent orders
SELECT o.id, c.name AS customer, o.status,
       printf('%.2f', o.total_cents / 100.0) AS total_usd,
       o.ordered_at, o.shipped_at
FROM orders AS o
JOIN customers AS c ON c.id = o.customer_id
ORDER BY o.ordered_at DESC, o.id DESC
LIMIT 25;

-- Monthly sales by category
SELECT substr(p.paid_at, 1, 7) AS month, c.name AS category,
       count(DISTINCT p.order_id) AS orders,
       sum(i.quantity) AS units,
       printf('%.2f', sum(i.quantity * i.unit_price_cents) / 100.0) AS sales_usd
FROM payments AS p
JOIN order_items AS i ON i.order_id = p.order_id
JOIN products AS pr ON pr.id = i.product_id
JOIN categories AS c ON c.id = pr.category_id
GROUP BY month, c.id
ORDER BY month DESC, units DESC, c.name;

-- Restock list
SELECT w.name AS warehouse, p.sku, p.name AS product, i.quantity
FROM inventory AS i
JOIN warehouses AS w ON w.id = i.warehouse_id
JOIN products AS p ON p.id = i.product_id
WHERE i.quantity < 15
ORDER BY i.quantity, w.name, p.sku;

-- Awaiting payment
SELECT o.id, c.name AS customer, o.ordered_at, o.total_cents
FROM orders AS o
JOIN customers AS c ON c.id = o.customer_id
WHERE o.status = 'pending'
ORDER BY o.ordered_at, o.id;
