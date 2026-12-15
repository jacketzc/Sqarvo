#pragma once

#include "backend_process.hpp"
#include "local_client.hpp"

namespace sqarvo::rpc {

enum class StartupFailure { cancelled, timed_out, child_exited, incompatible_version };

class StartupError final : public std::runtime_error {
public:
    explicit StartupError(StartupFailure reason);
    const StartupFailure reason;
};

// Construct, use and destroy on the same caller-owned background worker.
// Only the stop token may be signalled from another thread.
class Companion final {
public:
    // expected_service_version is the exact version of the bundled backend.
    // One budget covers publication and authenticated GetVersion.
    Companion(const std::filesystem::path& install_directory,
              const std::filesystem::path& runtime_root,
              std::string_view expected_service_version, CallOptions options = {});
    ~Companion() = default;
    Companion(const Companion&) = delete;
    Companion& operator=(const Companion&) = delete;

    // Borrow on the worker only. Do not retain across shutdown.
    const LocalClient& client() const;

    // Stop accepting work, cancel/drain requests and close queries, cursors and
    // sessions via client() before calling. Destruction alone is emergency teardown.
    BackendProcess::StopResult stop_after_release(DWORD grace_ms) noexcept;

private:
    std::unique_ptr<BackendProcess> process_;
    std::unique_ptr<LocalClient> client_;
};

} // namespace sqarvo::rpc
