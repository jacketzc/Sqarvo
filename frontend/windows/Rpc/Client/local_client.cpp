#include "local_client.hpp"

#include <grpcpp/create_channel.h>
#include <grpcpp/security/credentials.h>

#define WIN32_LEAN_AND_MEAN
#define NOMINMAX
#include <windows.h>

#include <algorithm>

namespace sqarvo::rpc {

RpcError::RpcError(grpc::StatusCode status, std::string_view code, bool not_dispatched)
    : std::runtime_error("Local RPC failed"), status_(status), code_(code),
      not_dispatched_(not_dispatched) {}

LocalClient::LocalClient(std::uint16_t verified_port, std::string_view token) {
    if (verified_port == 0 || token.size() > 256 ||
        !std::ranges::all_of(token, [](unsigned char ch) { return ch >= 33 && ch <= 126; })) {
        throw std::invalid_argument("Invalid local RPC endpoint credentials");
    }

    grpc::ChannelArguments args;
    args.SetInt(GRPC_ARG_ENABLE_HTTP_PROXY, 0);
    // Disable configured and transparent retries, including for mutating RPCs.
    args.SetInt(GRPC_ARG_ENABLE_RETRIES, 0);
    args.SetInt(GRPC_ARG_SERVICE_CONFIG_DISABLE_RESOLUTION, 1);
    const auto channel = grpc::CreateCustomChannel(
        "127.0.0.1:" + std::to_string(verified_port), grpc::InsecureChannelCredentials(), args);
    system_ = services::v1::SystemService::NewStub(channel);
    connection_ = services::v1::ConnectionService::NewStub(channel);
    query_ = services::v1::QueryService::NewStub(channel);
    token_ = token;
}

LocalClient::~LocalClient() {
    SecureZeroMemory(token_.data(), token_.size());
}

template<class Stub, class Request, class Response>
Response LocalClient::call(Stub& stub,
                           grpc::Status (Stub::*method)(grpc::ClientContext*, const Request&, Response*),
                           const Request& request, CallOptions options) const {
    if (options.stop.stop_requested()) {
        throw RpcError(grpc::StatusCode::CANCELLED, {}, true);
    }
    if (options.timeout <= std::chrono::milliseconds::zero()) {
        throw RpcError(grpc::StatusCode::DEADLINE_EXCEEDED, {}, true);
    }

    grpc::ClientContext context;
    // Keep deadlines finite even when the caller supplies an extreme duration.
    constexpr auto max_timeout = std::chrono::duration_cast<std::chrono::milliseconds>(
        std::chrono::hours(24));
    context.set_deadline(std::chrono::system_clock::now() + std::min(options.timeout, max_timeout));
    if (!token_.empty()) {
        context.AddMetadata("x-sqarvo-token", token_);
    }
    const std::stop_callback cancel_call(options.stop, [&context] { context.TryCancel(); });

    Response response;
    const auto status = (stub.*method)(&context, request, &response);
    if (!status.ok()) {
        const auto& trailers = context.GetServerTrailingMetadata();
        const auto code = trailers.find("sqarvo-error-code");
        // Preserve the machine-readable code. Callers must not log remote metadata.
        throw RpcError(status.error_code(), code == trailers.end() ? std::string_view{} :
            std::string_view(code->second.data(), code->second.size()));
    }
    return response;
}

services::v1::VersionResponse LocalClient::version(
    const common::v1::Empty& request, CallOptions options) const {
    return call(*system_, &services::v1::SystemService::Stub::GetVersion, request, options);
}

services::v1::ConnectResponse LocalClient::connect(
    const services::v1::ConnectRequest& request, CallOptions options) const {
    return call(*connection_, &services::v1::ConnectionService::Stub::Connect, request, options);
}

services::v1::ExecuteQueryResponse LocalClient::execute(
    const services::v1::ExecuteQueryRequest& request, CallOptions options) const {
    return call(*query_, &services::v1::QueryService::Stub::Execute, request, options);
}

services::v1::FetchBatchResponse LocalClient::fetch(
    const services::v1::FetchBatchRequest& request, CallOptions options) const {
    return call(*query_, &services::v1::QueryService::Stub::FetchBatch, request, options);
}

common::v1::Empty LocalClient::cancel(
    const services::v1::CancelQueryRequest& request, CallOptions options) const {
    return call(*query_, &services::v1::QueryService::Stub::Cancel, request, options);
}

common::v1::Empty LocalClient::close(
    const services::v1::CloseQueryRequest& request, CallOptions options) const {
    return call(*query_, &services::v1::QueryService::Stub::Close, request, options);
}

common::v1::Empty LocalClient::disconnect(
    const services::v1::DisconnectRequest& request, CallOptions options) const {
    return call(*connection_, &services::v1::ConnectionService::Stub::Disconnect, request, options);
}

services::v1::GetSessionContextResponse LocalClient::session_context(
    const services::v1::GetSessionContextRequest& request, CallOptions options) const {
    return call(*connection_, &services::v1::ConnectionService::Stub::GetSessionContext, request, options);
}

} // namespace sqarvo::rpc
