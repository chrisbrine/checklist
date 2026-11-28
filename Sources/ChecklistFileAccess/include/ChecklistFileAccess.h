#ifndef CHECKLIST_FILE_ACCESS_H
#define CHECKLIST_FILE_ACCESS_H
#include <stdint.h>
#include <stddef.h>
#include <sys/types.h>
// Serialized by Core's folder queue. At most two retired generations per call.
int checklist_open_bounded(const char *path, int timeout_ms, int barrier_fd, pid_t retired[2], pid_t *worker);
void checklist_reap_idle_folder_helper(void);
// Lexical skip after complete JSON validation. Returns 1 and the exclusive end
// offset on success, 0 on missing/truncated input. Reads only within count.
int checklist_json_value_end(const uint8_t *bytes, size_t count, size_t start, size_t *end);
// A sufficient (not necessary) Foundation compatibility check for an object
// already accepted by SQLite json_valid. Zero asks the caller to parse it.
int checklist_json_is_plain_object(const uint8_t *bytes, size_t count);

struct sqlite3;
struct sqlite3_value;

enum {
    CHECKLIST_HEALTH_OBSERVATION_BEGIN = 1,
    CHECKLIST_HEALTH_OBSERVATION_COMMIT = 2,
    CHECKLIST_HEALTH_OBSERVATION_ROLLBACK = 3,
    CHECKLIST_HEALTH_OBSERVATION_SAVEPOINT = 4,
    CHECKLIST_HEALTH_OBSERVATION_RELEASE = 5,
    CHECKLIST_HEALTH_OBSERVATION_ROLLBACK_TO = 6
};

typedef void (*checklist_health_observation_event)(void *context, int event, int savepoint);
// Five values in schema order, borrowed for the duration of the callback.
typedef void (*checklist_health_observation_append)(void *context, struct sqlite3_value *const *columns);

// A nonnull destroy_context transfers context ownership on every return.
// Without a destructor, the caller keeps the context alive for the module.
int checklist_register_health_observation(
    struct sqlite3 *db, const char *module_name, void *context,
    checklist_health_observation_event event,
    checklist_health_observation_append append,
    void (*destroy_context)(void *)
);
#endif
