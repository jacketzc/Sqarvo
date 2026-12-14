//! Native PostgreSQL Driver SPI implementation.

mod catalog;
mod connect;
mod error;
mod query_edit;
mod script;
mod session;
mod table;
mod value;
mod wire;

pub use connect::PostgresqlDriver;
