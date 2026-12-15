#ifndef SQARVO_SQL_ANALYSIS_H
#define SQARVO_SQL_ANALYSIS_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

enum {
    SQARVO_SQL_OK = 0,
    SQARVO_SQL_REFUSED = 1,
    SQARVO_SQL_INVALID = 2,
    SQARVO_SQL_TOO_LARGE = 3,
    SQARVO_SQL_SHORT_BUFFER = 4,
    SQARVO_SQL_PANIC = 5
};

enum {
    SQARVO_SQL_ANSI = 0,
    SQARVO_SQL_SQLITE = 1,
    SQARVO_SQL_POSTGRESQL = 2,
    SQARVO_SQL_SQL_SERVER = 3,
    SQARVO_SQL_MARIA_DEFAULT = 4,
    SQARVO_SQL_MARIA_UNKNOWN = 5
};

enum {
    SQARVO_SQL_UTF8_BYTE = 0,
    SQARVO_SQL_UTF16_UNIT = 1,
    SQARVO_SQL_SCALAR = 2
};

#define SQARVO_SQL_MAX_INPUT (64u * 1024u)

/* All storage belongs to the caller. Nonempty input must be readable and
 * immutable during the call. Null input is allowed with len == 0.
 * Output ranges and size_t destinations must be writable, aligned as required
 * by their types, and disjoint from input and from each other.
 * Calls can run concurrently with independent output storage.
 *
 * On OK, output contains exactly *written UTF-8 bytes without a terminator.
 * On SHORT_BUFFER, only *written is set (required bytes). A null output with
 * zero capacity is valid for sizing. Other errors leave outputs untouched.
 * On REFUSED, display the original input bytes. Keep them for exact copy.
 */
int32_t sqarvo_sql_format_ddl(const uint8_t *input, size_t len, uint32_t profile,
                              uint8_t *output, size_t capacity, size_t *written);

/* Convert a zero-based boundary, including the end of the text. Mid-sequence
 * UTF-8 offsets, split surrogate pairs and out-of-range offsets are INVALID.
 * The entire input must be valid UTF-8. Only OK writes *result.
 */
int32_t sqarvo_sql_convert_offset(const uint8_t *input, size_t len,
                                  uint32_t from, uint32_t to, size_t offset,
                                  size_t *result);

#ifdef __cplusplus
}
#endif

#endif
