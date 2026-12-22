"""Exercise the public CLI against disposable, synthetic databases only."""

import sqlite3
import subprocess
import sys
import unittest
from contextlib import closing
from datetime import datetime
from pathlib import Path
from tempfile import TemporaryDirectory

HERE = Path(__file__).resolve().parent
COUNTS = {
    "customers": 500, "products": 200, "categories": 12, "orders": 10000,
    "order_items": 30000, "payments": 9500, "warehouses": 5, "inventory": 1000,
}


def generate(path, *, check=True):
    return subprocess.run([sys.executable, HERE / "generate.py", path],
                          check=check, capture_output=True, text=True)


class CommerceTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        directory = TemporaryDirectory(dir=HERE)
        cls.addClassCleanup(directory.cleanup)
        cls.path = Path(directory.name) / "Northwind Commerce.sqlite"
        generate(cls.path)
        cls.db = sqlite3.connect(cls.path.as_uri() + "?mode=ro", uri=True)
        cls.addClassCleanup(cls.db.close)

    def test_schema_and_counts(self):
        db = self.db
        self.assertEqual(db.execute("PRAGMA integrity_check").fetchall(), [("ok",)])
        self.assertEqual(db.execute("PRAGMA foreign_key_check").fetchall(), [])
        tables = db.execute("SELECT name FROM sqlite_master WHERE type='table'")
        self.assertEqual({name for name, in tables}, set(COUNTS))
        for table, expected in COUNTS.items():
            with self.subTest(table=table):
                self.assertEqual(db.execute(f"SELECT count(*) FROM {table}").fetchone()[0],
                                 expected)
                for column in db.execute(f"PRAGMA table_info({table})"):
                    self.assertRegex(column[1], r"^[a-z][a-z0-9_]*$")
        self.assertEqual(db.execute("SELECT count(DISTINCT id) FROM orders").fetchone(),
                         (10000,))
        self.assertIsNone(db.execute("""
            SELECT 1 FROM warehouses CROSS JOIN products
            LEFT JOIN inventory ON warehouse_id = warehouses.id AND product_id = products.id
            WHERE inventory.product_id IS NULL
        """).fetchone())

    def test_amounts_and_payments(self):
        self.assertIsNone(self.db.execute("""
            SELECT o.id FROM orders o
            LEFT JOIN order_items i ON i.order_id = o.id
            LEFT JOIN products pr ON pr.id = i.product_id
            LEFT JOIN payments p ON p.order_id = o.id
            GROUP BY o.id
            HAVING count(i.product_id) NOT BETWEEN 1 AND 5
                OR min(i.quantity) < 1 OR min(i.unit_price_cents) < 1
                OR max(i.unit_price_cents != pr.price_cents)
                OR sum(i.quantity * i.unit_price_cents) != o.total_cents
                OR (p.id IS NULL) != (o.status IN ('cancelled', 'pending'))
                OR p.amount_cents != o.total_cents
        """).fetchone())

    def test_dates_and_nulls(self):
        counts = dict(self.db.execute("SELECT status, count(*) FROM orders GROUP BY status"))
        self.assertEqual(set(counts), {"pending", "cancelled", "paid", "shipped", "delivered"})
        self.assertEqual(counts["pending"], 10)
        self.assertEqual(counts["cancelled"], 490)
        self.assertEqual(self.db.execute("SELECT count(email) FROM customers").fetchone(), (428,))
        previous = datetime(2024, 12, 31)
        snapshot = datetime(2026, 12, 1)
        for status, ordered, paid, shipped in self.db.execute("""
            SELECT status, ordered_at, paid_at, shipped_at FROM orders o
            LEFT JOIN payments p ON p.order_id = o.id ORDER BY o.id
        """):
            self.assertEqual(paid is None, status in ("pending", "cancelled"))
            self.assertEqual(shipped is None, status not in ("shipped", "delivered"))
            ordered = datetime.fromisoformat(ordered)
            self.assertLess(previous, ordered)
            self.assertLess(ordered, snapshot)
            previous = ordered
            if paid:
                paid = datetime.fromisoformat(paid)
                self.assertLess(ordered, paid)
                self.assertLess(paid, snapshot)
            if shipped:
                shipped = datetime.fromisoformat(shipped)
                self.assertLess(paid, shipped)
                self.assertLess(shipped, snapshot)

    def test_queries(self):
        queries = (HERE / "queries.sql").read_text(encoding="utf-8").split(";")
        recent, monthly, restock, pending = [
            self.db.execute(sql).fetchall() for sql in queries if sql.strip()
        ]
        self.assertEqual([row[0] for row in recent], list(range(10000, 9975, -1)))
        self.assertEqual([row[3] for row in recent], [
            amount for amount, in self.db.execute(
                "SELECT total_cents FROM orders ORDER BY ordered_at DESC, id DESC LIMIT 25")
        ])
        self.assertTrue(restock)
        self.assertTrue(all(0 <= row[-1] < 15 for row in restock))
        self.assertEqual(len(pending), 10)
        total = self.db.execute("SELECT sum(amount_cents) FROM payments").fetchone()[0]
        self.assertEqual(sum(int(row[-1].replace(".", "")) for row in monthly), total)

    def test_repeatable(self):
        other = self.path.with_name("another.sqlite")
        generate(other)
        with closing(sqlite3.connect(other)) as db:
            self.assertEqual(list(db.iterdump()), list(self.db.iterdump()))

    def test_does_not_overwrite(self):
        for suffix in ("", "-wal", "-shm", "-journal"):
            with self.subTest(suffix=suffix):
                path = self.path.with_name(f"existing{suffix}.sqlite")
                existing = Path(str(path) + suffix)
                existing.write_bytes(b"preserve")
                result = generate(path, check=False)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("new output path", result.stderr)
                self.assertEqual(existing.read_bytes(), b"preserve")
                if suffix:
                    self.assertFalse(path.exists())


if __name__ == "__main__":
    unittest.main()
