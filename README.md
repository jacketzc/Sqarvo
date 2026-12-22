<p align="center">
  <b>English</b> · <a href="README.zh-CN.md">简体中文</a>
</p>

<p align="center">
  <img src="docs/assets/brand/sqarvo-logo.svg" width="112" height="112" alt="Sqarvo logo">
</p>

<h1 align="center">Sqarvo</h1>

<p align="center">A lightweight, open-source native database client for Linux.</p>

<p align="center">
  <a href="https://github.com/jacketzc/Sqarvo/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/jacketzc/Sqarvo/actions/workflows/ci.yml/badge.svg"></a>
  <a href="LICENSE"><kbd>Apache-2.0</kbd></a>
  <a href="https://github.com/jacketzc/Sqarvo/releases/latest"><kbd>Linux · amd64</kbd></a>
</p>

Browse tables, write SQL and review edits across five databases. Sqarvo combines a native GTK4 and libadwaita interface with a Rust backend. Switch between light and dark themes without running an embedded browser engine.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/screenshots/s01-en-dark.png">
  <img alt="Table browsing with synthetic orders, column types, primary key, and indexes" src="docs/assets/screenshots/s01-en-light.png">
</picture>

## Install on Linux

For **Ubuntu 26.04 amd64**, open [the latest stable release](https://github.com/jacketzc/Sqarvo/releases/latest).
Download the `.deb` and its matching `.deb.sha256`. Replace the example version with the downloaded version and run this in Bash in the download directory. The checksum verifies file integrity only. Verify the publisher separately.

```bash
version=0.2.3.5.1
(
  set -o pipefail
  pkg="sqarvo_${version}_amd64.deb"
  sha256sum -- "$pkg" | cmp - "$pkg.sha256" || { echo "SHA-256 verification failed" >&2; exit 1; }
  sudo apt install "./$pkg"
)
```

If the release offers a Linux x86_64 `.tar.gz`, verify its matching SHA-256 file before extracting it into a newly created directory. Run `./bin/sqarvo-desktop` from the extracted version directory. Check system dependencies in the [Linux installation guide](packaging/linux/README.md).

[DEB Nightly builds](https://github.com/jacketzc/Sqarvo/releases/tag/nightly) are for testing with disposable data only.

## Database support

| Database | Desktop workflows | Optional MCP access |
| --- | --- | --- |
| SQLite | Browse and edit files, design tables and views | Reads, structured writes and supported DDL on `main` |
| MariaDB | Browse and edit data, design tables and views | Reads and inserts on eligible tables. Updates, deletes and write transactions require DBA setup |
| MySQL | Work across databases and design tables and views | Reads, structured writes, transactions and selected DDL |
| PostgreSQL | Browse schemas, edit rows and run native SQL. Managed table and view design is deferred | Reads, structured writes and transactions. Managed DDL is deferred |
| SQL Server | Browse and edit data across databases and schemas. Install Microsoft ODBC Driver 18 separately | Read-only, requires a `READ_ONLY` database |

See [verified versions and limitations](docs/releases/v0.2.3.5.md), [saved queries and DDL viewing](https://github.com/jacketzc/Sqarvo/releases/tag/v0.2.3.5.1) and [release notes](docs/releases/).

## Explore the workspace

Write SQL with syntax highlighting and completion, inspect each statement’s results separately, and reopen saved queries in their original database. Browse columns and indexes in the Inspector, review pending changes and export CSV or SQL.

<details>
<summary>SQL editor and query results</summary>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/screenshots/s02-en-dark.png">
  <img alt="SQL editor and query results from synthetic orders" src="docs/assets/screenshots/s02-en-light.png">
</picture>

</details>

[Browse all screenshots](docs/assets/screenshots/) · Chinese screenshots ([S01](docs/assets/screenshots/s01-zh-light.png) · [S02](docs/assets/screenshots/s02-zh-light.png))

<details>
<summary>Grid shortcuts and schema design</summary>

Table grids support TSV copy and staged paste. Select a cell or a rectangle, then use Ctrl+C or Ctrl+V. Review multi-cell pastes before staging and use Ctrl+Z to undo one local operation. Right-click a row number to copy complete rows, including hidden fields.

In the Objects page, choose **New Table** or open a table’s context menu and choose **Design Table**. The designer opens in its own tab, where you can edit fields and undo changes. Draft changes stay local to the tab.

Choose **New View** in Objects and enter a SELECT. When available, **Preview Data** reads up to 100 rows using your database account before the view exists. In both designers, **Save** previews the actual SQL and its risks for supported changes. Eligible existing SQLite and MariaDB views can be edited while retaining their published column names and order. MariaDB checks the structure before sending `ALTER VIEW`, and another client can still change it in between. Read-only views show the reason. Open **DDL** in the Inspector to see or copy the existing view's exact database definition. See the [structure management contract](docs/api/schema-service.md).

</details>

## MCP Server

`sqarvo-mcp` is a separate MCP server with read-only access by default. MCP clients (Claude Desktop, Cherry Studio,
Inspector, agent runtimes) launch it as a child process and communicate over stdio. MCP runs
independently of the GUI backend and uses the same local connection profiles as the GTK app.

- **Read-only tools and structured writes**. With access enabled, agents can use read-only tools
  and resources. Writes require disabling read-only protection and granting the database account
  the relevant permissions. On MariaDB, updates, deletes, and explicit write transactions require
  a DBA-managed setup. Standalone inserts into eligible InnoDB tables use the account's INSERT permissions.
- **MariaDB and SQLite**: both support schema discovery, read-only queries, and their native query plans.
- **Server-enforced query limits**: 200 rows by default (hard cap 1000), 1 MiB per response, a 10 s
  timeout, and 2 concurrent calls per process by default. An agent's SQL `LIMIT` cannot raise the server limit.

```bash
cd backend && cargo build -p sqarvo-mcp --release
./target/release/sqarvo-mcp access status
./target/release/sqarvo-mcp access on                  # prompts before granting access
./target/release/sqarvo-mcp                           # stdio server
```

Configure the client to launch the server.

```json
{
  "mcpServers": {
    "sqarvo": {
      "command": "/absolute/path/to/backend/target/release/sqarvo-mcp"
    }
  }
}
```

Access is off and read-only protection is on by default. Save your profiles and enable **MCP
data access** in the GTK MCP management dialog or run `sqarvo-mcp access on`. This grants access to all current and future
profiles. Subsequent requests load profile and policy changes while MCP is running. Run `sqarvo-mcp access off`
to revoke access for subsequent requests. Changes to service configuration in `mcp.json` take effect on restart.
Turning off read-only protection leaves all V1 tools read-only.
Query results can contain sensitive data. Use trusted AI clients and a dedicated read-only database
account, or open SQLite files in read-only mode.

The OS credential store holds passwords. Shared profiles hold credential references.
`mcp.json` holds optional tool and limit settings. The local audit log records tool calls and
SQL fingerprints. [Shared profiles and migration](docs/api/connection-profiles.md) ·
[MCP architecture](docs/architecture/mcp.md) · [tools and config reference](docs/api/mcp-tools.md) ·
[third-party licenses](docs/licenses.md).

On Linux, open **MCP** from the main menu to start the local Streamable HTTP service, manage access and copy agent setup instructions. The service defaults to `http://127.0.0.1:8765/mcp` and requires a bearer credential from the system keyring. Existing stdio setup continues to work.

Use `begin_transaction`, `execute_in_transaction` and `commit_transaction` to group structured
writes on one connection. Use `rollback_transaction` to discard them. Both stdio and authenticated
Streamable HTTP support explicit transactions. The existing write tools still commit each call
independently. See the [explicit transaction guide](docs/api/mcp-tools.md#v21-explicit-transactions).

Agents can preview and apply supported structured table, column, and index changes. On MariaDB,
ordinary deployments allow table creation and adding a restricted type of column. Destructive changes,
renames, and index changes require a managed MariaDB 11.8.6 deployment. See the
[controlled DDL guide](docs/api/mcp-tools.md#v22-controlled-ddl).

Read paginated schemas, constraints, indexes, native DDL, and engine statistics through the
[Schema Intelligence tools](docs/api/mcp-tools.md#v23-schema-intelligence).

## Platforms

Linux is the Active frontend. The old Windows C# frontend
has been retired. Windows is Rewriting and macOS is Planned. Frontend releases and UI checks cover Active
platforms only. The Rust backend and MCP retain Windows support. See the [platform configuration](frontend/platforms.toml)
and the [retirement decision](docs/decisions/0043-frontend-platform-scope.md).

## Architecture and repository layout

```text
proto/                 Protobuf contracts (single source of truth)
backend/               Rust workspace: driver SPI, built-in database drivers,
                       query and transactions, metadata, credentials, local
                       transport, gRPC services
frontend/
  linux/               GTK4 + libadwaita + Rust (wired to the backend)
  macos/               Planned frontend prototype
docs/                  Product, planning, architecture, API, drivers, UI spec, ADRs
tests/                 Contract / integration tests and fixtures
packaging/             Per-platform packaging
```

The GTK4 desktop starts a Rust companion process and communicates with it over private local gRPC.
The backend connects to all five databases through Driver SPI. See [AGENTS.md](AGENTS.md) for module boundaries.

## Build and run

Requires Rust 1.88+; `protoc` is **not** needed (bundled with the build script).

```bash
cd backend
cargo build && cargo test
cargo clippy --all-targets && cargo fmt --check
```

Run the backend (it writes an endpoint file with a token, mode 0600, and removes it on a clean exit):

```bash
cargo run -p sqarvo-backend-service
# --socket /tmp/sqarvo.sock   --listen 127.0.0.1:0 (debugging)   --log-filter debug
```

Run the Linux frontend. It requires Rust 1.92+, GTK 4.16+, libadwaita 1.6+, and GtkSourceView 5.0+.
The frontend starts the backend and performs the handshake.

```bash
sudo apt install libgtk-4-dev libadwaita-1-dev libgtksourceview-5-dev build-essential pkg-config
cd frontend/linux && cargo run
```

MariaDB integration tests need a real database (they skip with a printed reason when the variable is
unset):

```bash
cd backend
SQARVO_MARIADB_URL='mysql://sqarvo_test:***@127.0.0.1:53306/sqarvo_test' \
  cargo test -p sqarvo-driver-mariadb --test integration
```

Starting the test database: [tests/integration/README.md](tests/integration/README.md).

> Linux is the frontend build and release target. For a Windows backend or MCP build, use the same
> Cargo workspace from a Windows Rust toolchain.

## Documentation

- Product: [vision](docs/product/vision.md) · [positioning](docs/product/positioning.md) ·
  [requirements](docs/product/requirements.md) · [roadmap](docs/product/roadmap.md)
- Planning: [development plan](docs/planning/development-plan.md) ·
  [milestones](docs/planning/milestones.md) · [release plan](docs/planning/release-plan.md) ·
  [risks](docs/planning/risk-register.md)
- Technical: [architecture](docs/architecture/overview.md) ·
  [local IPC](docs/architecture/local-ipc.md) · [gRPC conventions](docs/api/grpc-conventions.md) ·
  [driver SPI](docs/database/driver-spi.md) · [MCP server](docs/architecture/mcp.md) ·
  [MCP tools and config reference](docs/api/mcp-tools.md) ·
  [third-party licenses](docs/licenses.md)
- UI: [design principles](docs/ui-specification/design-principles.md) ·
  [areas and layout](docs/ui-specification/workspace-model.md) ·
  [behavior contract](docs/ui-specification/ui-behavior-contract.md) ·
  [component registry](docs/ui-specification/components/README.md) ·
  [scaling and window sizing](docs/ui-specification/scaling-and-window-sizing.md)
- Decisions: [ADRs](docs/decisions/)

## Tasks and progress

Board: [Sqarvo roadmap](https://github.com/users/jacketzc/projects/2) ·
Issues: [jacketzc/Sqarvo](https://github.com/jacketzc/Sqarvo/issues).
Long-term planning lives in `docs/` with the code; GitHub holds only the live execution state.

## Security

A database client handles highly sensitive credentials and production data. Please never put real
passwords, connection strings, schemas or rows into issues, pull requests, logs or test snapshots.
How to report a vulnerability: [SECURITY.md](SECURITY.md).

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Formatting, Clippy and tests must pass before you push;
every task links an issue and a milestone, and pull requests use the repository template.

## License

[Apache License 2.0](LICENSE). This is an independent implementation, not affiliated with Navicat or
any commercial product, and it uses none of their code, icons, wording or UI assets.
