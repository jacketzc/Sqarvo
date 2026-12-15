# Windows query lifecycle

The caller supplies a LocalClient for a verified backend instance and a complete
Execute request. Keep the session valid until QuerySettlement arrives. Use one
Query per execution and use the caller's generation when delivering events.
Poll take(), move batches to caller-owned storage as needed, and request another
batch only when ready to consume it. A false fetch return means no demand was
queued. The initial response keeps statement summaries, warnings and typed rows
in their wire representation. Its rows belong to the first result-set statement.

Cancel and close are asynchronous, with the first request winning. Previously
published data remains available before settlement. Inspect the separate
operation, cancel and close errors. If Execute was interrupted before a server
ID was received or close failed, the session owner must handle session cleanup.
Destroy the Query off the UI thread because destruction joins the RPC worker.
The worker uses the LocalClient default deadlines, with the explicit SQL timeout
plus the default transport allowance for Execute when provided.

## Focused Windows build

Configure this directory with CMake, an offline MSVC x64 environment and the
existing gRPC and Protobuf package configuration. Set SQARVO_RPC_CLIENT_SOURCE
to the LocalClient directory, SQARVO_PROTO_LIBRARY to the prebuilt static stub
library matching the build configuration, and SQARVO_PROTO_INCLUDE to its
generated include root. Build and run CTest. CTest only checks local argument
validation and requires no endpoint.

## Isolated SQLite fixture

Proxy must supply a verified disposable loopback backend in an isolated test
environment with no access to personal config, credentials or product
endpoints. Run sqarvo_query_test --isolated-sqlite PORT DATABASE and provide the
disposable fixture token as one line via redirected stdin. DATABASE must be a
new absolute path in the fixture's existing temporary directory on a local
drive. Unicode paths are accepted. The executable never starts a backend or
discovers an endpoint. It uses the supplied SQLite database to check typed
batches across two result sets, closure with unread rows, cursor rejection
after closure, cancellation with a previously delivered batch, and failed
query settlement. It disconnects before exiting. Exit 0 indicates success,
1 is a test failure, and 2 indicates incorrect invocation.

Keep stdin open after the token line. The client sends
`FETCH <scenario> <session_id>` for `cancel`, `close` and `timeout` in order.
For each scenario, wait until the session has a Fetch in flight, then send
`READY` followed by a newline. The client checks the settlement and executes
`SELECT 42` in that session. On receiving `DRAIN`, confirm the session is
still alive and the backend query registry has zero active entries, then
send a second `READY` line. Require all three exchanges before disconnect
and apply a timeout to the fixture process.
