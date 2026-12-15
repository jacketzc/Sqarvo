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

api::ExecuteQueryResponse first_batch(Query& query) {
    const auto deadline = std::chrono::steady_clock::now() + 10s;
    while (std::chrono::steady_clock::now() < deadline) {
        if (auto event = query.take()) {
            return std::get<api::ExecuteQueryResponse>(std::move(*event));
        }
        std::this_thread::sleep_for(5ms);
    }
    throw std::runtime_error("Missing first batch");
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

void isolated_sqlite(const std::filesystem::path& install, const std::filesystem::path& root,
                     std::wstring_view version) {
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
    auto old = owner.execute(request);
    const auto first = first_batch(*old);
    check(first.has_more() && first.statements_size() == 1 &&
          rejected([&] { owner.execute(request); }));
    owner.close_query();
    check_drained(*old, first);
    auto next = owner.execute(request);
    const auto again = first_batch(*next);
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
    const auto published = first_batch(*active);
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
            if (argc != 5) return 1;
            isolated_sqlite(argv[2], argv[3], argv[4]);
            return 0;
        }
        if (argc != 3) return 1;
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
