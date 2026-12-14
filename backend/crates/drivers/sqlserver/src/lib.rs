//! SQL Server Driver SPI and native transaction and value mapping.

#![warn(missing_docs)]

pub mod transaction;
pub mod value;

#[cfg(feature = "odbc18")]
mod browse;
#[cfg(feature = "odbc18")]
mod metadata;
#[cfg(feature = "odbc18")]
mod native;
#[cfg(feature = "odbc18")]
mod result;
#[cfg(feature = "odbc18")]
mod row_write;
#[cfg(feature = "odbc18")]
mod session;
#[cfg(feature = "odbc18")]
mod worker;

#[cfg(feature = "odbc18")]
pub use session::SqlServerDriver;
