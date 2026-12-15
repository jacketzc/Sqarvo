#pragma once

#include "backend_process.hpp"
#include "query.hpp"

namespace sqarvo::rpc {

enum class StartupFailure { cancelled, timed_out, child_exited, incompatible_version };

class StartupError final : public std::runtime_error {
public:
    explicit StartupError(StartupFailure reason);
    const StartupFailure reason;
};

// Construct, use and destroy on one caller-owned background worker. Only
// the stop token and returned Query handles cross to other threads.
class Companion final {
public:
    // expected_service_version is the exact version of the bundled backend.
    // One budget covers publication and authenticated GetVersion.
    Companion(const std::filesystem::path& install_directory,
              const std::filesystem::path& runtime_root,
              std::string_view expected_service_version, CallOptions options = {});
    ~Companion();
    Companion(const Companion&) = delete;
    Companion& operator=(const Companion&) = delete;

    // Synchronous worker-only borrow. Never retain it or use it to own sessions.
    const LocalClient& client() const;

    // One managed session and one execution at a time. A retained handle
    // contains only events after close_query(), disconnect() or shutdown.
    services::v1::ConnectResponse connect(const services::v1::ConnectRequest& request,
                                          CallOptions options = {});
    std::shared_ptr<Query> execute(services::v1::ExecuteQueryRequest request);
    void close_query();
    void disconnect();

    // Drains the query and disconnects before stopping the process. Inspect
    // the QuerySettlement and disconnect_error separately from process exit.
    BackendProcess::StopResult stop_after_release(DWORD grace_ms) noexcept;
    std::exception_ptr disconnect_error() const;

private:
    void require_worker() const;
    void drain_query();
    void release_session();
    BackendProcess::StopResult shutdown(DWORD grace_ms) noexcept;

    const std::thread::id worker_{std::this_thread::get_id()};
    std::unique_ptr<BackendProcess> process_;
    std::shared_ptr<const LocalClient> client_;
    services::v1::DisconnectRequest disconnect_;
    std::string session_id_;
    std::shared_ptr<Query> query_;
    std::exception_ptr disconnect_error_;
};

} // namespace sqarvo::rpc
