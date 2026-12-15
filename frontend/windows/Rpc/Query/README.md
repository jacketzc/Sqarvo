# Windows query lifecycle

## Managed companion

Create, use and destroy Companion on one background worker. Call connect()
once and execute() with an empty or matching session ID. Companion binds the
request to that session and keeps its authenticated client private to the
worker and the query thread. The existing client() borrow is for synchronous
worker calls outside an execution. Never wrap it in a shared pointer or
retain it across calls.

Pass the returned Query handle to consumers for take(), fetch(), close() and
cancel(). Keep one handle per execution. Closing suppresses later publications
but leaves unread events available. Call Companion::close_query() on the owner
worker to join before starting another execution. disconnect() also drains
the query. stop_after_release() drains, disconnects, drops the client and
then stops the process. Its grace period applies only to process exit.
Check the retained handle's QuerySettlement, disconnect_error() and the
process stop result separately. A failed disconnect prevents reuse. A child
exit ends the execution without reconnecting or replaying SQL.

Local preflight rejection and an empty SQL request rejected with an untagged
INVALID_ARGUMENT leave the session usable after close_query(). The status
alone cannot prove that a nonempty request failed before registration.
If Execute is unconfirmed or Close fails, the owner refuses further work
even after the consumer takes the settlement. Disconnect successfully before
opening a fresh session. Connect can be retried after local preflight failure
or a definite server rejection. A lost Connect reply without a connection ID
blocks reuse of that Companion. Stop it and confirm child exit before starting
another instance. disconnect_error() preserves the unconfirmed outcome even
when the child exits normally.

The optional test command is
`companion_test --isolated-sqlite INSTALL_DIR TEMP_ROOT SERVICE_VERSION`.
Supply an isolated fixture installation with a dedicated test backend, a
fresh local temporary directory and its exact service version. This mode
starts that backend and creates a synthetic SQLite file under TEMP_ROOT.
The fixture owner removes the directory after the run. Default CTest uses
only the malformed publication fixture for the handshake. The registry
checks below remain the evidence for in-flight Fetch dispatch.

The default SQLite case checks that the original session can query again
after the server rejects empty SQL. For failure tests append one scenario
to the same command. Use a fresh temporary root per invocation. Only the
last case needs a backend QA flag.

- `connect-lost` verifies registration via GetSessionContext and simulates a
  lost response at the C++ owner boundary by throwing DEADLINE_EXCEEDED.
- `execute-unconfirmed` checks a real first row and open cursor, then drops
  the response and raises DEADLINE_EXCEEDED before Query receives its ID.
- `close-fail` requires `SQARVO_QA_QUERY_CLOSE=fail` only in this test
  process's environment so its child rejects Close. Both query cases take
  the settlement before draining and check a new session with SELECT 42.

## Standalone query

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
validation, drain and publication ordering and requires no endpoint.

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
