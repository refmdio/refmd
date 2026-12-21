/* RefMD Micro-WASI plugin written in C11 (compatible with wasi-sdk clang and zig cc). */
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

__attribute__((import_module("refmd"), import_name("call")))
extern uint64_t refmd_call(uint32_t ptr, uint32_t len);

__attribute__((export_name("refmd_alloc")))
uint32_t refmd_alloc(uint32_t size) {
    if (size == 0) return 0;
    return (uint32_t)(uintptr_t)malloc((size_t)size);
}

__attribute__((export_name("refmd_dealloc")))
void refmd_dealloc(uint32_t ptr, uint32_t size) {
    (void)size;
    if (ptr != 0) free((void *)(uintptr_t)ptr);
}

static uint64_t return_json(const char *json) {
    size_t len = strlen(json);
    uint32_t ptr = refmd_alloc((uint32_t)len);
    if (ptr == 0) return 0;
    memcpy((void *)(uintptr_t)ptr, json, len);
    return (((uint64_t)ptr) << 32) | (uint64_t)len;
}

static void host_call(const char *payload) {
    size_t len = strlen(payload);
    uint32_t ptr = refmd_alloc((uint32_t)len);
    if (ptr == 0) return;
    memcpy((void *)(uintptr_t)ptr, payload, len);
    uint64_t reply = refmd_call(ptr, (uint32_t)len);
    refmd_dealloc(ptr, (uint32_t)len);
    refmd_dealloc((uint32_t)(reply >> 32), (uint32_t)(reply & 0xffffffffu));
}

__attribute__((export_name("refmd_handle")))
uint64_t refmd_handle(uint32_t ptr, uint32_t len) {
    char *req = (char *)malloc((size_t)len + 1);
    if (!req) {
        if (ptr != 0) refmd_dealloc(ptr, len);
        return return_json("{\"error\":{\"code\":\"failed\",\"message\":\"oom\"}}");
    }
    if (ptr != 0 && len > 0) {
        memcpy(req, (const void *)(uintptr_t)ptr, (size_t)len);
    }
    if (ptr != 0) refmd_dealloc(ptr, len);
    req[len] = '\0';

    uint64_t out;
    if (strstr(req, "\"plugin.activate\"") != NULL) {
        fprintf(stderr, "C Micro-WASI plugin activated!\n");
        fflush(stderr);
        out = return_json("{\"result\":null}");
    } else if (strstr(req, "\"command.run\"") != NULL) {
        host_call("{\"method\":\"notify\",\"params\":{\"title\":\"C Plugin\",\"body\":\"Hello from C Micro-WASI plugin!\"}}");
        out = return_json("{\"result\":{\"ok\":true}}");
    } else {
        out = return_json("{\"error\":{\"code\":\"not_found\",\"message\":\"unknown method\"}}");
    }

    free(req);
    return out;
}
