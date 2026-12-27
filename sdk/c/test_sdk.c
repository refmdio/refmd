#define REFMD_PLUGIN_IMPLEMENTATION
#define REFMD_TEST_HOST_HOOK
#include "refmd_plugin.h"

#include <assert.h>

static int call_count = 0;

char *refmd_test_host_call(const char *request_json, size_t len, size_t *out_len) {
    call_count++;
    char *copy = (char *)malloc(len + 1);
    assert(copy != NULL);
    memcpy(copy, request_json, len);
    copy[len] = '\0';
    if (out_len) *out_len = len;
    return copy;
}

uint64_t refmd_on_request(const char *request_json, size_t request_len) {
    (void)request_json;
    (void)request_len;
    return 0;
}

int main(void) {
    const char *methods[] = {
        REFMD_METHOD_TIME_NOW,
        REFMD_METHOD_TIME_OFFSET,
        REFMD_METHOD_DOCUMENTS_LIST,
        REFMD_METHOD_DOCUMENTS_QUERY,
        REFMD_METHOD_DOCUMENT_GET,
        REFMD_METHOD_DOCUMENT_CREATE,
        REFMD_METHOD_DOCUMENT_EDIT,
        REFMD_METHOD_DOCUMENT_RENAME,
        REFMD_METHOD_DOCUMENT_MOVE,
        REFMD_METHOD_DOCUMENT_DELETE,
        REFMD_METHOD_SEARCH,
        REFMD_METHOD_LINKS_OUTGOING,
        REFMD_METHOD_LINKS_BACKLINKS,
        REFMD_METHOD_HISTORY_LIST,
        REFMD_METHOD_HISTORY_GET,
        REFMD_METHOD_COMMENTS_LIST,
        REFMD_METHOD_COMMENTS_CREATE,
        REFMD_METHOD_COMMENTS_RESOLVE,
        REFMD_METHOD_FOLDERS_LIST,
        REFMD_METHOD_FOLDER_CREATE,
        REFMD_METHOD_FOLDER_RENAME,
        REFMD_METHOD_FOLDER_MOVE,
        REFMD_METHOD_FOLDER_DELETE,
        REFMD_METHOD_ATTACHMENTS_LIST,
        REFMD_METHOD_ATTACHMENT_GET,
        REFMD_METHOD_ATTACHMENT_CREATE,
        REFMD_METHOD_ATTACHMENT_DELETE,
        REFMD_METHOD_DATA_GET,
        REFMD_METHOD_DATA_SET,
        REFMD_METHOD_DATA_PATCH,
        REFMD_METHOD_CREDENTIALS_GET,
        REFMD_METHOD_CREDENTIALS_SET,
        REFMD_METHOD_NETWORK_FETCH,
        REFMD_METHOD_NETWORK_STREAM,
        REFMD_METHOD_NETWORK_CANCEL,
        REFMD_METHOD_SETTINGS_GET,
        REFMD_METHOD_SETTINGS_SET,
        REFMD_METHOD_WORKSPACE_OPEN,
        REFMD_METHOD_WORKSPACE_TABS,
        REFMD_METHOD_COMMANDS_LIST,
        REFMD_METHOD_COMMANDS_RUN,
        REFMD_METHOD_VIEW_UPDATE,
        REFMD_METHOD_VIEW_TIMER,
        REFMD_METHOD_VIEW_PRESENCE,
        REFMD_METHOD_NOTIFY,
        REFMD_METHOD_PROGRESS_SET,
    };

    size_t n = sizeof(methods) / sizeof(methods[0]);
    assert(n == 46);

    for (size_t i = 0; i < n; i++) {
        size_t out_len = 0;
        char *reply = refmd_call_method(methods[i], "{}", &out_len);
        assert(reply != NULL);
        assert(out_len > 0);
        assert(strstr(reply, methods[i]) != NULL);
        assert(strstr(reply, "\"params\":{}") != NULL);
        free(reply);
    }

    char *cleared = refmd_progress_clear(NULL);
    assert(cleared != NULL);
    assert(strstr(cleared, "\"progress.set\"") != NULL);
    free(cleared);

    assert(call_count == 47);
    return 0;
}
