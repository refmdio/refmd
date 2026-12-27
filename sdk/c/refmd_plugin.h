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

/* Canonical host API method names (kept in parity with sdk/host-api.json). */
#define REFMD_METHOD_TIME_NOW           "time.now"
#define REFMD_METHOD_TIME_OFFSET        "time.offset"
#define REFMD_METHOD_DOCUMENTS_LIST     "documents.list"
#define REFMD_METHOD_DOCUMENTS_QUERY    "documents.query"
#define REFMD_METHOD_DOCUMENT_GET       "document.get"
#define REFMD_METHOD_DOCUMENT_CREATE    "document.create"
#define REFMD_METHOD_DOCUMENT_EDIT      "document.edit"
#define REFMD_METHOD_DOCUMENT_RENAME    "document.rename"
#define REFMD_METHOD_DOCUMENT_MOVE      "document.move"
#define REFMD_METHOD_DOCUMENT_DELETE    "document.delete"
#define REFMD_METHOD_SEARCH             "search"
#define REFMD_METHOD_LINKS_OUTGOING     "links.outgoing"
#define REFMD_METHOD_LINKS_BACKLINKS    "links.backlinks"
#define REFMD_METHOD_HISTORY_LIST       "history.list"
#define REFMD_METHOD_HISTORY_GET        "history.get"
#define REFMD_METHOD_COMMENTS_LIST      "comments.list"
#define REFMD_METHOD_COMMENTS_CREATE    "comments.create"
#define REFMD_METHOD_COMMENTS_RESOLVE   "comments.resolve"
#define REFMD_METHOD_FOLDERS_LIST       "folders.list"
#define REFMD_METHOD_FOLDER_CREATE      "folder.create"
#define REFMD_METHOD_FOLDER_RENAME      "folder.rename"
#define REFMD_METHOD_FOLDER_MOVE        "folder.move"
#define REFMD_METHOD_FOLDER_DELETE      "folder.delete"
#define REFMD_METHOD_ATTACHMENTS_LIST   "attachments.list"
#define REFMD_METHOD_ATTACHMENT_GET     "attachment.get"
#define REFMD_METHOD_ATTACHMENT_CREATE  "attachment.create"
#define REFMD_METHOD_ATTACHMENT_DELETE  "attachment.delete"
#define REFMD_METHOD_DATA_GET           "data.get"
#define REFMD_METHOD_DATA_SET           "data.set"
#define REFMD_METHOD_DATA_PATCH         "data.patch"
#define REFMD_METHOD_CREDENTIALS_GET    "credentials.get"
#define REFMD_METHOD_CREDENTIALS_SET    "credentials.set"
#define REFMD_METHOD_NETWORK_FETCH      "network.fetch"
#define REFMD_METHOD_NETWORK_STREAM     "network.stream"
#define REFMD_METHOD_NETWORK_CANCEL     "network.cancel"
#define REFMD_METHOD_SETTINGS_GET       "settings.get"
#define REFMD_METHOD_SETTINGS_SET       "settings.set"
#define REFMD_METHOD_WORKSPACE_OPEN     "workspace.open"
#define REFMD_METHOD_WORKSPACE_TABS     "workspace.tabs"
#define REFMD_METHOD_COMMANDS_LIST      "commands.list"
#define REFMD_METHOD_COMMANDS_RUN       "commands.run"
#define REFMD_METHOD_VIEW_UPDATE        "view.update"
#define REFMD_METHOD_VIEW_TIMER         "view.timer"
#define REFMD_METHOD_VIEW_PRESENCE      "view.presence"
#define REFMD_METHOD_NOTIFY             "notify"
#define REFMD_METHOD_PROGRESS_SET       "progress.set"

#if defined(__wasm__)
__attribute__((import_module("refmd"), import_name("call")))
extern uint64_t refmd_host_call_raw(uint32_t ptr, uint32_t len);
#define REFMD_EXPORT(name) __attribute__((export_name(name)))
#else
#if defined(REFMD_TEST_HOST_HOOK)
extern char *refmd_test_host_call(const char *request_json, size_t len, size_t *out_len);
#endif
#define REFMD_EXPORT(name)
#endif

uint32_t refmd_alloc(uint32_t size);
void refmd_dealloc(uint32_t ptr, uint32_t size);
uint64_t refmd_return_json(const char *json);
char *refmd_call(const char *request_json, size_t *out_len);
char *refmd_call_method(const char *method, const char *params_json, size_t *out_len);
void refmd_log(const char *message);

/* Convenience wrappers covering all 46 host API methods */
static inline char *refmd_time_now(size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_TIME_NOW, "{}", out_len);
}
static inline char *refmd_time_offset(size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_TIME_OFFSET, "{}", out_len);
}
static inline char *refmd_documents_list(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_DOCUMENTS_LIST, params_json, out_len);
}
static inline char *refmd_documents_query(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_DOCUMENTS_QUERY, params_json, out_len);
}
static inline char *refmd_document_get(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_DOCUMENT_GET, params_json, out_len);
}
static inline char *refmd_document_create(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_DOCUMENT_CREATE, params_json, out_len);
}
static inline char *refmd_document_edit(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_DOCUMENT_EDIT, params_json, out_len);
}
static inline char *refmd_document_rename(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_DOCUMENT_RENAME, params_json, out_len);
}
static inline char *refmd_document_move(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_DOCUMENT_MOVE, params_json, out_len);
}
static inline char *refmd_document_delete(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_DOCUMENT_DELETE, params_json, out_len);
}
static inline char *refmd_search(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_SEARCH, params_json, out_len);
}
static inline char *refmd_links_outgoing(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_LINKS_OUTGOING, params_json, out_len);
}
static inline char *refmd_links_backlinks(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_LINKS_BACKLINKS, params_json, out_len);
}
static inline char *refmd_history_list(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_HISTORY_LIST, params_json, out_len);
}
static inline char *refmd_history_get(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_HISTORY_GET, params_json, out_len);
}
static inline char *refmd_comments_list(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_COMMENTS_LIST, params_json, out_len);
}
static inline char *refmd_comments_create(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_COMMENTS_CREATE, params_json, out_len);
}
static inline char *refmd_comments_resolve(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_COMMENTS_RESOLVE, params_json, out_len);
}
static inline char *refmd_folders_list(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_FOLDERS_LIST, params_json, out_len);
}
static inline char *refmd_folder_create(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_FOLDER_CREATE, params_json, out_len);
}
static inline char *refmd_folder_rename(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_FOLDER_RENAME, params_json, out_len);
}
static inline char *refmd_folder_move(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_FOLDER_MOVE, params_json, out_len);
}
static inline char *refmd_folder_delete(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_FOLDER_DELETE, params_json, out_len);
}
static inline char *refmd_attachments_list(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_ATTACHMENTS_LIST, params_json, out_len);
}
static inline char *refmd_attachment_get(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_ATTACHMENT_GET, params_json, out_len);
}
static inline char *refmd_attachment_create(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_ATTACHMENT_CREATE, params_json, out_len);
}
static inline char *refmd_attachment_delete(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_ATTACHMENT_DELETE, params_json, out_len);
}
static inline char *refmd_data_get(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_DATA_GET, params_json, out_len);
}
static inline char *refmd_data_set(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_DATA_SET, params_json, out_len);
}
static inline char *refmd_data_patch(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_DATA_PATCH, params_json, out_len);
}
static inline char *refmd_credentials_get(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_CREDENTIALS_GET, params_json, out_len);
}
static inline char *refmd_credentials_set(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_CREDENTIALS_SET, params_json, out_len);
}
static inline char *refmd_network_fetch(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_NETWORK_FETCH, params_json, out_len);
}
static inline char *refmd_network_stream(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_NETWORK_STREAM, params_json, out_len);
}
static inline char *refmd_network_cancel(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_NETWORK_CANCEL, params_json, out_len);
}
static inline char *refmd_settings_get(size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_SETTINGS_GET, "{}", out_len);
}
static inline char *refmd_settings_set(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_SETTINGS_SET, params_json, out_len);
}
static inline char *refmd_workspace_open(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_WORKSPACE_OPEN, params_json, out_len);
}
static inline char *refmd_workspace_tabs(size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_WORKSPACE_TABS, "{}", out_len);
}
static inline char *refmd_commands_list(size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_COMMANDS_LIST, "{}", out_len);
}
static inline char *refmd_commands_run(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_COMMANDS_RUN, params_json, out_len);
}
static inline char *refmd_view_update(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_VIEW_UPDATE, params_json, out_len);
}
static inline char *refmd_view_timer(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_VIEW_TIMER, params_json, out_len);
}
static inline char *refmd_view_presence(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_VIEW_PRESENCE, params_json, out_len);
}
static inline char *refmd_notify(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_NOTIFY, params_json, out_len);
}
static inline char *refmd_progress_set(const char *params_json, size_t *out_len) {
    return refmd_call_method(REFMD_METHOD_PROGRESS_SET, params_json, out_len);
}
static inline char *refmd_progress_clear(size_t *out_len) {
    return refmd_call_method(
        REFMD_METHOD_PROGRESS_SET,
        "{\"label\":\"\",\"current\":null,\"total\":null}",
        out_len
    );
}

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
#if !defined(__wasm__)
#if defined(REFMD_TEST_HOST_HOOK)
    return refmd_test_host_call(request_json, len, out_len);
#else
    (void)len;
    if (out_len) *out_len = 0;
    char *empty = (char *)malloc(1);
    if (empty) empty[0] = '\0';
    return empty;
#endif
#else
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
#endif
}

char *refmd_call_method(const char *method, const char *params_json, size_t *out_len) {
    if (!method) return NULL;
    const char *params = params_json ? params_json : "{}";
    size_t needed = strlen("{\"method\":\"\",\"params\":}") + strlen(method) + strlen(params) + 1;
    char *buf = (char *)malloc(needed);
    if (!buf) return NULL;
    snprintf(buf, needed, "{\"method\":\"%s\",\"params\":%s}", method, params);
    char *reply = refmd_call(buf, out_len);
    free(buf);
    return reply;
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
