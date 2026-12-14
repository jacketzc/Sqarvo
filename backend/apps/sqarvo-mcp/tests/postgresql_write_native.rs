//! Exercise the PostgreSQL write adapter while its MCP dispatcher integration is pending.

use sqarvo_mcp::{policy, tools};

#[path = "../src/tools/postgresql_write.rs"]
mod postgresql_write;
