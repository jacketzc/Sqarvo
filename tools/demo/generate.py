#!/usr/bin/env python3
"""Create a fresh, deterministic Northwind Commerce SQLite demo."""

import argparse
import os
import random
import sqlite3
from contextlib import closing
from datetime import datetime, timedelta
from pathlib import Path
from tempfile import TemporaryDirectory

SEED = 20261221
AS_OF = datetime(2026, 12, 1)
CITIES = ("Portland", "Austin", "Chicago", "Boston", "Denver")
CATALOG = (
    ("Coffee", "Espresso", "House Blend", "Cold Brew"),
    ("Tea", "Earl Grey", "Jasmine Tea", "Oolong"),
    ("Bakery", "Rye Loaf", "Brioche", "Oat Bread"),
    ("Spices", "Paprika", "Cinnamon", "Cumin"),
    ("Preserves", "Fig Jam", "Marmalade", "Plum Jam"),
    ("Pasta", "Fusilli", "Linguine", "Penne"),
    ("Grains", "Wild Rice", "Barley", "Quinoa"),
    ("Snacks", "Rice Cakes", "Pretzels", "Trail Mix"),
    ("Oils", "Olive Oil", "Walnut Oil", "Sesame Oil"),
    ("Confections", "Truffles", "Caramels", "Nougat"),
    ("Sauces", "Pesto", "Salsa", "Chili Sauce"),
    ("Dried Fruit", "Apricots", "Cranberries", "Dates"),
)
BRANDS = ("Clover", "Summit", "Willow", "Orchard", "Cedar", "Alpine")
DISTRICTS = ("Harbor", "Grove", "Hill", "Valley", "Lake", "River", "Park",
             "Field", "Bay", "Creek")
STORES = ("Market", "Deli", "Foods", "Cafe", "Grocers", "Kitchen",
          "Pantry", "Provisions", "Bistro", "Bakery")

SCHEMA = """
CREATE TABLE customers (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    city TEXT NOT NULL,
    email TEXT UNIQUE
);
CREATE TABLE categories (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE
);
CREATE TABLE products (
    id INTEGER PRIMARY KEY,
    sku TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL UNIQUE,
    category_id INTEGER NOT NULL REFERENCES categories(id),
    price_cents INTEGER NOT NULL CHECK (price_cents > 0)
);
CREATE TABLE warehouses (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    city TEXT NOT NULL
);
CREATE TABLE inventory (
    warehouse_id INTEGER NOT NULL REFERENCES warehouses(id),
    product_id INTEGER NOT NULL REFERENCES products(id),
    quantity INTEGER NOT NULL CHECK (quantity >= 0),
    PRIMARY KEY (warehouse_id, product_id)
);
CREATE TABLE orders (
    id INTEGER PRIMARY KEY,
    customer_id INTEGER NOT NULL REFERENCES customers(id),
    ordered_at TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('pending','cancelled','paid','shipped','delivered')),
    total_cents INTEGER NOT NULL CHECK (total_cents > 0),
    warehouse_id INTEGER NOT NULL REFERENCES warehouses(id),
    shipped_at TEXT,
    CHECK ((status IN ('shipped','delivered')) = (shipped_at IS NOT NULL)),
    CHECK (shipped_at >= ordered_at)
);
CREATE INDEX orders_by_customer ON orders(customer_id, ordered_at);
CREATE INDEX orders_by_status ON orders(status, ordered_at);
CREATE TABLE order_items (
    order_id INTEGER NOT NULL REFERENCES orders(id),
    product_id INTEGER NOT NULL REFERENCES products(id),
    quantity INTEGER NOT NULL CHECK (quantity > 0),
    unit_price_cents INTEGER NOT NULL CHECK (unit_price_cents > 0),
    PRIMARY KEY (order_id, product_id)
);
CREATE TABLE payments (
    id INTEGER PRIMARY KEY,
    order_id INTEGER NOT NULL UNIQUE REFERENCES orders(id),
    paid_at TEXT NOT NULL,
    method TEXT NOT NULL,
    amount_cents INTEGER NOT NULL CHECK (amount_cents > 0)
);
"""


def populate(db):
    rng = random.Random(SEED)
    db.execute("PRAGMA foreign_keys = ON")
    db.executescript(SCHEMA)
    for i in range(500):
        city = CITIES[i // 100]
        name = f"{city} {DISTRICTS[i // 10 % 10]} {STORES[i % 10]}"
        email = f"shop{i + 1:03}@example.invalid" if i % 7 else None
        db.execute("INSERT INTO customers VALUES (?, ?, ?, ?)", (i + 1, name, city, email))

    for category_id, (category, *_) in enumerate(CATALOG, 1):
        db.execute("INSERT INTO categories VALUES (?, ?)", (category_id, category))

    prices = {}
    for i in range(200):
        variant, category = divmod(i, len(CATALOG))
        name = f"{BRANDS[variant // 3]} {CATALOG[category][1 + variant % 3]}"
        prices[i + 1] = rng.randint(2, 48) * 100 + rng.choice((0, 25, 50, 95))
        db.execute("INSERT INTO products VALUES (?, ?, ?, ?, ?)",
                   (i + 1, f"NW-{i + 1:04}", name, category + 1, prices[i + 1]))

    for warehouse_id, city in enumerate(CITIES, 1):
        db.execute("INSERT INTO warehouses VALUES (?, ?, ?)", (warehouse_id, f"{city} Hub", city))
        db.executemany("INSERT INTO inventory VALUES (?, ?, ?)",
                       ((warehouse_id, p, rng.randint(0, 400)) for p in prices))

    # Shuffling a balanced set gives exactly 30,000 distinct order lines.
    sizes = [1, 2, 3, 4, 5] * 2000
    rng.shuffle(sizes)
    cancelled = set(rng.sample(range(1, 9951), 490))
    pending = set(rng.sample(range(9971, 10001), 10))
    product_ids = list(prices)
    for order_id, size in enumerate(sizes, 1):
        items = [(order_id, p, rng.randint(1, 6), prices[p])
                 for p in rng.sample(product_ids, size)]
        total = sum(quantity * price for _, _, quantity, price in items)
        # Chronological IDs, with all payment times before the snapshot.
        age = timedelta(minutes=(10000 - order_id) * 100 + rng.randint(30, 99))
        ordered = AS_OF - age
        paid = ordered + timedelta(minutes=rng.randint(1, 25))
        shipped = None
        if order_id in pending:
            status = "pending"
        elif order_id in cancelled:
            status = "cancelled"
        elif age < timedelta(days=1):
            status = "paid"
        else:
            shipped = (paid + timedelta(hours=rng.randint(2, 20))).isoformat(" ")
            status = "shipped" if age < timedelta(days=5) else "delivered"

        db.execute("INSERT INTO orders VALUES (?, ?, ?, ?, ?, ?, ?)",
                   (order_id, rng.randint(1, 500), ordered.isoformat(" "), status,
                    total, rng.randint(1, 5), shipped))
        db.executemany("INSERT INTO order_items VALUES (?, ?, ?, ?)", items)
        if status not in ("pending", "cancelled"):
            method = rng.choice(("Card", "Transfer", "Wallet"))
            db.execute("INSERT INTO payments (order_id, paid_at, method, amount_cents) "
                       "VALUES (?, ?, ?, ?)", (order_id, paid.isoformat(" "), method, total))


def generate(output):
    """Build privately and link the closed database without replacing a file."""
    for suffix in ("", "-wal", "-shm", "-journal"):
        if os.path.lexists(str(output) + suffix):
            raise FileExistsError
    with TemporaryDirectory(dir=output.parent) as directory:
        staged = Path(directory) / "commerce.sqlite"
        with closing(sqlite3.connect(staged)) as db, db:
            populate(db)
        os.link(staged, output)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path, metavar="OUTPUT.sqlite")
    try:
        generate(parser.parse_args().output)
    except FileExistsError:
        parser.error("choose a new output path without SQLite sidecar files")
    except OSError as error:
        parser.error(error.strerror)
    except sqlite3.Error as error:
        parser.error(str(error))
