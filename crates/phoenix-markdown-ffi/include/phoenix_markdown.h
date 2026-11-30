#ifndef PHOENIX_MARKDOWN_H
#define PHOENIX_MARKDOWN_H

#include <stddef.h>
#include <stdint.h>

/// A buffer owned by the library. Release it once with `phx_md_free`.
typedef struct {
    uint8_t *data;
    size_t len;
} phx_md_buf;

/// 0 on success; otherwise `out` is empty and the source is to be shown as it is:
/// 1 not UTF-8, 2 the parser panicked, 3 longer than 4 MiB, 4 a null argument.
/// Pure and callable from any thread. `source` is read only during the call.
int32_t phx_md_parse(const uint8_t *source, size_t len, uint32_t first_block_index,
                     phx_md_buf *out);

void phx_md_free(phx_md_buf buffer);

#endif
