/*
 * refmd_plugin.h — Single-header C11 / C++ Micro-WASI SDK for RefMD plugins.
 *
 * License: MIT OR Apache-2.0
 *
 * Usage:
 *   In ONE translation unit, define `REFMD_PLUGIN_IMPLEMENTATION` before
 *   including this header, and implement `refmd_on_request`:
 *
 *     #define REFMD_PLUGIN_IMPLEMENTATION
 *     #include "refmd_plugin.h"
 *
 *     uint64_t refmd_on_request(const char *json, size_t len) {
 *         if (strstr(json, "\"plugin.activate\"")) {
 *             refmd_log("C plugin activated!");
 *             return refmd_return_json("{\"result\":null}");
 *         }
 *         return refmd_return_json("{\"error\":{\"code\":\"not_found\",\"message\":\"unknown\"}}");
 *     }
 *
 * Compile with zig cc or wasi-sdk:
 *   zig cc --target=wasm32-wasi -mexec-model=reactor -Os plugin.c -o dist/raw.wasm
 */

#ifndef REFMD_PLUGIN_H
#define REFMD_PLUGIN_H

#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#ifdef __cplusplus
extern "C" {
#endif

#if defined(__wasm__)
__attribute__((import_module("refmd"), import_name("call")))
extern uint64_t refmd_host_call_raw(uint32_t ptr, uint32_t len);
#define REFMD_EXPORT(name) __attribute__((export_name(name)))
#else
static inline uint64_t refmd_host_call_raw(uint32_t ptr, uint32_t len) {
    (void)ptr;
    (void)len;
    return 0;
}
#define REFMD_EXPORT(name)
#endif

uint32_t refmd_alloc(uint32_t size);
void refmd_dealloc(uint32_t ptr, uint32_t size);
uint64_t refmd_return_json(const char *json);
char *refmd_call(const char *request_json, size_t *out_len);
void refmd_log(const char *message);

/* Implemented by the plugin author. */
uint64_t refmd_on_request(const char *request_json, size_t request_len);

#ifdef REFMD_PLUGIN_IMPLEMENTATION

REFMD_EXPORT("refmd_alloc")
uint32_t refmd_alloc(uint32_t size) {
    if (size == 0) return 0;
    return (uint32_t)(uintptr_t)malloc((size_t)size);
}

REFMD_EXPORT("refmd_dealloc")
void refmd_dealloc(uint32_t ptr, uint32_t size) {
    (void)size;
    if (ptr != 0) free((void *)(uintptr_t)ptr);
}

uint64_t refmd_return_json(const char *json) {
    size_t len = strlen(json);
    uint32_t ptr = refmd_alloc((uint32_t)len);
    if (ptr == 0) return 0;
    memcpy((void *)(uintptr_t)ptr, json, len);
    return (((uint64_t)ptr) << 32) | (uint64_t)len;
}

char *refmd_call(const char *request_json, size_t *out_len) {
    size_t len = strlen(request_json);
    uint32_t req_ptr = refmd_alloc((uint32_t)len);
    if (req_ptr == 0) return NULL;
    memcpy((void *)(uintptr_t)req_ptr, request_json, len);
    uint64_t packed = refmd_host_call_raw(req_ptr, (uint32_t)len);
    refmd_dealloc(req_ptr, (uint32_t)len);

    uint32_t r_ptr = (uint32_t)(packed >> 32);
    uint32_t r_len = (uint32_t)(packed & 0xffffffffu);
    char *copy = (char *)malloc((size_t)r_len + 1);
    if (copy) {
        if (r_ptr != 0 && r_len > 0) {
            memcpy(copy, (const void *)(uintptr_t)r_ptr, (size_t)r_len);
        }
        copy[r_len] = '\0';
    }
    if (r_ptr != 0) refmd_dealloc(r_ptr, r_len);
    if (out_len) *out_len = (size_t)r_len;
    return copy;
}

void refmd_log(const char *message) {
    fprintf(stderr, "%s\n", message);
    fflush(stderr);
}

REFMD_EXPORT("refmd_handle")
uint64_t refmd_handle(uint32_t ptr, uint32_t len) {
    char *buf = (char *)malloc((size_t)len + 1);
    if (!buf) {
        if (ptr != 0) refmd_dealloc(ptr, len);
        return refmd_return_json("{\"error\":{\"code\":\"failed\",\"message\":\"oom\"}}");
    }
    if (ptr != 0 && len > 0) {
        memcpy(buf, (const void *)(uintptr_t)ptr, (size_t)len);
    }
    if (ptr != 0) refmd_dealloc(ptr, len);
    buf[len] = '\0';
    uint64_t result = refmd_on_request(buf, (size_t)len);
    free(buf);
    return result;
}

#endif /* REFMD_PLUGIN_IMPLEMENTATION */

#ifdef __cplusplus
}
#endif

#endif /* REFMD_PLUGIN_H */
