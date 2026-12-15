#define WIN32_LEAN_AND_MEAN
#define NOMINMAX
#include "query.hpp"

#include <windows.h>
#include <array>
#include <charconv>
#include <filesystem>
#include <iostream>
#include <string_view>

using namespace sqarvo::rpc;
namespace api = sqarvo::services::v1;

namespace {

void check(bool condition) {
    if (!condition) {
        throw std::runtime_error("Query assertion failed");
    }
}

template<class T>
T take(Query& query) {
    const auto end = std::chrono::steady_clock::now() + std::chrono::seconds(20);
    while (std::chrono::steady_clock::now() < end) {
        if (auto event = query.take()) {
            return std::get<T>(std::move(*event));
        }
        std::this_thread::sleep_for(std::chrono::milliseconds(5));
    }
    throw std::runtime_error("Query event timed out");
}

void fixture(const std::shared_ptr<const LocalClient>& client, const std::string& session) {
    api::ExecuteQueryRequest request;
    request.set_session_id(session);
    request.set_auto_commit(true);
    request.set_max_rows_per_batch(1);
    request.set_sql("SELECT 11 UNION ALL SELECT 12 UNION ALL SELECT 13; SELECT X'00FF'");
    Query query(client, std::move(request));
    const auto first = take<api::ExecuteQueryResponse>(query);
    check(!first.query_id().empty() && first.statements_size() == 2 &&
          first.rows_size() == 1 && first.has_more());
    check(first.rows(0).values(0).int64_value() == 11);
    const auto index = first.statements(0).statement_index();
    const auto other = first.statements(1).statement_index();
    check(!query.fetch(999) && query.fetch(other) && !query.fetch(index));
    const auto second = take<QueryBatch>(query);
    check(second.query_id == first.query_id() && second.statement_index == other &&
          second.response.rows_size() == 1 &&
          second.response.rows(0).values(0).bytes_value() == std::string("\0\xff", 2));
    check(query.fetch(index));
    const auto next = take<QueryBatch>(query);
    check(next.query_id == first.query_id() && next.statement_index == index &&
          next.response.rows_size() == 1 && next.response.has_more() &&
          next.response.rows(0).values(0).int64_value() == 12);

    query.close();
    const auto closed = take<QuerySettlement>(query);
    check(closed.reason == QuerySettlement::Reason::closed &&
          closed.query_id == first.query_id() && !closed.close_error &&
          !closed.operation_error && !query.fetch(index));
    api::FetchBatchRequest probe;
    probe.set_query_id(closed.query_id);
    probe.set_statement_index(index);
    probe.set_page_token(next.response.page_token());
    try {
        client->fetch(probe);
    } catch (const RpcError& error) {
        check(error.status() == grpc::StatusCode::NOT_FOUND && error.code() == "query.not_found");
        return;
    }
    throw std::runtime_error("Closed cursor was still readable");
}

std::string database_path(const wchar_t* argument) {
    const std::filesystem::path path(argument);
    const auto root = path.root_name().native();
    check(path.is_absolute() && root.size() == 2 && root.back() == L':' &&
          path.native().find(L':', 2) == std::wstring::npos && path.has_filename());
    const auto drive = GetDriveTypeW(path.root_path().c_str());
    check(drive == DRIVE_FIXED || drive == DRIVE_RAMDISK);
    check(GetFileAttributesW(path.c_str()) == INVALID_FILE_ATTRIBUTES &&
          GetLastError() == ERROR_FILE_NOT_FOUND);
    const auto utf8 = path.u8string();
    return {utf8.begin(), utf8.end()};
}

void check_cancel_and_failure(const std::shared_ptr<const LocalClient>& client,
                              const std::string& session) {
    api::ExecuteQueryRequest request;
    request.set_session_id(session);
    request.set_auto_commit(true);
    request.set_max_rows_per_batch(1);
    request.set_sql("SELECT 21 UNION ALL SELECT 22");
    Query query(client, request);
    const auto published = take<api::ExecuteQueryResponse>(query);
    check(published.has_more());
    query.cancel();
    query.cancel();
    const auto cancelled = take<QuerySettlement>(query);
    check(cancelled.reason == QuerySettlement::Reason::cancelled &&
          !cancelled.query_id.empty() && cancelled.query_id == published.query_id() &&
          !cancelled.execute_unconfirmed && !cancelled.operation_error &&
          !cancelled.cancel_error && !cancelled.close_error);
    check(!query.fetch(published.statements(0).statement_index()) &&
          !query.take() && published.rows_size() == 1 &&
          published.rows(0).values(0).int64_value() == 21);

    request.set_sql("SELECT FROM");
    Query failing(client, std::move(request));
    const auto failed = take<QuerySettlement>(failing);
    check(failed.reason == QuerySettlement::Reason::failed && failed.operation_error &&
          failed.query_id.empty() && !failing.fetch(0) && !failing.take());
    try {
        std::rethrow_exception(failed.operation_error);
    } catch (const RpcError& error) {
        check(error.status() != grpc::StatusCode::OK);
    }
}

void await_ready() {
    std::array<char, 8> reply{};
    check(static_cast<bool>(std::cin.getline(reply.data(), reply.size())) &&
          std::string_view(reply.data()) == "READY");
}

void check_inflight_stop(const std::shared_ptr<const LocalClient>& client,
                         const std::string& session, QuerySettlement::Reason expected) {
    using Reason = QuerySettlement::Reason;
    api::ExecuteQueryRequest request;
    request.set_session_id(session);
    request.set_auto_commit(true);
    for (const auto* sql : {"CREATE TABLE IF NOT EXISTS slow_fetch(id INTEGER PRIMARY KEY)",
                            "INSERT OR IGNORE INTO slow_fetch VALUES (1), (2), (3)"}) {
        request.set_sql(sql);
        api::CloseQueryRequest close;
        close.set_query_id(client->execute(request).query_id());
        check(!close.query_id().empty());
        client->close(close);
    }

    // SQLite reads one row ahead. Only the continuation reaches the slow row.
    request.set_max_rows_per_batch(1);
    request.set_sql(R"(
        SELECT CASE WHEN id = 3 THEN (
            WITH RECURSIVE numbers(n) AS (
                VALUES (1) UNION ALL SELECT n + 1 FROM numbers WHERE n < 1000000000
            ) SELECT sum(n) FROM numbers
        ) ELSE id END FROM slow_fetch ORDER BY id
    )");
    Query query(client, std::move(request));
    const auto first = take<api::ExecuteQueryResponse>(query);
    check(!first.query_id().empty() && first.has_more() && first.statements_size() == 1);
    const auto index = first.statements(0).statement_index();
    check(query.fetch(index));
    const auto scenario = expected == Reason::cancelled ? "cancel" :
                          expected == Reason::closed ? "close" : "timeout";
    std::cout << "FETCH " << scenario << " " << session << std::endl;
    await_ready();
    if (expected == Reason::cancelled) {
        query.cancel();
    } else if (expected == Reason::closed) {
        query.close();
    }

    const auto settled = take<QuerySettlement>(query);
    check(settled.reason == expected &&
          settled.query_id == first.query_id() && !settled.execute_unconfirmed &&
          settled.operation_error && !settled.cancel_error && !settled.close_error);
    try {
        std::rethrow_exception(settled.operation_error);
    } catch (const RpcError& error) {
        // ClientContext cancellation may arrive before server error trailers.
        check(!error.not_dispatched());
        if (expected == Reason::failed) {
            check(error.status() == grpc::StatusCode::DEADLINE_EXCEEDED);
        } else {
            check(error.status() == grpc::StatusCode::CANCELLED &&
                  (error.code().empty() || error.code() == "query.cancelled"));
        }
    }
    check(first.rows_size() == 1 && first.rows(0).values(0).int64_value() == 1 &&
          !query.fetch(index) && !query.take());

    api::ExecuteQueryRequest probe;
    probe.set_session_id(session);
    probe.set_auto_commit(true);
    probe.set_sql("SELECT 42");
    auto response = client->execute(probe);
    check(response.rows_size() == 1 && response.rows(0).values(0).int64_value() == 42);
    api::CloseQueryRequest close;
    close.set_query_id(response.query_id());
    client->close(close);
    std::cout << "DRAIN" << std::endl;
    await_ready();
}

struct Token {
    std::array<char, 258> bytes{};
    ~Token() { SecureZeroMemory(bytes.data(), bytes.size()); }
};

} // namespace

// Drive the publication boundary directly, without a channel or scheduler race.
namespace sqarvo::rpc {
struct QueryTest {
    static void check_execute_rejection() {
        using Code = grpc::StatusCode;
        api::ExecuteQueryRequest request;
        check(Query::execute_rejected(request, RpcError(Code::INVALID_ARGUMENT, {})));
        for (auto status : {Code::CANCELLED, Code::DEADLINE_EXCEEDED, Code::UNAVAILABLE}) {
            check(!Query::execute_rejected(request, RpcError(status, {})));
        }
        request.set_sql("SELECT 1");
        check(Query::execute_rejected(request, RpcError(Code::CANCELLED, {}, true)));
        check(!Query::execute_rejected(request, RpcError(Code::INVALID_ARGUMENT, {})));
        check(!Query::execute_rejected(request, RpcError(Code::INVALID_ARGUMENT, "query.failed")));
    }

    static void check_cleanup_after_take() {
        for (int failure : {0, 1, 2}) {
            Query query;
            query.worker_ = std::thread([&] {
                QuerySettlement result{QuerySettlement::Reason::closed};
                result.execute_unconfirmed = failure == 1;
                if (failure == 2) {
                    result.close_error = std::make_exception_ptr(
                        RpcError(grpc::StatusCode::FAILED_PRECONDITION, {}));
                }
                query.settle(std::move(result));
            });
            const auto result = take<QuerySettlement>(query);
            check(result.execute_unconfirmed == (failure == 1) &&
                  bool(result.close_error) == (failure == 2));
            check(!query.take() && query.drain() == (failure != 0));
        }
    }

    static void check_publication() {
        Query closed;
        closed.publish(QueryBatch{"kept", 0, {}});
        closed.worker_ = std::thread([&] {
            std::unique_lock lock(closed.mutex_);
            closed.ready_.wait(lock, [&] { return closed.intent_ != Query::Stop::none; });
            lock.unlock();
            closed.publish(QueryBatch{"late", 0, {}});
        });
        closed.drain();
        check(!closed.worker_.joinable());
        auto kept = closed.take();
        check(kept && std::get<QueryBatch>(*kept).query_id == "kept");
        closed.publish(api::ExecuteQueryResponse{});
        check(!closed.take() && !closed.fetch(0));

        Query cancelled;
        cancelled.cancel();
        cancelled.publish(QueryBatch{"late", 0, {}});
        check(!cancelled.take());

        // A signalled wait handle models a child that exited between batches.
        Query exited;
        exited.child_ = CreateEventW(nullptr, TRUE, FALSE, nullptr);
        check(exited.child_ != nullptr);
        exited.cursors_.emplace(0, "cursor");
        exited.publish(QueryBatch{"first", 0, {}});
        check(SetEvent(exited.child_) && exited.take() && !exited.fetch(0));
        try {
            exited.publish(QueryBatch{"late", 0, {}});
            check(false);
        } catch (const RpcError& error) {
            check(error.status() == grpc::StatusCode::UNAVAILABLE && !exited.take());
        }
        CloseHandle(exited.child_);
    }
};
} // namespace sqarvo::rpc

int wmain(int argc, wchar_t** argv) {
    try {
        if (argc == 2 && std::wstring_view(argv[1]) == L"--offline") {
            QueryTest::check_publication();
            QueryTest::check_execute_rejection();
            std::cout << "PASS Execute preflight and empty SQL distinguished from uncertain outcomes\n";
            QueryTest::check_cleanup_after_take();
            std::cout << "PASS owner cleanup decision survives settlement consumption\n";
            std::cout << "PASS worker drain, retained batches and late result rejection on close, cancel and exit\n";
            try {
                Query invalid(nullptr, {});
            } catch (const std::invalid_argument&) {
                std::cout << "PASS missing client rejected\n";
                return 0;
            }
            return 1;
        }

        if (argc != 4 || std::wstring_view(argv[1]) != L"--isolated-sqlite") {
            std::cerr << "Usage: sqarvo_query_test --isolated-sqlite PORT DATABASE < fixture-token\n";
            return 2;
        }
        const auto path = database_path(argv[3]);
        const std::wstring_view wide_port(argv[2]);
        check(!wide_port.empty() && wide_port.size() <= 5 &&
              wide_port.find_first_not_of(L"0123456789") == std::wstring_view::npos);
        const std::string port_text(wide_port.begin(), wide_port.end());
        std::uint16_t port{};
        const auto end = port_text.data() + port_text.size();
        const auto [ptr, error] = std::from_chars(port_text.data(), end, port);
        check(error == std::errc{} && ptr == end && port != 0);
        std::shared_ptr<const LocalClient> client;
        {
            Token token;
            check(static_cast<bool>(std::cin.getline(token.bytes.data(), token.bytes.size())));
            check(token.bytes.front() != '\0');
            client = std::make_shared<LocalClient>(port, token.bytes.data());
        }
        check(client->version({}).protocol_version() == "v1");
        api::ConnectRequest connect;
        connect.mutable_params()->set_driver_id("sqlite");
        connect.mutable_params()->set_host(path);
        const auto connection = client->connect(connect);
        api::DisconnectRequest disconnect;
        disconnect.set_connection_id(connection.connection_id());
        try {
            fixture(client, connection.session_id());
            check_cancel_and_failure(client, connection.session_id());
            for (auto reason : {QuerySettlement::Reason::cancelled,
                                QuerySettlement::Reason::closed,
                                QuerySettlement::Reason::failed}) {
                check_inflight_stop(client, connection.session_id(), reason);
            }
        } catch (...) {
            try {
                client->disconnect(disconnect);
            } catch (...) {
                std::cerr << "FAIL fixture disconnect\n";
            }
            throw;
        }
        client->disconnect(disconnect);
        std::cout << "PASS typed SQLite batches, multi-result routing, cursor close, in-flight cancel and error settlement\n";
        return 0;
    } catch (const RpcError& error) {
        std::cerr << "FAIL RPC status " << static_cast<int>(error.status()) << '\n';
    } catch (const std::exception&) {
        std::cerr << "FAIL query test\n";
    }
    return 1;
}
