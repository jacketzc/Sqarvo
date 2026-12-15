#include "local_client.hpp"

#define WIN32_LEAN_AND_MEAN
#define NOMINMAX
#include <windows.h>

#include <array>
#include <charconv>
#include <filesystem>
#include <future>
#include <iostream>
#include <span>

namespace {

using namespace std::chrono_literals;
using namespace sqarvo::common::v1;
using namespace sqarvo::services::v1;
using sqarvo::rpc::CallOptions;
using sqarvo::rpc::LocalClient;
using sqarvo::rpc::RpcError;

struct AssertionFailure { const char* message; };

void require(bool condition, const char* assertion) {
    if (!condition) {
        throw AssertionFailure{assertion};
    }
}

template<class Call>
void expect_error(Call call, grpc::StatusCode status, const char* assertion,
                  std::string_view code = {}, bool not_dispatched = false) {
    try {
        call();
    } catch (const RpcError& error) {
        require(error.status() == status && (code.empty() || error.code() == code), assertion);
        require(error.not_dispatched() == not_dispatched, "unexpected RPC dispatch marker");
        return;
    }
    throw AssertionFailure{assertion};
}

// Read a bounded protocol line without echoing input.
std::string_view read_line(HANDLE input, std::span<char> buffer) {
    for (std::size_t size = 0; size < buffer.size(); ++size) {
        DWORD read = 0;
        require(ReadFile(input, &buffer[size], 1, &read, nullptr) && read == 1,
                "incomplete fixture input");
        if (buffer[size] == '\n') {
            return {buffer.data(), size && buffer[size - 1] == '\r' ? size - 1 : size};
        }
    }
    throw AssertionFailure{"oversized fixture input"};
}

void await_fetch_ready(HANDLE input, const std::string& session,
                       const std::future<FetchBatchResponse>& fetch) {
    // Proxy consumes this line privately and replies after the service acquires the fetch lock.
    std::cout << "FETCH " << session << '\n' << std::flush;
    require(static_cast<bool>(std::cout), "could not signal fixture fetch");
    std::array<char, 7> reply{};
    require(read_line(input, reply) == "READY", "expected fixture READY");
    require(fetch.wait_for(0ms) == std::future_status::timeout, "fetch finished before cancellation");
}

struct TokenBuffer {
    std::array<char, 258> bytes{};
    ~TokenBuffer() { SecureZeroMemory(bytes.data(), bytes.size()); }
};

std::string database_path(const wchar_t* argument) {
    const std::filesystem::path path(argument);
    const auto root = path.root_name().native();
    require(path.is_absolute() && root.size() == 2 && root.back() == L':' &&
            path.native().find(L':', 2) == std::wstring::npos && path.has_filename(),
            "expected an absolute local SQLite path");
    require(GetDriveTypeW(path.root_path().c_str()) == DRIVE_FIXED ||
            GetDriveTypeW(path.root_path().c_str()) == DRIVE_RAMDISK,
            "expected a local fixture drive");
    require(GetFileAttributesW(path.c_str()) == INVALID_FILE_ATTRIBUTES &&
            GetLastError() == ERROR_FILE_NOT_FOUND, "expected a new SQLite fixture path");
    const auto utf8 = path.u8string();
    return {utf8.begin(), utf8.end()};
}

void close_query(const LocalClient& client, const std::string& id) {
    CloseQueryRequest request;
    request.set_query_id(id);
    client.close(request);
}

FetchBatchRequest next_batch(const ExecuteQueryResponse& page, unsigned rows) {
    require(!page.query_id().empty() && page.has_more() && !page.page_token().empty(),
            "expected an open cursor");
    FetchBatchRequest request;
    request.set_query_id(page.query_id());
    request.set_page_token(page.page_token());
    request.set_max_rows(rows);
    return request;
}

void check_queries(const LocalClient& client, const std::string& session, HANDLE input) {
    ExecuteQueryRequest query;
    query.set_session_id(session);
    query.set_auto_commit(true);
    query.set_timeout_millis(5000);
    for (const auto* sql : {"CREATE TABLE smoke(id INTEGER PRIMARY KEY, name TEXT)",
                            "INSERT INTO smoke(name) VALUES ('alpha'),(''),(NULL)"}) {
        query.set_sql(sql);
        close_query(client, client.execute(query).query_id());
    }

    query.set_sql("SELECT id, name, CAST(id AS REAL), X'00FF' FROM smoke ORDER BY id");
    query.set_max_rows_per_batch(2);
    const auto first = client.execute(query);
    require(first.rows_size() == 2 && first.statements_size() == 1 &&
            first.statements(0).result_meta().columns_size() == 4 &&
            first.rows(0).values_size() == 4 && first.rows(1).values_size() == 4,
            "first batch and metadata");
    const auto& row = first.rows(0);
    const auto& empty = first.rows(1).values(1);
    require(row.values(0).kind() == VALUE_KIND_INT64 && row.values(0).int64_value() == 1 &&
            row.values(1).kind() == VALUE_KIND_TEXT && row.values(1).text_value() == "alpha" &&
            row.values(2).kind() == VALUE_KIND_FLOAT64 && row.values(2).float64_value() == 1.0 &&
            row.values(3).kind() == VALUE_KIND_BYTES && row.values(3).bytes_value() == std::string("\0\xff", 2) &&
            empty.kind() == VALUE_KIND_TEXT && empty.has_text_value() && empty.text_value().empty(),
            "first batch retains typed values and empty text");

    const auto tail = client.fetch(next_batch(first, 2));
    require(tail.rows_size() == 1 && tail.rows(0).values_size() == 4 &&
            tail.rows(0).values(0).int64_value() == 3 &&
            tail.rows(0).values(1).kind() == VALUE_KIND_NULL &&
            !tail.has_more() && tail.complete() && tail.page_token().empty(), "final batch and NULL");
    close_query(client, first.query_id());

    const auto open = client.execute(query);
    const auto closed_batch = next_batch(open, 2);
    close_query(client, open.query_id());
    expect_error([&] { client.fetch(closed_batch); }, grpc::StatusCode::NOT_FOUND,
                 "closed cursor lookup", "query.not_found");
    std::cout << "PASS typed batches and cursor close\n";

    // SQLite fetches one row ahead. The third row keeps the second fetch busy
    // until either Cancel or the client-side deadline/stop interrupts it.
    query.set_max_rows_per_batch(1);
    query.set_sql(R"(
        SELECT CASE WHEN id = 3 THEN (
            WITH RECURSIVE numbers(n) AS (
                VALUES (1) UNION ALL SELECT n + 1 FROM numbers WHERE n < 1000000000
            ) SELECT sum(n) FROM numbers
        ) ELSE id END FROM smoke ORDER BY id
    )");

    const auto slow = next_batch(client.execute(query), 1);
    CancelQueryRequest cancel;
    cancel.set_query_id(slow.query_id());
    auto pending = std::async(std::launch::async, [&] { return client.fetch(slow); });
    await_fetch_ready(input, session, pending);
    client.cancel(cancel);
    client.cancel(cancel);
    expect_error([&] { pending.get(); }, grpc::StatusCode::CANCELLED,
                 "server cancelled pending fetch", "query.cancelled");
    close_query(client, slow.query_id());
    std::cout << "PASS idempotent Cancel and stable cancellation code\n";

    const auto timed = next_batch(client.execute(query), 1);
    expect_error([&] { client.fetch(timed, CallOptions{150ms}); },
                 grpc::StatusCode::DEADLINE_EXCEEDED, "client deadline");
    cancel.set_query_id(timed.query_id());
    client.cancel(cancel);
    close_query(client, timed.query_id());

    const auto stopped = next_batch(client.execute(query), 1);
    std::stop_source stop;
    auto stopping = std::async(std::launch::async, [&] {
        return client.fetch(stopped, CallOptions{5s, stop.get_token()});
    });
    await_fetch_ready(input, session, stopping);
    stop.request_stop();
    expect_error([&] { stopping.get(); }, grpc::StatusCode::CANCELLED, "stop_token interrupts fetch");
    cancel.set_query_id(stopped.query_id());
    client.cancel(cancel);
    close_query(client, stopped.query_id());
    std::cout << "PASS client deadline and stop_token\n";
}

} // namespace

int wmain(int argc, wchar_t** argv) {
    try {
        require(argc == 2, "expected one SQLite fixture path");
        const auto path = database_path(argv[1]);

        const auto input = GetStdHandle(STD_INPUT_HANDLE);
        require(GetFileType(input) == FILE_TYPE_PIPE, "expected piped fixture input");
        std::array<char, 7> port_buffer{};
        const auto port_line = read_line(input, port_buffer);
        const auto end = port_line.data() + port_line.size();
        std::uint16_t port{};
        const auto [ptr, error] = std::from_chars(port_line.data(), end, port);
        require(error == std::errc{} && ptr == end && port != 0, "invalid fixture port");

        TokenBuffer token;
        const auto credential = read_line(input, token.bytes);
        require(!credential.empty(), "missing fixture credential");
        const LocalClient client(port, credential);
        const LocalClient wrong_token(port, credential == "invalid" ? "rejected" : "invalid");
        SecureZeroMemory(token.bytes.data(), token.bytes.size());

        const LocalClient unauthenticated(port, {});
        std::stop_source preflight_stop;
        preflight_stop.request_stop();
        expect_error([&] { client.version({}, CallOptions{5s, preflight_stop.get_token()}); },
                     grpc::StatusCode::CANCELLED, "preflight stop", {}, true);
        for (const auto timeout : {0ms, -1ms}) {
            expect_error([&] { client.version({}, CallOptions{timeout}); },
                         grpc::StatusCode::DEADLINE_EXCEEDED, "preflight timeout", {}, true);
        }
        std::cout << "PASS local RPC preflight dispatch markers\n";
        expect_error([&] { unauthenticated.version({}); }, grpc::StatusCode::UNAUTHENTICATED,
                     "server rejects unauthenticated handshake");
        expect_error([&] { wrong_token.version({}); }, grpc::StatusCode::UNAUTHENTICATED,
                     "server rejects incorrect fixture token");
        const auto version = client.version({});
        require(version.protocol_version() == "v1" && !version.service_version().empty(),
                "compatible protocol handshake");
        std::cout << "PASS authentication and v1 handshake\n";

        ConnectRequest connect;
        connect.mutable_params()->set_driver_id("sqlite");
        connect.mutable_params()->set_host(path);
        connect.set_display_name("Windows RPC smoke");
        const auto connection = client.connect(connect);
        DisconnectRequest disconnect;
        disconnect.set_connection_id(connection.connection_id());
        try {
            require(connection.driver_id() == "sqlite" && !connection.session_id().empty() &&
                    !connection.connection_id().empty(), "SQLite session opened");
            check_queries(client, connection.session_id(), input);
        } catch (...) {
            try {
                client.disconnect(disconnect);
            } catch (...) {
                std::cerr << "FAIL fixture session cleanup\n";
            }
            throw;
        }
        client.disconnect(disconnect);
        GetSessionContextRequest context;
        context.set_session_id(connection.session_id());
        expect_error([&] { client.session_context(context); }, grpc::StatusCode::NOT_FOUND,
                     "disconnected session lookup", "session.not_found");
        std::cout << "PASS SQLite session disconnected\nSMOKE_RESULT ok=1\n";
        return 0;
    } catch (const RpcError& error) {
        std::cerr << "FAIL unexpected RPC status=" << static_cast<int>(error.status()) << '\n';
    } catch (const AssertionFailure& error) {
        std::cerr << "FAIL " << error.message << '\n';
    } catch (...) {
        std::cerr << "FAIL fixture exception\n";
    }
    return 1;
}
