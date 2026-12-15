#include "query.hpp"

#define WIN32_LEAN_AND_MEAN
#define NOMINMAX
#include <windows.h>
#include <array>
#include <charconv>
#include <cstring>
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

struct Token {
    std::array<char, 258> bytes{};
    ~Token() { SecureZeroMemory(bytes.data(), bytes.size()); }
};

} // namespace

int main(int argc, char** argv) {
    try {
        if (argc == 2 && std::string_view(argv[1]) == "--offline") {
            try {
                Query invalid(nullptr, {});
            } catch (const std::invalid_argument&) {
                std::cout << "PASS missing client rejected\n";
                return 0;
            }
            return 1;
        }

        if (argc != 3 || std::string_view(argv[1]) != "--isolated-sqlite") {
            std::cerr << "Usage: sqarvo_query_test --isolated-sqlite PORT < fixture-token\n";
            return 2;
        }
        std::uint16_t port{};
        const auto end = argv[2] + std::strlen(argv[2]);
        const auto [ptr, error] = std::from_chars(argv[2], end, port);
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
        connect.mutable_params()->set_host(":memory:");
        const auto connection = client->connect(connect);
        api::DisconnectRequest disconnect;
        disconnect.set_connection_id(connection.connection_id());
        try {
            fixture(client, connection.session_id());
        } catch (...) {
            try {
                client->disconnect(disconnect);
            } catch (...) {
                std::cerr << "FAIL fixture disconnect\n";
            }
            throw;
        }
        client->disconnect(disconnect);
        std::cout << "PASS typed SQLite batches, multi-result routing and cursor close\n";
        return 0;
    } catch (const RpcError& error) {
        std::cerr << "FAIL RPC status " << static_cast<int>(error.status()) << '\n';
    } catch (const std::exception&) {
        std::cerr << "FAIL query test\n";
    }
    return 1;
}
