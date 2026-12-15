#pragma once

#include <windows.h>

#include <filesystem>
#include <string_view>

namespace sqarvo::rpc {

// Owns one companion. Serialize access on a worker thread, including destruction.
class BackendProcess final {
public:
    // Both roots must be existing, trusted local directories. Each launch creates
    // a fresh private child of runtime_root. The backend publishes its endpoint.
    BackendProcess(const std::filesystem::path& install_directory,
                   const std::filesystem::path& runtime_root);
    // Emergency teardown closes the Job without signaling or waiting.
    ~BackendProcess();
    BackendProcess(const BackendProcess&) = delete;
    BackendProcess& operator=(const BackendProcess&) = delete;

    // Borrowed handle, valid for this object's lifetime (including after stop).
    HANDLE child_process() const noexcept { return process_; }
    const std::filesystem::path& launch_directory() const noexcept { return directory_; }
    std::wstring_view endpoint_filename() const noexcept { return L"endpoint.json"; }
    bool running() const noexcept;

    enum class StopResult { exited, failed, forced, unconfirmed };

    // Call after cancelling requests and releasing queries, cursors and sessions.
    // Signals this instance, then waits for exit. Only exit code zero is a
    // successful exit. A timeout falls back to closing the instance Job.
    StopResult stop(DWORD grace_ms) noexcept;

private:
    std::filesystem::path directory_;
    HANDLE process_{};
    HANDLE job_{};
    HANDLE shutdown_event_{};
    StopResult stop_result_{StopResult::unconfirmed};
};

} // namespace sqarvo::rpc
