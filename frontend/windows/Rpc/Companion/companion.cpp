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

std::shared_ptr<const LocalClient> await_client(const BackendProcess& process,
                                                Clock::time_point deadline, std::stop_token stop) {
    for (;;) {
        check_startup(deadline, stop);
        require_running(process);
        try {
            const auto endpoint = read_endpoint(process.launch_directory(),
                                                process.endpoint_filename(), process.child_process());
            return std::make_shared<LocalClient>(endpoint.port(), endpoint.token());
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

Companion::~Companion() {
    // Stack unwinding must also drain any externally retained Query.
    if (client_) shutdown(5000);
}

void Companion::require_worker() const {
    if (std::this_thread::get_id() != worker_) {
        throw std::logic_error("Companion requires its owning worker");
    }
}

const LocalClient& Companion::client() const {
    require_worker();
    if (!client_ || query_ || needs_disconnect_ || disconnect_error_) {
        throw std::logic_error("Companion unavailable");
    }
    require_running(*process_);
    return *client_;
}

// Connect returns domain errors with a stable trailer. Parameter and profile
// validation may also reject the call directly, before session registration.
bool Companion::connect_rejected(const RpcError& error) {
    return error.not_dispatched() || !error.code().empty() ||
           error.status() == grpc::StatusCode::INVALID_ARGUMENT ||
           error.status() == grpc::StatusCode::FAILED_PRECONDITION ||
           error.status() == grpc::StatusCode::UNAUTHENTICATED ||
           error.status() == grpc::StatusCode::PERMISSION_DENIED;
}

services::v1::ConnectResponse Companion::connect(const services::v1::ConnectRequest& request,
                                                CallOptions options) {
    return open_session([&](const LocalClient& rpc) { return rpc.connect(request, options); });
}

services::v1::ConnectResponse Companion::open_session(
    const std::function<services::v1::ConnectResponse(const LocalClient&)>& call) {
    const auto& rpc = client();
    if (!session_id_.empty()) throw std::logic_error("Session already open");
    try {
        auto response = call(rpc);
        disconnect_.set_connection_id(response.connection_id());
        if (response.connection_id().empty() || response.session_id().empty()) {
            throw std::runtime_error("Missing companion session identity");
        }
        session_id_ = response.session_id();
        return response;
    } catch (const RpcError& error) {
        // A lost reply can leave a registered session without a usable ID.
        if (!connect_rejected(error)) disconnect_error_ = std::current_exception();
        throw;
    } catch (...) {
        if (disconnect_.connection_id().empty()) disconnect_error_ = std::current_exception();
        else release_session();
        throw;
    }
}

std::shared_ptr<Query> Companion::execute(services::v1::ExecuteQueryRequest request) {
    return start_query(std::move(request), Query::execute_rpc);
}

std::shared_ptr<Query> Companion::start_query(services::v1::ExecuteQueryRequest request, Query::Execute call) {
    client();
    if (session_id_.empty() ||
        (!request.session_id().empty() && request.session_id() != session_id_)) {
        throw std::logic_error("Query requires the current idle session");
    }
    request.set_session_id(session_id_);
    query_.reset(new Query(client_, std::move(request), process_->child_process(), call));
    return query_;
}

void Companion::close_query() {
    require_worker();
    drain_query();
}

void Companion::drain_query() {
    if (query_) {
        needs_disconnect_ = query_->drain();
        query_.reset();
    }
}

void Companion::release_session() {
    drain_query();
    if (disconnect_.connection_id().empty()) return;
    try {
        require_running(*process_);
        client_->disconnect(disconnect_);
        needs_disconnect_ = false;
    } catch (...) {
        disconnect_error_ = std::current_exception();
    }
    disconnect_.Clear();
    session_id_.clear();
}

void Companion::disconnect() {
    require_worker();
    release_session();
    if (disconnect_error_) std::rethrow_exception(disconnect_error_);
}

std::exception_ptr Companion::disconnect_error() const {
    require_worker();
    return disconnect_error_;
}

BackendProcess::StopResult Companion::stop_after_release(DWORD grace_ms) noexcept {
    if (std::this_thread::get_id() != worker_) return BackendProcess::StopResult::unconfirmed;
    return shutdown(grace_ms);
}

BackendProcess::StopResult Companion::shutdown(DWORD grace_ms) noexcept {
    release_session();
    client_.reset();
    // INFINITE is a Win32 sentinel. Keep even that input bounded.
    return process_->stop(std::min(grace_ms, DWORD{60000}));
}

} // namespace sqarvo::rpc
