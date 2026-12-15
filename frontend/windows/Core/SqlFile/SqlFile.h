#pragma once

#include <filesystem>
#include <stop_token>
#include <string>
#include <variant>

namespace sqarvo::sql_file {

enum class Purpose { Open, Run };
enum class Error { Cancelled, Extension, ReadFailed, NotRegularFile, TooLarge, Encoding, EmptySql };
using Result = std::variant<std::string, Error>;

// Takes an absolute local drive path. Reparse points and alternate streams are
// rejected. Call on a worker thread. Cancellation is cooperative between synchronous I/O
// calls. Success contains UTF-8 SQL with one leading BOM removed.
[[nodiscard]] Result Read(const std::filesystem::path& path, Purpose purpose,
                          std::stop_token stop = {});

} // namespace sqarvo::sql_file
