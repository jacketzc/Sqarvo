//! Private control-pipe contract shared by the backend and its MCP HTTP child.

use std::time::Duration;

/// Maximum time the child allows to drain HTTP handlers and database owners.
pub const DRAIN_LIMIT: Duration = Duration::from_secs(45);

/// Parent watchdog, including the child's runtime teardown and time to exit.
pub const STOP_LIMIT: Duration = Duration::from_secs(50);

/// The child has bound the listener and initialized the service.
pub const READY: &str = "ready";

/// The child finished cleanup. The parent must also observe a successful exit.
pub const CLEAN: &str = "stopped clean";

/// The supervisor had to kill and reap the child. Database outcome may be unknown.
pub const FORCED: &str = "mcp.http.stop_forced";

/// A clean drain could not be confirmed.
pub const UNKNOWN: &str = "mcp.http.stop_unknown";
