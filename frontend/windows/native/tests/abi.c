/* Link the public C declaration against the actual DLL import library. */
#include "../sqarvo_sql_analysis.h"
#include <stdio.h>
#include <string.h>

#define INPUT(s) (const uint8_t *)(s), sizeof(s) - 1
#define CHECK(expr) do { if (!(expr)) { \
    fprintf(stderr, "ABI check failed at line %d: %s\n", __LINE__, #expr); \
    return 1; } } while (0)

int main(void)
{
    CHECK(sqarvo_sql_abi_version() == SQARVO_SQL_ABI_VERSION);
    uint32_t profile = 99;
    CHECK(sqarvo_sql_profile_from_driver(INPUT("mysql"), &profile) == SQARVO_SQL_OK);
    CHECK(profile == SQARVO_SQL_MARIA_UNKNOWN);
    sqarvo_sql_range result = {77, 88};
    CHECK(sqarvo_sql_current_statement(INPUT("SELECT 1"), profile, 3, &result) == SQARVO_SQL_DIALECT);
    CHECK(result.start == 77 && result.length == 88);
    CHECK(sqarvo_sql_profile_from_maria_mode(INPUT("ANSI_QUOTES"), &profile) == SQARVO_SQL_OK);
    CHECK(profile == SQARVO_SQL_MARIA_ANSI_QUOTES);

    const char sql[] = "SELECT '前😀';\r\nSELECT 'é;😀';\nSELECT 2";
    CHECK(sqarvo_sql_current_statement(INPUT(sql), profile, 10, &result) == SQARVO_SQL_INVALID_CARET);
    CHECK(sqarvo_sql_current_statement(INPUT(sql), profile, 20, &result) == SQARVO_SQL_OK);
    CHECK(result.start == 15 && result.length == 14);

    const char text[] = "A😀中é";
    const size_t positions[][3] = {{0,0,0},{1,1,1},{5,3,2},{8,4,3},{9,5,4},{11,6,5}};
    size_t n = 0;
    for (size_t i = 0; i < sizeof positions / sizeof positions[0]; ++i) {
        for (uint32_t from = 0; from < 3; ++from) {
            for (uint32_t to = 0; to < 3; ++to) {
                CHECK(sqarvo_sql_convert_offset(INPUT(text), from, to, positions[i][from], &n) == SQARVO_SQL_OK);
                CHECK(n == positions[i][to]);
            }
        }
    }
    CHECK(sqarvo_sql_convert_offset(INPUT(text), 0, 0, 2, &n) == SQARVO_SQL_INVALID);
    CHECK(sqarvo_sql_convert_offset(INPUT(text), 1, 2, 2, &n) == SQARVO_SQL_INVALID);
    CHECK(sqarvo_sql_convert_offset(NULL, 0, 1, 2, 0, &n) == SQARVO_SQL_OK && n == 0);

    uint8_t buffer[512] = {0};
    CHECK(sqarvo_sql_completion(INPUT("SELECT * FROM Sales."), SQARVO_SQL_POSTGRESQL,
          20, 1, buffer, sizeof buffer - 1, &n) == SQARVO_SQL_OK);
    CHECK(n < sizeof buffer && strstr((const char *)buffer, "\"catalog\":\"sales\"") != NULL);
    CHECK(sqarvo_sql_completion_identifier(INPUT("a]b"), SQARVO_SQL_SQL_SERVER,
          '[', buffer, sizeof buffer, &n) == SQARVO_SQL_OK);
    CHECK(n == 6 && memcmp(buffer, "[a]]b]", n) == 0);

    const char ddl[] = "CREATE TABLE t(id INT,x TEXT)";
    const char expected[] = "CREATE TABLE t (\n    id INT,\n    x TEXT\n)";
    CHECK(sqarvo_sql_format_ddl(INPUT(ddl), SQARVO_SQL_SQLITE, NULL, 0, &n) == SQARVO_SQL_SHORT_BUFFER);
    CHECK(n == sizeof expected - 1);
    for (int i = 0; i < 100; ++i) {
        memset(buffer, 0xcc, sizeof buffer);
        CHECK(sqarvo_sql_format_ddl(INPUT(ddl), SQARVO_SQL_SQLITE, buffer, n, &n) == SQARVO_SQL_OK);
        CHECK(n == sizeof expected - 1 && memcmp(buffer, expected, n) == 0 && buffer[n] == 0xcc);
    }
    puts("PASS SQL ABI v1: 8 exports, profiles, statement, Unicode, completion, caller buffers, DDL");
    return 0;
}
