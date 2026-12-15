#include "../sqarvo_sql_analysis.h"

#include <array>
#include <cstdlib>
#include <iostream>
#include <limits>
#include <source_location>
#include <string>
#include <string_view>
#include <thread>

static void check(bool pass, std::source_location where = std::source_location::current())
{
    if (!pass) {
        std::cerr << where.file_name() << ':' << where.line() << " failed\n";
        std::abort();
    }
}

static const uint8_t* bytes(std::string_view text)
{
    return reinterpret_cast<const uint8_t*>(text.data());
}

static void ddl()
{
    const std::string original = "CREATE TABLE \"订单😀\"(id INTEGER,label TEXT DEFAULT '한, 日')";
    std::string input = original;
    const std::string expected = "CREATE TABLE \"订单😀\" (\n    id INTEGER,\n    label TEXT DEFAULT '한, 日'\n)";
    size_t length = 0;
    check(sqarvo_sql_format_ddl(bytes(input), input.size(), SQARVO_SQL_SQLITE,
        nullptr, 0, &length) == SQARVO_SQL_SHORT_BUFFER);
    check(length == expected.size());
    std::string output(length, '?');
    auto* buffer = reinterpret_cast<uint8_t*>(output.data());
    check(sqarvo_sql_format_ddl(bytes(input), input.size(), SQARVO_SQL_SQLITE,
        buffer, length - 1, &length) == SQARVO_SQL_SHORT_BUFFER);
    check(output == std::string(expected.size(), '?'));
    check(sqarvo_sql_format_ddl(bytes(input), input.size(), SQARVO_SQL_SQLITE,
        buffer, output.size(), &length) == SQARVO_SQL_OK);
    check(output == expected && input == original && length == expected.size());

    input = "CREATE TABLE \"订单😀\"(id INTEGER";
    const auto unformatted = input;
    length = 0;
    const auto status = sqarvo_sql_format_ddl(bytes(input), input.size(),
        SQARVO_SQL_SQLITE, buffer, output.size(), &length);
    check(status == SQARVO_SQL_REFUSED);
    const auto& display = status == SQARVO_SQL_OK ? output : input;
    check(display == unformatted && input == unformatted && output == expected && length == 0);
    check(sqarvo_sql_format_ddl(bytes(input), input.size(), 99,
        buffer, output.size(), &length) == SQARVO_SQL_INVALID);
}

static void offsets()
{
    constexpr std::string_view text = "A😀中日한";
    constexpr size_t boundaries[][3] = {{0,0,0}, {1,1,1}, {5,3,2}, {8,4,3}, {11,5,4}, {14,6,5}};
    size_t result = 999;
    for (const auto& position : boundaries) {
        for (uint32_t from = 0; from < 3; ++from) {
            for (uint32_t to = 0; to < 3; ++to) {
                check(sqarvo_sql_convert_offset(bytes(text), text.size(), from, to,
                    position[from], &result) == SQARVO_SQL_OK && result == position[to]);
            }
        }
    }
    result = 999;
    check(sqarvo_sql_convert_offset(bytes(text), text.size(), 0, 0, 2, &result) == SQARVO_SQL_INVALID);
    check(sqarvo_sql_convert_offset(bytes(text), text.size(), 1, 2, 2, &result) == SQARVO_SQL_INVALID);
    check(sqarvo_sql_convert_offset(bytes(text), text.size(), 2, 1,
        (std::numeric_limits<size_t>::max)(), &result) == SQARVO_SQL_INVALID);
    check(sqarvo_sql_convert_offset(bytes(text), text.size(), 0, 3, 0, &result) == SQARVO_SQL_INVALID);
    check(sqarvo_sql_convert_offset(nullptr, 1, 0, 1, 0, &result) == SQARVO_SQL_INVALID);
    check(sqarvo_sql_convert_offset(nullptr, 0, 0, 1, 0, nullptr) == SQARVO_SQL_INVALID);
    for (const std::string_view invalid : {"A\xc0\xaf", "A\xed\xa0\x80", "A\xf0\x9f"}) {
        check(sqarvo_sql_convert_offset(bytes(invalid), invalid.size(), 0, 1, 0, &result) == SQARVO_SQL_INVALID);
        check(sqarvo_sql_format_ddl(bytes(invalid), invalid.size(), SQARVO_SQL_SQLITE,
            nullptr, 0, &result) == SQARVO_SQL_INVALID);
    }
    check(result == 999);
    check(sqarvo_sql_convert_offset(nullptr, 0, 0, 1, 0, &result) == SQARVO_SQL_OK && result == 0);
    const std::string large(SQARVO_SQL_MAX_INPUT + 1, 'x');
    check(sqarvo_sql_convert_offset(bytes(large), SQARVO_SQL_MAX_INPUT, 0, 2,
        SQARVO_SQL_MAX_INPUT, &result) == SQARVO_SQL_OK && result == SQARVO_SQL_MAX_INPUT);
    check(sqarvo_sql_convert_offset(bytes(large), large.size(), 0, 2, 0, &result) == SQARVO_SQL_TOO_LARGE);
    check(sqarvo_sql_format_ddl(bytes(large), SQARVO_SQL_MAX_INPUT, SQARVO_SQL_SQLITE,
        nullptr, 0, &result) == SQARVO_SQL_REFUSED);
    check(sqarvo_sql_format_ddl(bytes(large), large.size(), SQARVO_SQL_SQLITE,
        nullptr, 0, &result) == SQARVO_SQL_TOO_LARGE);
}

int main()
{
    offsets();
    std::array<std::thread, 4> threads;
    for (auto& thread : threads) {
        thread = std::thread([] {
            for (int i = 0; i < 16; ++i) {
                ddl();
            }
        });
    }
    for (auto& thread : threads) {
        thread.join();
    }
    std::cout << "PASS: SQL display, fallback, caller buffers, Unicode offsets and concurrent calls\n";
}
