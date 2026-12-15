#include "companion.hpp"
#include "endpoint.hpp"

#include <algorithm>
#include <thread>

namespace sqarvo::rpc {
namespace {

using Clock = std::chrono::steady_clock;
using namespace std::chrono_literals;

void check_startup(Clock::time_point deadline, std::stop_token stop) {
    if (stop.stop_requested()) throw StartupError(StartupFailure::cancelled);
    if (Clock::now() >= deadline) throw StartupError(StartupFailure::timed_out);
}

void require_running(const BackendProcess& process) {
    if (!process.running()) throw StartupError(StartupFailure::child_exited);
}

std::unique_ptr<LocalClient> await_client(const BackendProcess& process,
                                         Clock::time_point deadline, std::stop_token stop) {
    for (;;) {
        check_startup(deadline, stop);
        require_running(process);
        try {
            const auto endpoint = read_endpoint(process.launch_directory(),
                                                process.endpoint_filename(), process.child_process());
            return std::make_unique<LocalClient>(endpoint.port(), endpoint.token());
        } catch (const EndpointError& error) {
            if (error.reason != EndpointFailure::unavailable) throw;
        }
        std::this_thread::sleep_until(std::min(deadline, Clock::now() + 20ms));
    }
}

} // namespace

StartupError::StartupError(StartupFailure reason)
    : std::runtime_error("Companion startup failed"), reason(reason) {}

Companion::Companion(const std::filesystem::path& install_directory,
                     const std::filesystem::path& runtime_root,
                     std::string_view expected_service_version, CallOptions options) {
    if (expected_service_version.empty()) {
        throw std::invalid_argument("Expected companion service version is required");
    }
    const auto max_timeout = std::chrono::duration_cast<std::chrono::milliseconds>(24h);
    const auto deadline = Clock::now() + std::clamp(options.timeout, 0ms, max_timeout);
    check_startup(deadline, options.stop);
    process_ = std::make_unique<BackendProcess>(install_directory, runtime_root);
    client_ = await_client(*process_, deadline, options.stop);

    check_startup(deadline, options.stop);
    const auto remaining = std::chrono::floor<std::chrono::milliseconds>(deadline - Clock::now());
    if (remaining <= 0ms) throw StartupError(StartupFailure::timed_out);

    const auto version = client_->version({}, {remaining, options.stop});
    check_startup(deadline, options.stop);
    if (version.protocol_version() != "v1" || version.service_version() != expected_service_version) {
        throw StartupError(StartupFailure::incompatible_version);
    }
    require_running(*process_);
}

const LocalClient& Companion::client() const {
    if (!client_) throw std::logic_error("Companion has stopped");
    require_running(*process_);
    return *client_;
}

BackendProcess::StopResult Companion::stop_after_release(DWORD grace_ms) noexcept {
    client_.reset();
    // INFINITE is a Win32 sentinel. Keep even that input bounded.
    return process_->stop(std::min(grace_ms, DWORD{60000}));
}

} // namespace sqarvo::rpc
