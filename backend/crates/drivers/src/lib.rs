//! 内置驱动注册表。
//!
//! 第一阶段不引入动态库插件 ABI：所有驱动以 Rust workspace crate 形式
//! 编译进后端，由 [`DriverRegistry`] 在启动时注册。
//!
//! `with_builtin_drivers` 装载当前可用的驱动，由各驱动声明实际能力。
//! 未注册的驱动 ID 返回 `driver.not_found`。

#![warn(missing_docs)]

pub mod registry;

pub use registry::DriverRegistry;
