#pragma once

#include "local_client.hpp"

#include <windows.h>
#include <condition_variable>
#include <exception>
#include <map>
#include <mutex>
#include <optional>
#include <thread>
#include <variant>

namespace sqarvo::rpc {

struct QueryBatch {
    std::string query_id;
    std::uint32_t statement_index;
    services::v1::FetchBatchResponse response;
};

struct QuerySettlement {
    enum class Reason { closed, cancelled, failed };
    Reason reason;
    std::string query_id;
    // If Execute failed in flight, its outcome and server ID may be unknown.
    bool execute_unconfirmed{};
    std::exception_ptr operation_error;
    std::exception_ptr cancel_error;
    std::exception_ptr close_error;
};

using QueryEvent = std::variant<services::v1::ExecuteQueryResponse, QueryBatch, QuerySettlement>;

// One immutable execution per instance. The owner associates events with its
// own session and generation and retains any pages it needs.
class Query final {
public:
    Query(std::shared_ptr<const LocalClient> client, services::v1::ExecuteQueryRequest request);
    // Requests close and joins. Destroy off the UI thread.
    ~Query();

    std::optional<QueryEvent> take();
    // Accepts one demand only after the preceding event has been consumed.
    bool fetch(std::uint32_t statement_index);
    void cancel();
    void close();

private:
    friend class Companion;
    friend struct QueryTest;
    using Execute = services::v1::ExecuteQueryResponse (*)(
        const LocalClient&, const services::v1::ExecuteQueryRequest&, CallOptions);
    static services::v1::ExecuteQueryResponse execute_rpc(
        const LocalClient& client, const services::v1::ExecuteQueryRequest& request, CallOptions options);
    static bool execute_rejected(const services::v1::ExecuteQueryRequest& request, const RpcError& error);
    Query() = default;
    Query(std::shared_ptr<const LocalClient> client, services::v1::ExecuteQueryRequest request,
          HANDLE child, Execute execute);
    bool running() const noexcept;
    void require_running() const;
    // Only the owning background thread joins. True requires session cleanup.
    bool drain();
    void settle(QuerySettlement result);
    enum class Stop { none, close, cancel };
    void finish(Stop intent);
    void run(const LocalClient& client, const services::v1::ExecuteQueryRequest& request, Execute execute);
    void publish(QueryEvent event);

    std::mutex mutex_;
    std::condition_variable ready_;
    std::stop_source stop_;
    Stop intent_{Stop::none};
    bool idle_{};
    // Worker owns mutation while idle_ is false.
    std::map<std::uint32_t, std::string> cursors_;
    std::optional<std::uint32_t> demand_;
    std::optional<QueryEvent> event_;
    std::optional<QuerySettlement> settlement_;
    // Written once by the worker, read after join even if take() moved the event.
    bool needs_disconnect_{};
    // Borrowed only until drain joins, before Companion drops the process.
    HANDLE child_{};
    std::thread worker_;
};

} // namespace sqarvo::rpc
