#include "query.hpp"

#include <stdexcept>
#include <utility>

namespace sqarvo::rpc {
namespace api = services::v1;

api::ExecuteQueryResponse Query::execute_rpc(const LocalClient& client,
                                           const api::ExecuteQueryRequest& request, CallOptions options) {
    return client.execute(request, options);
}

bool Query::execute_rejected(const api::ExecuteQueryRequest& request, const RpcError& error) {
    // execute_sql rejects empty SQL before register_execution. A driver may
    // also return INVALID_ARGUMENT after registration for a nonempty request.
    return error.not_dispatched() || (request.sql().empty() &&
           error.status() == grpc::StatusCode::INVALID_ARGUMENT && error.code().empty());
}

Query::Query(std::shared_ptr<const LocalClient> client, api::ExecuteQueryRequest request)
    : Query(std::move(client), std::move(request), nullptr, execute_rpc) {}

Query::Query(std::shared_ptr<const LocalClient> client, api::ExecuteQueryRequest request,
             HANDLE child, Execute execute)
    : child_(child) {
    if (!client) {
        throw std::invalid_argument("Query requires a client");
    }
    worker_ = std::thread([this, client = std::move(client), request = std::move(request), execute] {
        run(*client, request, execute);
    });
}

bool Query::running() const noexcept {
    return !child_ || WaitForSingleObject(child_, 0) == WAIT_TIMEOUT;
}

void Query::require_running() const {
    if (!running()) throw RpcError(grpc::StatusCode::UNAVAILABLE, {}, true);
}

Query::~Query() {
    drain();
}

bool Query::drain() {
    if (worker_.joinable()) {
        close();
        worker_.join();
        std::lock_guard lock(mutex_);
        child_ = nullptr;
    }
    return needs_disconnect_;
}

std::optional<QueryEvent> Query::take() {
    std::lock_guard lock(mutex_);
    if (event_) {
        return std::exchange(event_, std::nullopt);
    }
    if (settlement_) {
        return QueryEvent{std::move(*std::exchange(settlement_, std::nullopt))};
    }
    return std::nullopt;
}

bool Query::fetch(std::uint32_t statement_index) {
    std::lock_guard lock(mutex_);
    if (!idle_ || event_ || intent_ != Stop::none || !running() || !cursors_.contains(statement_index)) {
        return false;
    }
    idle_ = false;
    demand_ = statement_index;
    ready_.notify_one();
    return true;
}

void Query::cancel() { finish(Stop::cancel); }
void Query::close() { finish(Stop::close); }

void Query::finish(Stop intent) {
    {
        std::lock_guard lock(mutex_);
        if (intent_ != Stop::none) {
            return;
        }
        intent_ = intent;
    }
    stop_.request_stop();
    ready_.notify_one();
}

void Query::publish(QueryEvent event) {
    std::lock_guard lock(mutex_);
    // Finish and publication share a linearization point. Keep an earlier
    // unread event, but never enqueue a successful RPC that lost this race.
    if (intent_ != Stop::none) return;
    if (!running()) throw RpcError(grpc::StatusCode::UNAVAILABLE, {});
    event_ = std::move(event);
    idle_ = true;
}

void Query::run(const LocalClient& client, const api::ExecuteQueryRequest& request, Execute execute) {
    using Reason = QuerySettlement::Reason;
    QuerySettlement result{Reason::closed};
    bool fetch_interrupted = false;
    CallOptions options;
    options.stop = stop_.get_token();
    if (request.timeout_millis()) {
        options.timeout += std::chrono::milliseconds(request.timeout_millis());
    }
    try {
        if (!options.stop.stop_requested()) {
            require_running();
            result.execute_unconfirmed = true;
            auto first = execute(client, request, options);
            result.query_id = first.query_id();
            if (result.query_id.empty()) {
                throw std::runtime_error("Missing query ID");
            }
            result.execute_unconfirmed = false;

            bool first_result = true;
            for (const auto& statement : first.statements()) {
                if (!statement.has_result_set()) {
                    continue;
                }
                if (!first_result || first.has_more()) {
                    cursors_.emplace(statement.statement_index(),
                                    first_result ? first.page_token() : "");
                }
                first_result = false;
            }
            publish(std::move(first));
            options.timeout = CallOptions{}.timeout;

            for (;;) {
                std::unique_lock lock(mutex_);
                // An idle cursor must also settle if the child exits between RPCs.
                while (!demand_ && intent_ == Stop::none && running()) {
                    if (child_) ready_.wait_for(lock, std::chrono::milliseconds(250));
                    else ready_.wait(lock);
                }
                if (intent_ != Stop::none) {
                    break;
                }
                require_running();
                const auto index = *std::exchange(demand_, std::nullopt);
                lock.unlock();
                auto cursor = cursors_.find(index);
                api::FetchBatchRequest next;
                next.set_query_id(result.query_id);
                next.set_statement_index(index);
                next.set_page_token(cursor->second);
                next.set_max_rows(request.max_rows_per_batch());
                fetch_interrupted = true;
                auto batch = client.fetch(next, options);
                fetch_interrupted = false;
                if (batch.complete()) {
                    cursors_.clear();
                } else if (batch.has_more()) {
                    cursor->second = batch.page_token();
                } else {
                    cursors_.erase(cursor);
                }
                publish(QueryBatch{result.query_id, index, std::move(batch)});
            }
        }
    } catch (const RpcError& error) {
        fetch_interrupted = fetch_interrupted && !error.not_dispatched();
        result.execute_unconfirmed = result.execute_unconfirmed && !execute_rejected(request, error);
        result.operation_error = std::current_exception();
    } catch (...) {
        result.operation_error = std::current_exception();
    }

    Stop intent;
    {
        std::lock_guard lock(mutex_);
        idle_ = false;
        intent = intent_;
    }
    if (intent == Stop::cancel) {
        result.reason = Reason::cancelled;
    } else if (result.operation_error && intent == Stop::none) {
        result.reason = Reason::failed;
    }

    if (!result.query_id.empty()) {
        // Close queues behind the driver's Fetch. The RPC deadline or a local
        // stop may have ended our wait while the driver is still reading.
        if (intent == Stop::cancel || fetch_interrupted) {
            try {
                require_running();
                api::CancelQueryRequest cancel;
                cancel.set_query_id(result.query_id);
                client.cancel(cancel);
            } catch (...) {
                result.cancel_error = std::current_exception();
            }
        }
        try {
            require_running();
            api::CloseQueryRequest close;
            close.set_query_id(result.query_id);
            client.close(close);
        } catch (...) {
            result.close_error = std::current_exception();
        }
    }
    settle(std::move(result));
}

void Query::settle(QuerySettlement result) {
    std::lock_guard lock(mutex_);
    needs_disconnect_ = result.execute_unconfirmed || result.close_error;
    settlement_ = std::move(result);
}

} // namespace sqarvo::rpc
