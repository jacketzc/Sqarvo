#pragma once

#include "services/v1/connection.grpc.pb.h"
#include "services/v1/query.grpc.pb.h"
#include "services/v1/system.grpc.pb.h"

#include <chrono>
#include <cstdint>
#include <memory>
#include <stdexcept>
#include <stop_token>
#include <string>
#include <string_view>

namespace sqarvo::rpc {

struct CallOptions {
    std::chrono::milliseconds timeout{5000};
    std::stop_token stop{};
};

class RpcError final : public std::runtime_error {
public:
    RpcError(grpc::StatusCode status, std::string_view code, bool not_dispatched = false);
    grpc::StatusCode status() const noexcept { return status_; }
    std::string_view code() const noexcept { return code_; }
    // True only when local preflight rejected the call before invoking the stub.
    bool not_dispatched() const noexcept { return not_dispatched_; }

private:
    grpc::StatusCode status_;
    std::string code_;
    bool not_dispatched_;
};

// Blocking transport for worker threads. The caller owns endpoint verification,
// handshake and session/query lifetimes. Use a fresh client for a new backend instance.
class LocalClient final {
public:
    LocalClient(std::uint16_t verified_port, std::string_view token);
    ~LocalClient();
    LocalClient(const LocalClient&) = delete;
    LocalClient& operator=(const LocalClient&) = delete;

    services::v1::VersionResponse version(const common::v1::Empty& request,
        CallOptions options = {}) const;
    services::v1::ConnectResponse connect(const services::v1::ConnectRequest& request,
        CallOptions options = {}) const;
    services::v1::ExecuteQueryResponse execute(const services::v1::ExecuteQueryRequest& request,
        CallOptions options = {}) const;
    services::v1::FetchBatchResponse fetch(const services::v1::FetchBatchRequest& request,
        CallOptions options = {}) const;
    common::v1::Empty cancel(const services::v1::CancelQueryRequest& request,
        CallOptions options = {}) const;
    common::v1::Empty close(const services::v1::CloseQueryRequest& request,
        CallOptions options = {}) const;
    common::v1::Empty disconnect(const services::v1::DisconnectRequest& request,
        CallOptions options = {}) const;
    services::v1::GetSessionContextResponse session_context(const services::v1::GetSessionContextRequest& request,
        CallOptions options = {}) const;

private:
    template<class Stub, class Request, class Response>
    Response call(Stub& stub,
                  grpc::Status (Stub::*method)(grpc::ClientContext*, const Request&, Response*),
                  const Request& request, CallOptions options) const;

    std::unique_ptr<services::v1::SystemService::Stub> system_;
    std::unique_ptr<services::v1::ConnectionService::Stub> connection_;
    std::unique_ptr<services::v1::QueryService::Stub> query_;
    std::string token_;
};

} // namespace sqarvo::rpc
