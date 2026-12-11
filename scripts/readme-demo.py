#!/usr/bin/env python3
"""Start the private MariaDB/SQLite workspace used for the Linux README images."""

import argparse
from contextlib import ExitStack, closing, contextmanager
from datetime import datetime, timedelta
from hashlib import sha256
from itertools import product
import json
import os
import pwd
from pathlib import Path
import random
import re
import secrets
import shutil
import signal
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
import uuid


SCHEMA = """
CREATE DATABASE commerce;
CREATE DATABASE analytics;
USE commerce;
CREATE TABLE categories (
    id INT PRIMARY KEY, name VARCHAR(40) NOT NULL UNIQUE
);
CREATE TABLE customers (
    id INT PRIMARY KEY, name VARCHAR(60) NOT NULL,
    email VARCHAR(80) NOT NULL UNIQUE, region VARCHAR(24) NOT NULL
);
CREATE TABLE products (
    id INT PRIMARY KEY, category_id INT NOT NULL, sku VARCHAR(16) NOT NULL UNIQUE,
    name VARCHAR(64) NOT NULL, price DECIMAL(9,2) NOT NULL CHECK (price > 0),
    FOREIGN KEY (category_id) REFERENCES categories(id)
);
CREATE TABLE orders (
    id INT PRIMARY KEY,
    order_no VARCHAR(18) NOT NULL UNIQUE,
    customer_id INT NOT NULL,
    status VARCHAR(12) NOT NULL DEFAULT 'pending',
    total_amount DECIMAL(9,2) NOT NULL,
    currency CHAR(3) NOT NULL DEFAULT 'USD',
    created_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    KEY idx_orders_created (created_at),
    FOREIGN KEY (customer_id) REFERENCES customers(id)
);
CREATE TABLE order_items (
    order_id INT NOT NULL, line_no SMALLINT NOT NULL, product_id INT NOT NULL,
    quantity SMALLINT NOT NULL DEFAULT 1 CHECK (quantity > 0),
    unit_price DECIMAL(9,2) NOT NULL,
    PRIMARY KEY (order_id, line_no),
    FOREIGN KEY (order_id) REFERENCES orders(id),
    FOREIGN KEY (product_id) REFERENCES products(id)
);
CREATE TABLE payments (
    order_id INT PRIMARY KEY, method VARCHAR(16) NOT NULL,
    amount DECIMAL(9,2) NOT NULL, status VARCHAR(12) NOT NULL,
    FOREIGN KEY (order_id) REFERENCES orders(id)
);
CREATE TABLE shipments (
    order_id INT PRIMARY KEY, carrier VARCHAR(24) NOT NULL, shipped_at DATETIME NOT NULL,
    delivered_at DATETIME,
    FOREIGN KEY (order_id) REFERENCES orders(id)
);
CREATE TABLE inventory (
    product_id INT PRIMARY KEY, on_hand INT NOT NULL DEFAULT 0,
    reorder_point INT NOT NULL DEFAULT 10,
    FOREIGN KEY (product_id) REFERENCES products(id)
);
CREATE VIEW customer_summary AS
    SELECT c.id, c.name, COUNT(o.id) AS order_count, COALESCE(SUM(o.total_amount), 0) AS revenue
    FROM customers c LEFT JOIN orders o ON o.customer_id = c.id AND o.status = 'completed'
    GROUP BY c.id, c.name;
CREATE VIEW daily_sales AS
    SELECT DATE(created_at) AS sale_date, COUNT(*) AS orders, SUM(total_amount) AS revenue
    FROM orders WHERE status = 'completed' GROUP BY DATE(created_at);
CREATE VIEW order_details AS
    SELECT o.order_no, c.name AS customer, p.name AS product, i.quantity, i.unit_price
    FROM orders o JOIN customers c ON c.id = o.customer_id
    JOIN order_items i ON i.order_id = o.id JOIN products p ON p.id = i.product_id;
CREATE VIEW product_sales AS
    SELECT p.id, p.name, SUM(i.quantity) AS units, SUM(i.quantity * i.unit_price) AS revenue
    FROM products p JOIN order_items i ON p.id = i.product_id
    JOIN orders o ON o.id = i.order_id WHERE o.status = 'completed' GROUP BY p.id, p.name;
CREATE VIEW analytics.daily_sales AS SELECT * FROM commerce.daily_sales;
"""

CATALOG = {
    "Kitchen": ("Kettle", "Cutting Board"),
    "Desk": ("Desk Lamp", "Notebook"),
    "Travel": ("Packing Cube", "Day Pack"),
    "Garden": ("Planter", "Watering Can"),
    "Lighting": ("Lantern", "Reading Light"),
    "Bath": ("Bath Towel", "Soap Tray"),
    "Storage": ("Storage Bin", "Shelf Basket"),
    "Coffee": ("Coffee Dripper", "Travel Mug"),
    "Dining": ("Serving Bowl", "Dinner Plate"),
    "Textiles": ("Throw Blanket", "Cushion Cover"),
    "Outdoor": ("Picnic Mat", "Camp Stool"),
    "Stationery": ("Pen Set", "Weekly Planner"),
}


def money(cents):
    return f"{cents // 100}.{cents % 100:02d}"


def sql_value(value):
    if value is None:
        return "NULL"
    if isinstance(value, str):
        return "'" + value.replace("'", "''") + "'"
    return str(value)


def insert(table, rows):
    values = ",\n".join("(" + ", ".join(map(sql_value, row)) + ")" for row in rows)
    return f"INSERT INTO {table} VALUES\n{values};\n"


def commerce_sql():
    rng = random.Random(20261115)
    categories = list(enumerate(CATALOG, 1))
    names = list(product(
        "Alden Arden Avery Briar Ellis Ember Finley Harlow Hollis Indigo Iris Jules Lane Morgan Quinn Rowan Sage Tatum Wren Zephyr".split(),
        "Ashford Baywood Brookmere Crestwood Dawnridge Elmwick Fairvale Ferncroft Foxbriar Glenvale Moonridge Mossbank Oakmere Pinevale Springholt".split(),
    ))
    rng.shuffle(names)
    customers = [
        (i, f"{first} {last}", f"{first.lower()}.{last.lower()}@example.com",
         rng.choice(("Northeast", "Midwest", "South", "West")))
        for i, (first, last) in enumerate(names[:300], 1)
    ]
    products, prices, inventory = [], {}, []
    for category_id, category in categories:
        for finish, item in product(("Slate", "Sand", "Fern", "Ivory", "Ink"), CATALOG[category]):
            item_id = len(products) + 1
            cents = rng.randrange(9, 180) * 100 + rng.choice((0, 50, 90, 95))
            prices[item_id] = cents
            products.append((item_id, category_id, f"SKU-{item_id:04d}", f"{finish} {item}", money(cents)))
            inventory.append((item_id, rng.randrange(0, 180), rng.choice((10, 15, 25))))

    orders, items, payments, shipments = [], [], [], []
    statuses = (["completed"] * 740 + ["shipped"] * 260 + ["processing"] * 150
                + ["pending"] * 85 + ["cancelled"] * 45)
    rng.shuffle(statuses)
    created = datetime(2026, 11, 15, 10, 32, 8)
    for order_id, status in enumerate(statuses, 10248):
        customer = rng.randrange(1, 301)
        total = 0
        item_count = rng.choices((1, 2, 3, 4, 5), weights=(26, 34, 25, 10, 5))[0]
        for line, item_id in enumerate(rng.sample(list(prices), item_count), 1):
            quantity = rng.choices((1, 2, 3), weights=(85, 12, 3))[0]
            items.append((order_id, line, item_id, quantity, money(prices[item_id])))
            total += quantity * prices[item_id]
        orders.append((order_id, f"ORD-2026-{order_id}", customer, status, money(total), "USD",
                       created.isoformat(" ")))
        payment_status = {"pending": "pending", "cancelled": "voided"}.get(status, "captured")
        payments.append((order_id, rng.choice(("card", "wallet", "bank transfer")), money(total), payment_status))
        if status in ("completed", "shipped"):
            sent = created + timedelta(hours=rng.randrange(6, 49))
            delivered = sent + timedelta(days=rng.randrange(1, 6)) if status == "completed" else None
            shipments.append((order_id, rng.choice(("Parcel Express", "Ground Parcel", "Air Parcel")),
                              sent.isoformat(" "), delivered and delivered.isoformat(" ")))
        created += timedelta(seconds=rng.randrange(60, 1800))

    return SCHEMA + "START TRANSACTION;\n" + "".join(insert(*entry) for entry in (
        ("categories", categories), ("customers", customers), ("products", products),
        ("orders", orders), ("order_items", items), ("payments", payments),
        ("shipments", shipments), ("inventory", inventory),
    )) + "COMMIT;\n"


@contextmanager
def service(args, env, log, **kwargs):
    with log.open("wb") as output:
        proc = subprocess.Popen(args, env=env, stdout=output, stderr=output,
                                start_new_session=True, **kwargs)
        try:
            yield proc
        finally:
            # Stop descendants too, including the frontend's backend and D-Bus activations.
            try:
                os.killpg(proc.pid, signal.SIGTERM)
                proc.wait(timeout=5)
            except ProcessLookupError:
                pass
            except subprocess.TimeoutExpired:
                pass
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            proc.wait()


def ready(proc, check, description):
    for _ in range(150):
        if proc.poll() is not None:
            break
        if check():
            return
        time.sleep(0.1)
    raise RuntimeError(f"{description} failed to start")


def succeeds(args, env):
    return subprocess.run(args, env=env, stdout=subprocess.DEVNULL,
                          stderr=subprocess.DEVNULL, timeout=3).returncode == 0


def start_database(stack, run, env, basedir):
    datadir = run / "mariadb"
    sock = run / "maria.sock"
    admin = pwd.getpwuid(os.getuid()).pw_name
    subprocess.run([
        basedir / "bin/mariadb-install-db", "--no-defaults", f"--basedir={basedir}",
        f"--datadir={datadir}", "--skip-test-db", "--skip-name-resolve",
        "--auth-root-authentication-method=socket", f"--auth-root-socket-user={admin}",
        f"--socket={sock}",
    ], env=env, check=True, stdout=subprocess.DEVNULL, timeout=45)
    with socket.socket() as port_reservation:
        port_reservation.bind(("127.0.0.1", 0))
        port = port_reservation.getsockname()[1]
    server = stack.enter_context(service([
        basedir / "sbin/mariadbd", "--no-defaults", f"--basedir={basedir}",
        f"--datadir={datadir}", f"--socket={sock}", f"--pid-file={run / 'maria.pid'}",
        "--bind-address=127.0.0.1", f"--port={port}", "--skip-name-resolve",
        "--skip-log-bin", "--innodb-buffer-pool-size=48M",
    ], env, run / "maria.log"))
    cli = [basedir / "bin/mariadb", "--no-defaults", "--protocol=socket", f"--socket={sock}",
           f"--user={admin}", "--batch", "--skip-column-names"]
    ready(server, lambda: succeeds([*cli, "-e", "SELECT 1"], env), "private MariaDB")
    actual = subprocess.check_output([*cli, "-e", "SELECT @@bind_address, @@port, VERSION()"],
                                     env=env, text=True, timeout=5).strip().split("\t")
    if actual[:2] != ["127.0.0.1", str(port)]:
        raise RuntimeError("unexpected MariaDB listener")
    password = secrets.token_hex(24)
    seed = commerce_sql()
    grants = f"""
CREATE USER 'showcase'@'127.0.0.1' IDENTIFIED BY '{password}';
GRANT SELECT, SHOW VIEW ON commerce.* TO 'showcase'@'127.0.0.1';
GRANT SELECT, SHOW VIEW ON analytics.* TO 'showcase'@'127.0.0.1';
"""
    subprocess.run(cli, env=env, input=seed + grants, text=True, check=True, timeout=30,
                   stderr=subprocess.DEVNULL)
    tables = ("categories", "customers", "products", "orders", "order_items",
              "payments", "shipments", "inventory")
    count_query = " UNION ALL ".join(f"SELECT '{table}', COUNT(*) FROM commerce.{table}"
                                    for table in tables)
    counts = subprocess.check_output([*cli, "-e", count_query], env=env, text=True, timeout=5)
    print(f"MariaDB {actual[2]}, loopback 127.0.0.1:{port}, verified via private socket.")
    print(counts.strip())
    print(f"Seed SQL SHA-256 {sha256(seed.encode()).hexdigest()}")
    return port, password


def start_display(stack, run, env):
    cookie = secrets.token_hex(16)
    server_auth = run / "server.auth"
    server_auth.touch()
    Path(env["XAUTHORITY"]).touch()
    subprocess.run(["xauth", "-f", server_auth, "add", ":0", "MIT-MAGIC-COOKIE-1", cookie],
                   env=env, check=True)
    display_file = run / "display"
    with display_file.open("wb") as display_fd:
        xvfb = stack.enter_context(service(
            ["Xvfb", "-displayfd", str(display_fd.fileno()), "-screen", "0", "1840x1160x24",
             "-nolisten", "tcp", "-noreset", "-extension", "GLX", "-auth", server_auth],
            env, run / "xvfb.log", pass_fds=(display_fd.fileno(),),
        ))
    ready(xvfb, lambda: display_file.stat().st_size, "private Xvfb")
    number = display_file.read_text().strip()
    if not number.isdecimal():
        raise RuntimeError("invalid private X display number")
    env["DISPLAY"] = f":{number}"
    subprocess.run(["xauth", "add", env["DISPLAY"], "MIT-MAGIC-COOKIE-1", cookie], env=env, check=True)
    ready(xvfb, lambda: succeeds(["xdpyinfo"], env), "private X11 authorization")
    wm = stack.enter_context(service(["openbox", "--sm-disable"], env, run / "openbox.log"))
    def wm_ready():
        reply = subprocess.check_output(
            ["xprop", "-root", "_NET_SUPPORTING_WM_CHECK"], env=env, text=True, timeout=3,
        )
        return re.search(r"0x[1-9a-fA-F][0-9a-fA-F]*$", reply.strip())
    ready(wm, wm_ready, "Openbox")


def start_wayland(stack, run, env):
    # Use a private compositor so GTK draws its regular window decorations.
    env.update(GDK_BACKEND="wayland", WAYLAND_DISPLAY="wayland-showcase",
               LIBGL_ALWAYS_SOFTWARE="1",
               DBUS_SYSTEM_BUS_ADDRESS=env["DBUS_SESSION_BUS_ADDRESS"])
    shell = stack.enter_context(service(
        ["gnome-shell", "--headless", "--virtual-monitor", "2560x1440", "--wayland",
         "--no-x11", "--wayland-display", env["WAYLAND_DISPLAY"]],
        env, run / "gnome-shell.log",
    ))
    ready(shell, lambda: (run / "runtime" / env["WAYLAND_DISPLAY"]).is_socket(),
          "private Wayland compositor")


def start_bus(stack, run, env):
    # Same restricted activation as the UI test runner. No host portals or keyring services.
    services = run / "services"
    services.mkdir()
    launcher = Path("/usr/share/dbus-1/services/org.a11y.Bus.service").read_text().splitlines()
    (services / "org.a11y.Bus.service").write_text(
        "\n".join(line for line in launcher if line.startswith(("[D-BUS Service]", "Name=", "Exec="))) + "\n"
    )
    config = run / "session.conf"
    config.write_text(f"""<busconfig>
  <type>session</type><listen>unix:path={run / 'session'}</listen>
  <auth>EXTERNAL</auth><servicedir>{services}</servicedir>
  <policy context="default">
    <allow user="{pwd.getpwuid(os.getuid()).pw_name}"/>
    <allow send_destination="*"/><allow receive_sender="*"/><allow own="*"/>
  </policy>
</busconfig>
""")
    env["DBUS_SESSION_BUS_ADDRESS"] = f"unix:path={run / 'session'}"
    bus = stack.enter_context(service(
        ["dbus-daemon", "--nofork", f"--config-file={config}"], env, run / "bus.log",
    ))
    dbus = ["gdbus", "call", "--session"]
    ready(bus, lambda: (run / "session").is_socket(), "private session bus")
    atspi = subprocess.run(
        [*dbus, "--dest", "org.a11y.Bus", "--object-path", "/org/a11y/bus",
         "--method", "org.a11y.Bus.GetAddress"], env=env, capture_output=True, text=True, timeout=15,
    )
    if atspi.returncode:
        raise RuntimeError(f"private AT-SPI bus failed: {atspi.stderr.strip()}")
    keyring_dir = run / "runtime/keyring"
    keyring_dir.mkdir()
    with tempfile.TemporaryFile() as unlock:
        unlock.write(secrets.token_hex(24).encode())
        unlock.seek(0)
        keyring = stack.enter_context(service(
            ["gnome-keyring-daemon", "--foreground", "--unlock", "--components=secrets",
             f"--control-directory={keyring_dir}"], env, run / "keyring.log", stdin=unlock,
        ))
    def keyring_ready():
        reply = subprocess.run(
            [*dbus, "--dest", "org.freedesktop.secrets", "--object-path", "/org/freedesktop/secrets",
             "--method", "org.freedesktop.Secret.Service.ReadAlias", "login"],
            env=env, capture_output=True, text=True, timeout=3,
        )
        return reply.returncode == 0 and "/collection/login" in reply.stdout
    ready(keyring, keyring_ready, "private Secret Service")


def write_profiles(run, env, port, password, *, capture=False):
    sqlite = run / "workspace.sqlite"
    with closing(sqlite3.connect(sqlite)) as db, db:
        db.execute("CREATE TABLE notes (id INTEGER PRIMARY KEY, topic TEXT NOT NULL, body TEXT NOT NULL)")
        db.execute("INSERT INTO notes VALUES (1, 'Commerce', 'Review daily sales by order date')")

    profiles = []
    profiles_to_save = [("Analytics", "analytics"), ("Local Workspace", None)]
    if not capture:
        profiles_to_save.insert(0, ("Commerce", "commerce"))
    for name, database in profiles_to_save:
        profile_id = str(uuid.uuid4())
        reference = f"sqarvo:conn/{profile_id}" if database else None
        if reference:
            # Feed the synthetic password through stdin to libsecret. Persist only the reference.
            subprocess.run([sys.executable, "-c", """
import sys
import gi
gi.require_version('Secret', '1')
from gi.repository import Secret
keys = ('application', 'profile', 'reference')
schema = Secret.Schema.new('io.sqarvo.Sqarvo', Secret.SchemaFlags.DONT_MATCH_NAME,
                           dict.fromkeys(keys, Secret.SchemaAttributeType.STRING))
attributes = dict(zip(keys, ('io.sqarvo.Sqarvo', 'default', sys.argv[1])))
if not Secret.password_store_sync(schema, attributes, Secret.COLLECTION_DEFAULT,
                                  'Sqarvo', sys.stdin.read(), None):
    raise SystemExit('Could not write private demo credential')
""", reference], input=password, text=True, env=env, check=True, timeout=15)
        profiles.append(dict(
            profile_id=profile_id, revision=1, name=name, display_name=name,
            driver_id="mariadb" if database else "sqlite",
            host="127.0.0.1" if database else str(sqlite), port=port if database else 0,
            database=database, username="showcase" if database else None, credential_ref=reference,
            tls="disabled" if database else "unspecified", tls_server_name=None,
            file_path="" if database else str(sqlite), properties={},
        ))

    config = run / "config/sqarvo"
    config.mkdir()
    (config / "connections.json").write_text(json.dumps(dict(
        schema_version=2, revision=1, profiles=profiles, migration_state={},
    ), indent=2) + "\n")


def launch(args, run, stack):
    env = {
        "PATH": "/usr/local/bin:/usr/bin:/bin",
        "LANG": "C.UTF-8", "LC_ALL": "C.UTF-8",
        "GDK_BACKEND": "x11", "GSK_RENDERER": "cairo", "GTK_A11Y": "atspi",
        "GSETTINGS_BACKEND": "memory", "GTK_USE_PORTAL": "0",
        "DBUS_SYSTEM_BUS_ADDRESS": f"unix:path={run / 'no-system-bus'}",
        "XAUTHORITY": str(run / "Xauthority"), "SQARVO_BACKEND_BIN": str(args.backend),
        "SQARVO_ENDPOINT_FILE": str(run / "runtime/sqarvo/backend-endpoint.json"),
    }
    libdir = args.mariadb_libdir
    if libdir:
        env["LD_LIBRARY_PATH"] = str(libdir)
    for variable, name in (
        ("HOME", "home"), ("TMPDIR", "tmp"), ("XDG_CONFIG_HOME", "config"),
        ("XDG_DATA_HOME", "data"), ("XDG_CACHE_HOME", "cache"), ("XDG_STATE_HOME", "state"),
        ("XDG_RUNTIME_DIR", "runtime"),
    ):
        path = run / name
        path.mkdir(mode=0o700)
        env[variable] = str(path)

    if args.icon_theme:
        gtk_config = run / "config/gtk-4.0"
        gtk_config.mkdir()
        (gtk_config / "settings.ini").write_text(
            f"[Settings]\ngtk-icon-theme-name={args.icon_theme}\n"
        )

    port, password = start_database(stack, run, env, args.mariadb_basedir)
    if args.wayland_capture:
        start_bus(stack, run, env)
        start_wayland(stack, run, env)
    else:
        start_display(stack, run, env)
        start_bus(stack, run, env)
    write_profiles(run, env, port, password, capture=args.capture is not None)

    # Expose only this session's non-secret addresses for window capture and AT-SPI.
    (run / "session.env").write_text("".join(
        f"export {key}='{env[key]}'\n" for key in (
            "DISPLAY", "WAYLAND_DISPLAY", "XAUTHORITY", "XDG_RUNTIME_DIR",
            "DBUS_SESSION_BUS_ADDRESS", "XDG_CONFIG_HOME",
        ) if key in env
    ))
    command = [args.desktop, "--lang", "en", "--theme", args.theme, "--tier", "compact",
               "--window-size", "1660x1000"]
    capture = run / "showcase.png"
    if args.capture:
        profile = run / "capture-profile.json"
        profile.write_text(json.dumps({
            "driver": "mariadb", "host": "127.0.0.1", "port": port, "database": "commerce",
            "username": "showcase", "tls_mode": "disabled", "name": "Commerce",
        }), encoding="utf-8")
        env["SQARVO_SHOWCASE_PASSWORD"] = password
        command.extend([
            "--qa-profile", profile, "--qa-password-env", "SQARVO_SHOWCASE_PASSWORD",
            "--qa-tree-expand", "commerce",
        ])
        if args.view == "table":
            command.extend(["--qa-tree-open", "orders"])
        else:
            sql = run / "showcase.sql"
            sql.write_text(
                "SELECT status, COUNT(*) AS order_count,\n"
                "       SUM(total_amount) AS total_amount\n"
                "FROM orders\n"
                "GROUP BY status\n"
                "ORDER BY order_count DESC;\n",
                encoding="utf-8",
            )
            command.extend(["--qa-sql-file", sql, "--qa-execute"])
    if args.wayland_capture:
        command.extend(["--screenshot", capture, "--screenshot-delay-ms", "3500"])
    app = stack.enter_context(service(command, env, run / "app.log", cwd=run))
    print(f"Private showcase session: {run} (frontend PID {app.pid})")
    if not args.capture:
        print("Close Sqarvo or press Ctrl+C here to remove the session and database.", flush=True)
    if args.capture:
        marker = "[data] offset 0" if args.view == "table" else "结果读完，共"
        ready(app, lambda: marker in (run / "app.log").read_text(errors="replace"),
              f"showcase {args.view} data")
        if args.wayland_capture:
            if not capture.is_file():
                ready(app, capture.is_file, "native GTK window capture")
        else:
            active = subprocess.check_output(["xprop", "-root", "_NET_ACTIVE_WINDOW"],
                                             env=env, text=True, timeout=3).split()[-1]
            owner = subprocess.check_output(["xprop", "-id", active, "_NET_WM_PID"],
                                            env=env, text=True, timeout=3).split()[-1]
            if owner != str(app.pid):
                raise RuntimeError("the active showcase window belongs to a different process")
            subprocess.run(["gnome-screenshot", "--window", "--delay=1", "--file", capture],
                           env=env, check=True, timeout=12)
        if not capture.is_file():
            raise RuntimeError("the desktop did not produce the requested capture")
        shutil.copyfile(capture, args.capture)
        print(f"Wrote {args.capture}")
        return 0
    result = app.wait()
    if result:
        raise RuntimeError(f"Sqarvo exited with status {result}")
    return result


def main():
    repo = Path(__file__).resolve().parents[1]
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--desktop", type=Path, default=repo / "frontend/linux/target/debug/sqarvo-desktop")
    parser.add_argument("--backend", type=Path, default=repo / "backend/target/debug/sqarvo-backend")
    parser.add_argument("--mariadb-basedir", type=Path, default=Path("/usr"))
    parser.add_argument("--mariadb-libdir", type=Path, help="library directory for an unpacked MariaDB")
    parser.add_argument("--theme", choices=("light", "dark"), default="light")
    parser.add_argument("--capture", type=Path, help="write a screenshot from the private showcase")
    parser.add_argument("--view", choices=("table", "query"), default="table")
    parser.add_argument("--wayland-capture", action="store_true",
                        help="capture the native window in a private GNOME Wayland session")
    parser.add_argument("--icon-theme", help="installed GTK icon theme for the private session")
    parser.add_argument("--print-seed-sql", action="store_true", help="print deterministic SQL without starting services")
    args = parser.parse_args()
    if args.print_seed_sql:
        print(commerce_sql(), end="")
        return 0
    if args.icon_theme and not re.fullmatch(r"[A-Za-z0-9_. -]+", args.icon_theme):
        parser.error("invalid GTK icon theme name")
    if os.geteuid() == 0:
        parser.error("run as an unprivileged user")
    for attr in ("desktop", "backend", "mariadb_basedir", "mariadb_libdir"):
        if path := getattr(args, attr):
            setattr(args, attr, path.resolve(strict=True))
    if args.wayland_capture and not args.capture:
        parser.error("--wayland-capture requires --capture")
    binaries = ["dbus-daemon", "gdbus", "gnome-keyring-daemon"]
    if args.wayland_capture:
        binaries.append("gnome-shell")
    else:
        binaries.extend(("Xvfb", "openbox", "xauth", "xdpyinfo", "xprop"))
        if args.capture:
            binaries.append("gnome-screenshot")
    for binary in binaries:
        if not shutil.which(binary, path="/usr/local/bin:/usr/bin:/bin"):
            parser.error(f"missing {binary}")

    def interrupted(signum, _frame):
        raise KeyboardInterrupt(signum)

    signal.signal(signal.SIGTERM, interrupted)
    signal.signal(signal.SIGHUP, interrupted)
    os.umask(0o077)
    runtime = os.environ.get("XDG_RUNTIME_DIR", "/tmp") if args.wayland_capture else "/tmp"
    with tempfile.TemporaryDirectory(prefix="sqarvo-readme.", dir=runtime) as tmp:
        run = Path(tmp)
        try:
            with ExitStack() as stack:
                result = launch(args, run, stack)
        except KeyboardInterrupt:
            result = 130
        except (OSError, RuntimeError, subprocess.SubprocessError) as error:
            print(f"Showcase startup failed: {type(error).__name__}", file=sys.stderr)
            if isinstance(error, RuntimeError):
                print(error, file=sys.stderr)
            for log in sorted(run.glob("*.log")):
                print(f"{log.name}:\n{log.read_text(errors='replace')[-1800:]}", file=sys.stderr)
            result = 1
    print(f"Removed {tmp}", flush=True)
    return result


if __name__ == "__main__":
    sys.exit(main())
