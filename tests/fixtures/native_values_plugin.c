/* Fixture for values created by `make`, on both the synchronous and the
 * asynchronous path. */
#include "cog_plugin.h"
#include <stdlib.h>
#include <string.h>

typedef struct { uint8_t *data; size_t len; } Operation;

static CogStatus make_bytes(const CogHostV3 *host, void *frame, const uint8_t *data,
                            size_t len, CogHandle *output) {
    CogValueView value = {0};
    value.kind = COG_BYTES;
    value.bytes.data = data;
    value.bytes.len = len;
    return host->make(frame, &value, output);
}
static CogStatus make_int(const CogHostV3 *host, void *frame, uint64_t integer,
                          CogHandle *output) {
    CogValueView value = {0};
    value.kind = COG_INT;
    value.integer = integer;
    return host->make(frame, &value, output);
}

/* The host must copy: the plugin buffer is overwritten and freed before the
 * result reaches Cog. */
static CogStatus copied(void *state, const CogHostV3 *host, void *frame,
                        const CogHandle *arguments, size_t count, CogHandle *output) {
    const uint8_t text[] = {'C', 'o', 'g', 0, 0xff};
    uint8_t *data = malloc(sizeof(text));
    CogStatus status;
    (void)state; (void)arguments; (void)count;
    if (!data) return COG_LIMIT;
    memcpy(data, text, sizeof(text));
    status = make_bytes(host, frame, data, sizeof(text), output);
    memset(data, 'x', sizeof(text));
    free(data);
    return status;
}
static CogStatus empty(void *state, const CogHostV3 *host, void *frame,
                       const CogHandle *arguments, size_t count, CogHandle *output) {
    (void)state; (void)arguments; (void)count;
    return make_bytes(host, frame, NULL, 0, output);
}
/* Status of a null view with a nonzero length, then of an impossible length. */
static CogStatus invalid(void *state, const CogHostV3 *host, void *frame,
                         const CogHandle *arguments, size_t count, CogHandle *output) {
    const uint8_t byte = 0;
    CogHandle unused = 0;
    uint64_t null_view, oversized;
    (void)state; (void)arguments; (void)count;
    null_view = make_bytes(host, frame, NULL, 1, &unused);
    oversized = make_bytes(host, frame, &byte, (size_t)-1, &unused);
    if (unused != 0) return COG_FAILURE;
    return make_int(host, frame, null_view * 10 + oversized, output);
}
/* Make `attempts` values of `length` bytes. Returns the number made times ten,
 * plus the status that stopped the loop. */
static CogStatus fill(void *state, const CogHostV3 *host, void *frame,
                      const CogHandle *arguments, size_t count, CogHandle *output) {
    CogValueView length = {0}, attempts = {0};
    uint8_t data[64] = {0};
    CogHandle unused = 0;
    CogStatus status = COG_OK;
    uint64_t made = 0;
    (void)state;
    if (count != 2 || host->inspect(frame, arguments[0], &length) != COG_OK ||
        host->inspect(frame, arguments[1], &attempts) != COG_OK ||
        length.integer > sizeof(data)) return COG_INVALID;
    while (made < attempts.integer) {
        status = make_bytes(host, frame, data, (size_t)length.integer, &unused);
        if (status != COG_OK) break;
        made++;
    }
    return make_int(host, frame, made * 10 + status, output);
}

/* Copy the argument in `start` and create the result in `poll`. */
static CogStatus start(void *state, const CogHostV3 *host, void *frame, void *wake,
                       const CogHandle *arguments, size_t count, void **output) {
    CogValueView input = {0};
    Operation *operation;
    (void)state; (void)wake;
    if (count != 1 || host->inspect(frame, arguments[0], &input) != COG_OK ||
        input.kind != COG_BYTES) return COG_INVALID;
    operation = calloc(1, sizeof(Operation));
    if (!operation) return COG_LIMIT;
    operation->data = malloc(input.bytes.len ? input.bytes.len : 1);
    if (!operation->data) {
        free(operation);
        return COG_LIMIT;
    }
    if (input.bytes.len) memcpy(operation->data, input.bytes.data, input.bytes.len);
    operation->len = input.bytes.len;
    *output = operation;
    return COG_OK;
}
static CogStatus poll_operation(void *state, void *pointer, const CogHostV3 *host,
                                void *frame, CogHandle *output) {
    Operation *operation = (Operation *)pointer;
    (void)state;
    return make_bytes(host, frame, operation->data, operation->len, output);
}
static void cancel(void *state, void *operation) {
    (void)state; (void)operation;
}
static void destroy_operation(void *state, void *pointer) {
    Operation *operation = (Operation *)pointer;
    (void)state;
    free(operation->data);
    free(operation);
}

#define NAME(value) {(const uint8_t *)value, sizeof(value) - 1}
#define SYNC(name, result, invoke)                                                 \
    {sizeof(CogFunctionV3), NAME(name), {NULL, 0}, result, 0, 0, 0, invoke, NULL,  \
     NULL, NULL, NULL}
static const uint8_t two_ints[] = {COG_INT, COG_INT};
static const uint8_t one_bytes[] = {COG_BYTES};
static const CogFunctionV3 functions[] = {
    SYNC("values::copied", COG_BYTES, copied),
    SYNC("values::empty", COG_BYTES, empty),
    SYNC("values::invalid", COG_INT, invalid),
    {sizeof(CogFunctionV3), NAME("values::fill"), {two_ints, 2}, COG_INT, 0, 0, 0,
     fill, NULL, NULL, NULL, NULL},
    {sizeof(CogFunctionV3), NAME("values::later"), {one_bytes, 1}, COG_BYTES, 1, 0, 0,
     NULL, start, poll_operation, cancel, destroy_operation},
};
static const CogPluginV3 plugin = {
    sizeof(CogPluginV3), COG_ABI_VERSION,
    sizeof(functions) / sizeof(functions[0]), functions, NULL, NULL
};
COG_EXPORT const CogPluginV3 *cog_plugin_v3(void) { return &plugin; }
