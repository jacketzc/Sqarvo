#include "companion.hpp"
#include "endpoint.hpp"
#include "query.hpp"

#include <algorithm>
#include <iostream>

using namespace sqarvo::rpc;
using namespace std::chrono_literals;
namespace api = sqarvo::services::v1;

namespace {

void check(bool ok) {
    if (!ok) throw std::runtime_error("Companion assertion failed");
}

template<class F>
bool rejected(F operation) {
    try {
        operation();
    } catch (const std::logic_error&) {
        return true;
    }
    return false;
}

template<class T>
T take(Query& query) {
    const auto deadline = std::chrono::steady_clock::now() + 10s;
    while (std::chrono::steady_clock::now() < deadline) {
        if (auto event = query.take()) {
            return std::get<T>(std::move(*event));
        }
        std::this_thread::sleep_for(5ms);
    }
    throw std::runtime_error("Missing query event");
}

void check_drained(Query& query, const api::ExecuteQueryResponse& first, bool interrupted = false) {
    const auto event = query.take();
    check(event && std::holds_alternative<QuerySettlement>(*event));
    const auto& settled = std::get<QuerySettlement>(*event);
    check(settled.reason == QuerySettlement::Reason::closed &&
          settled.query_id == first.query_id() && !settled.execute_unconfirmed &&
          !settled.cancel_error && !settled.close_error &&
          !query.fetch(first.statements(0).statement_index()) && !query.take());
    check(first.rows_size() == 1 && first.rows(0).values(0).int64_value() == 1);
    if (settled.operation_error) {
        check(interrupted);
        try {
            std::rethrow_exception(settled.operation_error);
        } catch (const RpcError& error) {
            check(error.status() == grpc::StatusCode::CANCELLED);
        }
    }
}

} // namespace

namespace sqarvo::rpc {
struct CompanionTest {
    static std::shared_ptr<Query> lose_execute_reply(Companion& owner, api::ExecuteQueryRequest request) {
        return owner.start_query(std::move(request), [](const LocalClient& rpc,
            const api::ExecuteQueryRequest& sql, CallOptions options) -> api::ExecuteQueryResponse {
            // Only simulate receipt loss after the real server returned a live cursor.
            try {
                const auto first = rpc.execute(sql, options);
                check(!first.query_id().empty() && first.has_more() && first.rows_size() == 1 &&
                      first.rows(0).values(0).int64_value() == 1);
            } catch (const RpcError&) {
                throw std::runtime_error("Execute failed before reply loss");
            }
            throw RpcError(grpc::StatusCode::DEADLINE_EXCEEDED, {});
        });
    }

    static void check_connect_outcomes() {
        using Code = grpc::StatusCode;
        for (auto status : {Code::CANCELLED, Code::DEADLINE_EXCEEDED}) {
            check(Companion::connect_rejected(RpcError(status, {}, true)));
            check(!Companion::connect_rejected(RpcError(status, {})));
        }
        for (auto status : {Code::UNKNOWN, Code::UNAVAILABLE, Code::INTERNAL, Code::RESOURCE_EXHAUSTED}) {
            check(!Companion::connect_rejected(RpcError(status, {})));
        }
        check(Companion::connect_rejected(RpcError(Code::INVALID_ARGUMENT, {})));
        check(Companion::connect_rejected(RpcError(Code::NOT_FOUND, "driver.not_found")));
        std::cout << "PASS Connect preflight, business rejection and lost reply classification\n";
    }

    static void lose_reply(Companion& owner, const api::ConnectRequest& request) {
        bool registered = false;
        try {
            owner.open_session([&](const LocalClient& rpc) -> api::ConnectResponse {
                const auto response = rpc.connect(request);
                api::GetSessionContextRequest context;
                context.set_session_id(response.session_id());
                rpc.session_context(context);
                registered = true;
                // Drop both IDs before the owner receives them.
                throw RpcError(grpc::StatusCode::DEADLINE_EXCEEDED, {});
            });
            check(false);
        } catch (const RpcError& error) {
            check(registered && !error.not_dispatched() &&
                  error.status() == grpc::StatusCode::DEADLINE_EXCEEDED);
        }
        check(owner.disconnect_error() && rejected([&] { owner.connect(request); }) &&
              rejected([&] { owner.client(); }) && rejected([&] { owner.execute({}); }));
        try {
            owner.disconnect();
            check(false);
        } catch (const RpcError& error) {
            check(error.status() == grpc::StatusCode::DEADLINE_EXCEEDED);
        }
        check(rejected([&] { owner.connect(request); }));
        check(owner.stop_after_release(5000) == BackendProcess::StopResult::exited &&
              owner.disconnect_error());
        std::cout << "PASS registered session with lost Connect reply blocks reuse through shutdown\n";
    }
};
} // namespace sqarvo::rpc

namespace {

void check_uncertain_query(Companion& owner, const api::ConnectRequest& connect,
                           api::ExecuteQueryRequest request, bool fail_close) {
    auto query = fail_close ? owner.execute(request) : CompanionTest::lose_execute_reply(owner, request);
    if (fail_close) {
        check(take<api::ExecuteQueryResponse>(*query).has_more());
        query->close();
    }
    const auto settled = take<QuerySettlement>(*query);
    if (fail_close) {
        check(settled.close_error && !settled.operation_error && !settled.execute_unconfirmed);
        try {
            std::rethrow_exception(settled.close_error);
        } catch (const RpcError& error) {
            check(error.status() == grpc::StatusCode::FAILED_PRECONDITION);
        }
    } else {
        check(settled.reason == QuerySettlement::Reason::failed && settled.query_id.empty() &&
              settled.execute_unconfirmed && settled.operation_error && !settled.close_error);
        try {
            std::rethrow_exception(settled.operation_error);
        } catch (const RpcError& error) {
            check(!error.not_dispatched() && error.status() == grpc::StatusCode::DEADLINE_EXCEEDED);
        }
        std::cout << "PASS successful Execute with cursor followed by simulated reply loss\n";
    }
    check(!query->take());
    owner.close_query();
    owner.close_query();
    request.set_sql("SELECT 42");
    check(rejected([&] { owner.execute(request); }) && rejected([&] { owner.client(); }) &&
          rejected([&] { owner.connect(connect); }));
    owner.disconnect();
    check(!owner.disconnect_error());
    api::GetSessionContextRequest context;
    context.set_session_id(request.session_id());
    try {
        owner.client().session_context(context);
        check(false);
    } catch (const RpcError& error) {
        check(error.code() == "session.not_found");
    }
    const auto fresh = owner.connect(connect);
    check(fresh.session_id() != request.session_id() && rejected([&] { owner.execute(request); }));
    request.set_session_id(fresh.session_id());
    auto probe = owner.execute(request);
    const auto first = take<api::ExecuteQueryResponse>(*probe);
    check(first.rows_size() == 1 && first.rows(0).values(0).int64_value() == 42);
    owner.disconnect();
    check(bool(take<QuerySettlement>(*probe).close_error) == fail_close);
    check(owner.stop_after_release(5000) == BackendProcess::StopResult::exited &&
          !owner.disconnect_error());
    std::cout << "PASS consumed settlement blocks reuse until disconnect and fresh session\n";
}

void isolated_sqlite(const std::filesystem::path& install, const std::filesystem::path& root,
                     std::wstring_view version, std::wstring_view scenario) {
    check(!version.empty() && std::ranges::all_of(version, [](wchar_t ch) {
        return ch >= 33 && ch <= 126;
    }));
    Companion owner(install, root, std::string(version.begin(), version.end()), {10s});
    const auto db = root / (L"companion-" + std::to_wstring(GetCurrentProcessId()) + L".sqlite");
    const auto file = CreateFileW(db.c_str(), GENERIC_WRITE, 0, nullptr, CREATE_NEW, 0, nullptr);
    check(file != INVALID_HANDLE_VALUE);
    CloseHandle(file);
    const auto path = db.u8string();
    api::ConnectRequest connect;
    connect.mutable_params()->set_driver_id("sqlite");
    connect.mutable_params()->set_host(std::string(path.begin(), path.end()));
    try {
        owner.connect(connect, {0ms});
        check(false);
    } catch (const RpcError& error) {
        check(error.not_dispatched());
    }
    try {
        owner.connect({});
        check(false);
    } catch (const RpcError& error) {
        check(!error.not_dispatched() && error.status() == grpc::StatusCode::INVALID_ARGUMENT);
    }
    check(!owner.disconnect_error());
    if (scenario == L"connect-lost") return CompanionTest::lose_reply(owner, connect);
    api::ExecuteQueryRequest request;
    request.set_auto_commit(true);
    request.set_max_rows_per_batch(1);
    request.set_sql("SELECT 1 UNION ALL SELECT 2");
    check(rejected([&] { owner.execute(request); }));
    const auto session = owner.connect(connect);
    check(!session.session_id().empty() && !session.connection_id().empty());
    bool wrong_thread = false;
    std::thread other([&] { wrong_thread = rejected([&] { owner.execute(request); }); });
    other.join();
    check(wrong_thread && rejected([&] { owner.connect(connect); }));
    request.set_session_id("stale");
    check(rejected([&] { owner.execute(request); }));
    request.set_session_id(session.session_id());
    if (!scenario.empty()) {
        return check_uncertain_query(owner, connect, request, scenario == L"close-fail");
    }
    auto empty = request;
    empty.clear_sql();
    auto invalid = owner.execute(std::move(empty));
    const auto failure = take<QuerySettlement>(*invalid);
    check(failure.reason == QuerySettlement::Reason::failed && failure.operation_error &&
          failure.query_id.empty() && !failure.execute_unconfirmed && !failure.close_error);
    try {
        std::rethrow_exception(failure.operation_error);
    } catch (const RpcError& error) {
        check(!error.not_dispatched() && error.status() == grpc::StatusCode::INVALID_ARGUMENT);
    }
    owner.close_query();
    auto old = owner.execute(request);
    const auto first = take<api::ExecuteQueryResponse>(*old);
    check(first.has_more() && first.statements_size() == 1 &&
          rejected([&] { owner.execute(request); }));
    owner.close_query();
    check_drained(*old, first);
    std::cout << "PASS empty SQL rejected before registration, same session queried again\n";
    auto next = owner.execute(request);
    const auto again = take<api::ExecuteQueryResponse>(*next);
    check(again.query_id() != first.query_id() && again.statements_size() == 1);
    owner.disconnect();
    check_drained(*next, again);
    api::GetSessionContextRequest context;
    context.set_session_id(session.session_id());
    try {
        owner.client().session_context(context);
        check(false);
    } catch (const RpcError& error) {
        check(error.status() == grpc::StatusCode::NOT_FOUND && error.code() == "session.not_found");
    }
    std::cout << "PASS owner thread, session binding, cursor drain and disconnect\n";

    owner.connect(connect);
    check(rejected([&] { owner.execute(request); }));
    request.clear_session_id();
    // SQLite reads ahead one row. Only the continuation reaches the slow expression.
    request.set_sql(R"(
        SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT (
            WITH RECURSIVE numbers(n) AS (
                VALUES (1) UNION ALL SELECT n + 1 FROM numbers WHERE n < 1000000000
            ) SELECT sum(n) FROM numbers
        )
    )");
    auto active = owner.execute(request);
    const auto published = take<api::ExecuteQueryResponse>(*active);
    check(published.has_more() && published.statements_size() == 1 &&
          active->fetch(published.statements(0).statement_index()));
    // Give Fetch a chance to dispatch. The registry-backed test checks actual dispatch.
    std::this_thread::sleep_for(100ms);
    check(owner.stop_after_release(5000) == BackendProcess::StopResult::exited);
    check_drained(*active, published, true);
    check(!owner.disconnect_error() && rejected([&] { owner.execute(request); }) &&
          rejected([&] { owner.connect(connect); }) && rejected([&] { owner.client(); }));
    check(owner.stop_after_release(5000) == BackendProcess::StopResult::exited);
    std::cout << "PASS outstanding Fetch drained before shutdown, retained rows and rejected new work\n";
}

} // namespace

bool rejected_before_launch(CallOptions options, StartupFailure expected) {
    try {
        Companion companion({}, {}, "synthetic", options);
    } catch (const StartupError& error) {
        return error.reason == expected;
    }
    return false;
}

int wmain(int argc, wchar_t** argv) {
    try {
        if (argc >= 2 && std::wstring_view(argv[1]) == L"--isolated-sqlite") {
            if (argc != 5 && argc != 6) return 1;
            const std::wstring_view scenario = argc == 6 ? argv[5] : L"";
            if (argc == 6 && scenario != L"connect-lost" && scenario != L"close-fail" &&
                scenario != L"execute-unconfirmed") return 1;
            isolated_sqlite(argv[2], argv[3], argv[4], scenario);
            return 0;
        }
        if (argc != 3) return 1;
        CompanionTest::check_connect_outcomes();
        std::stop_source stop;
        stop.request_stop();
        if (!rejected_before_launch({5s, stop.get_token()}, StartupFailure::cancelled) ||
            !rejected_before_launch({0ms}, StartupFailure::timed_out)) return 2;
        std::cout << "PASS pre-launch cancellation and deadline\n";

        // The existing Process fixture publishes only malformed synthetic data.
        try {
            Companion companion(argv[1], argv[2], "synthetic", {5s});
        } catch (const EndpointError& error) {
            if (error.reason != EndpointFailure::invalid_descriptor &&
                error.reason != EndpointFailure::unsafe_path) return 3;
            std::cout << "PASS synthetic publication rejected before RPC\n";
            return 0;
        }
        return 4;
    } catch (...) {
        std::cerr << "Unexpected companion test error\n";
        return 5;
    }
}
