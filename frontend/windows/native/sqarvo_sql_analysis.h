#ifndef SQARVO_SQL_ANALYSIS_H
#define SQARVO_SQL_ANALYSIS_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define SQARVO_SQL_ABI_VERSION 1u
#define SQARVO_SQL_MAX_INPUT (64u * 1024u)
#define SQARVO_SQL_MAX_OUTPUT (1024u * 1024u)

enum {
    SQARVO_SQL_OK = 0,
    SQARVO_SQL_REFUSED = 1,
    SQARVO_SQL_INVALID = 2,
    SQARVO_SQL_TOO_LARGE = 3,
    SQARVO_SQL_SHORT_BUFFER = 4,
    SQARVO_SQL_PANIC = 5,
    SQARVO_SQL_CANCELLED = 6,
    SQARVO_SQL_DIALECT = 7,
    SQARVO_SQL_COMPOUND = 8,
    SQARVO_SQL_NO_STATEMENT = 9,
    SQARVO_SQL_SYNTAX = 10,
    SQARVO_SQL_SPAN = 11,
    SQARVO_SQL_DRIFT = 12,
    SQARVO_SQL_NO_COMPLETION = 13,
    SQARVO_SQL_INVALID_CARET = 14
};

enum {
    SQARVO_SQL_ANSI = 0,
    SQARVO_SQL_SQLITE = 1,
    SQARVO_SQL_POSTGRESQL = 2,
    SQARVO_SQL_SQL_SERVER = 3,
    SQARVO_SQL_MARIA_DEFAULT = 4,
    SQARVO_SQL_MARIA_UNKNOWN = 5,
    SQARVO_SQL_MARIA_ANSI_QUOTES = 6,
    SQARVO_SQL_MARIA_NO_BACKSLASH = 7,
    SQARVO_SQL_MARIA_BOTH = 8
};

enum {
    SQARVO_SQL_UTF8_BYTE = 0,
    SQARVO_SQL_UTF16_UNIT = 1,
    SQARVO_SQL_SCALAR = 2
};

typedef struct sqarvo_sql_range {
    size_t start;
    size_t length;
} sqarvo_sql_range;

/* Windows x64, C calling convention. Check version before any other call.
 * All buffers are caller-owned. Input is immutable, valid UTF-8, len bytes,
 * NULL allowed only for zero bytes. No terminators. Outputs must be writable,
 * aligned and disjoint from each other and input for the duration of the call.
 * On OK read exactly *written bytes. To size, pass NULL, 0 as output, capacity.
 * SHORT_BUFFER writes only the required byte count. Other errors write nothing.
 * Synchronous and reentrant. Discard stale/cancelled results after return. */
uint32_t sqarvo_sql_abi_version(void);

/* Driver IDs and observed MySQL/MariaDB sql_mode are separate inputs.
 * Never use an empty mode to stand for an unknown session. */
int32_t sqarvo_sql_profile_from_driver(const uint8_t *driver, size_t len, uint32_t *profile);
int32_t sqarvo_sql_profile_from_maria_mode(const uint8_t *mode, size_t len, uint32_t *profile);

/* Zero-based Unicode scalar boundaries including end of input. */
int32_t sqarvo_sql_convert_offset(const uint8_t *input, size_t len,
                                  uint32_t from, uint32_t to, size_t offset, size_t *result);

/* Carets and ranges are zero-based UTF-16 code units in the same snapshot.
 * Execute only the successful range. No fallback to a larger scope. */
int32_t sqarvo_sql_current_statement(const uint8_t *input, size_t len, uint32_t profile,
                                     size_t caret, sqarvo_sql_range *result);

/* explicit_request is 0 or 1. Output is UTF-8 JSON per README, ABI v1. */
int32_t sqarvo_sql_completion(const uint8_t *input, size_t len, uint32_t profile,
                              size_t caret, uint32_t explicit_request,
                              uint8_t *output, size_t capacity, size_t *written);

/* Pass the opening delimiter code from completion, or 0 for automatic quoting. */
int32_t sqarvo_sql_completion_identifier(const uint8_t *name, size_t len, uint32_t profile,
                                         uint32_t quote, uint8_t *output, size_t capacity,
                                         size_t *written);

/* Read-only display. On any failure show the original. Always retain it for copy. */
int32_t sqarvo_sql_format_ddl(const uint8_t *input, size_t len, uint32_t profile,
                              uint8_t *output, size_t capacity, size_t *written);

#ifdef __cplusplus
}
#endif
#endif
