# Windows SQL Analysis C ABI

This independent Cargo workspace builds an x64 MSVC static library around
`sqarvo-sql-analysis`. It has no UI or backend process dependencies.

Include `sqarvo_sql_analysis.h`. Pass UTF-8 bytes and their length, excluding
any terminator. Call `sqarvo_sql_format_ddl` with a caller-owned buffer or pass
`nullptr, 0` to get the required size and retry. Construct the display string
from the returned byte count. On refusal or any error, use the untouched source
for display. Keep the source separately for exact copy or export.

For offsets, pass the same UTF-8 snapshot and choose UTF-8 byte, UTF-16 code unit
or Unicode scalar as the source and destination units. The conversion accepts
scalar boundaries, including the end of the snapshot. Combining marks count
as separate scalars. Both operations are synchronous and bounded to 64 KiB of
input. Calls have no cancellation handle. Use background work if the caller
needs to discard results when the selection changes.

The caller owns all buffers. There is no Rust allocation to release from C++.
Unwinding Rust panics are caught and reported as `SQARVO_SQL_PANIC`. The Rust
panic hook still runs. Process aborts, including allocator failure, and
violations of the pointer contract are outside that recovery boundary.

From this directory, in an x64 Visual Studio Developer Command Prompt with
the stable MSVC Rust toolchain on PATH:

```bat
cargo fmt --all -- --check
cargo test --offline --locked -j 1
cargo clippy --offline --locked -j 1 --all-targets -- -D warnings
cargo rustc --offline --locked -j 1 --release -- --print native-static-libs
```

Link `target\release\sqarvo_windows_sql_analysis.lib` and the native libraries
printed by the final Cargo command into the C++ test. Compile `tests\abi.cpp`
with `cl /std:c++20 /utf-8 /W4 /WX /EHsc /MD` and run the resulting console
executable.
