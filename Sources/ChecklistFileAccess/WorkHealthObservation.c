#include "ChecklistFileAccess.h"
#include <sqlite3.h>
#include <string.h>

typedef struct {
    void *context;
    checklist_health_observation_event event;
    checklist_health_observation_append append;
    void (*destroy_context)(void *);
} HealthObservationRegistration;

typedef struct {
    sqlite3_vtab base;
    HealthObservationRegistration *registration;
    int in_transaction;
} HealthObservationTable;

static int observation_connect(sqlite3 *db, void *registration, int argc, const char *const *argv,
                               sqlite3_vtab **result, char **message) {
    if (argc != 3 || strcmp(argv[1], "temp") != 0) {
        *message = sqlite3_mprintf("A work health observation table must be temporary and take no arguments");
        return SQLITE_ERROR;
    }
    HealthObservationTable *table = sqlite3_malloc64(sizeof(*table));
    if (!table) {
        return SQLITE_NOMEM;
    }
    *table = (HealthObservationTable){.registration = registration};
    // The sink is connection-local and exposes no data. Allow the writer's
    // TEMP triggers to record observations when trusted_schema is disabled.
    int rc = sqlite3_vtab_config(db, SQLITE_VTAB_INNOCUOUS);
    if (rc == SQLITE_OK) {
        rc = sqlite3_declare_vtab(db, "CREATE TABLE observation(id BLOB,type BLOB,project BLOB,task BLOB,valid INTEGER)");
    }
    if (rc != SQLITE_OK) {
        sqlite3_free(table);
        return rc;
    }
    *result = &table->base;
    return SQLITE_OK;
}

static int observation_disconnect(sqlite3_vtab *table) {
    sqlite3_free(table);
    return SQLITE_OK;
}

static int observation_best_index(sqlite3_vtab *table, sqlite3_index_info *info) {
    (void)table;
    info->estimatedCost = 1.0;
    info->estimatedRows = 0;
    return SQLITE_OK;
}

static int observation_open(sqlite3_vtab *table, sqlite3_vtab_cursor **result) {
    sqlite3_vtab_cursor *cursor = sqlite3_malloc64(sizeof(*cursor));
    if (!cursor) {
        return SQLITE_NOMEM;
    }
    *cursor = (sqlite3_vtab_cursor){.pVtab = table};
    *result = cursor;
    return SQLITE_OK;
}

static int observation_close(sqlite3_vtab_cursor *cursor) {
    sqlite3_free(cursor);
    return SQLITE_OK;
}

// Observations go to the connection's ledger and never appear as query rows.
static int observation_filter(sqlite3_vtab_cursor *cursor, int index, const char *index_text,
                              int argc, sqlite3_value **argv) {
    (void)cursor;
    (void)index;
    (void)index_text;
    (void)argc;
    (void)argv;
    return SQLITE_OK;
}

static int observation_next(sqlite3_vtab_cursor *cursor) {
    (void)cursor;
    return SQLITE_OK;
}

static int observation_eof(sqlite3_vtab_cursor *cursor) {
    (void)cursor;
    return 1;
}

static int observation_column(sqlite3_vtab_cursor *cursor, sqlite3_context *context, int column) {
    (void)cursor;
    (void)column;
    sqlite3_result_null(context);
    return SQLITE_OK;
}

static int observation_rowid(sqlite3_vtab_cursor *cursor, sqlite3_int64 *rowid) {
    (void)cursor;
    *rowid = 0;
    return SQLITE_OK;
}

static void observation_event(HealthObservationTable *table, int event, int savepoint) {
    HealthObservationRegistration *registration = table->registration;
    registration->event(registration->context, event, savepoint);
}

static int observation_begin(sqlite3_vtab *vtab) {
    HealthObservationTable *table = (HealthObservationTable *)vtab;
    if (!table->in_transaction) {
        table->in_transaction = 1;
        observation_event(table, CHECKLIST_HEALTH_OBSERVATION_BEGIN, -1);
    }
    return SQLITE_OK;
}

static int observation_update(sqlite3_vtab *vtab, int argc, sqlite3_value **argv, sqlite3_int64 *rowid) {
    // SQLite supplies the old and new rowid before the five column values.
    if (argc != 7 || sqlite3_value_type(argv[0]) != SQLITE_NULL) {
        return SQLITE_READONLY;
    }
    HealthObservationTable *table = (HealthObservationTable *)vtab;
    HealthObservationRegistration *registration = table->registration;
    // SQLite may enroll a newly created table without calling xBegin.
    observation_begin(vtab);
    registration->append(registration->context, argv + 2);
    *rowid = sqlite3_value_int64(argv[1]);
    return SQLITE_OK;
}

static int observation_sync(sqlite3_vtab *vtab) {
    (void)vtab;
    return SQLITE_OK;
}

static int observation_finish(sqlite3_vtab *vtab, int event) {
    HealthObservationTable *table = (HealthObservationTable *)vtab;
    if (table->in_transaction) {
        table->in_transaction = 0;
        observation_event(table, event, -1);
    }
    return SQLITE_OK;
}

static int observation_commit(sqlite3_vtab *vtab) {
    return observation_finish(vtab, CHECKLIST_HEALTH_OBSERVATION_COMMIT);
}

static int observation_rollback(sqlite3_vtab *vtab) {
    return observation_finish(vtab, CHECKLIST_HEALTH_OBSERVATION_ROLLBACK);
}

static int observation_savepoint(sqlite3_vtab *vtab, int savepoint) {
    observation_begin(vtab);
    observation_event((HealthObservationTable *)vtab, CHECKLIST_HEALTH_OBSERVATION_SAVEPOINT, savepoint);
    return SQLITE_OK;
}

static int observation_finish_savepoint(sqlite3_vtab *vtab, int event, int savepoint) {
    HealthObservationTable *table = (HealthObservationTable *)vtab;
    if (table->in_transaction) {
        observation_event(table, event, savepoint);
    }
    return SQLITE_OK;
}

static int observation_release(sqlite3_vtab *vtab, int savepoint) {
    return observation_finish_savepoint(vtab, CHECKLIST_HEALTH_OBSERVATION_RELEASE, savepoint);
}

static int observation_rollback_to(sqlite3_vtab *vtab, int savepoint) {
    return observation_finish_savepoint(vtab, CHECKLIST_HEALTH_OBSERVATION_ROLLBACK_TO, savepoint);
}

static const sqlite3_module observation_module = {
    .iVersion = 2,
    .xCreate = observation_connect,
    .xConnect = observation_connect,
    .xBestIndex = observation_best_index,
    .xDisconnect = observation_disconnect,
    .xDestroy = observation_disconnect,
    .xOpen = observation_open,
    .xClose = observation_close,
    .xFilter = observation_filter,
    .xNext = observation_next,
    .xEof = observation_eof,
    .xColumn = observation_column,
    .xRowid = observation_rowid,
    .xUpdate = observation_update,
    .xBegin = observation_begin,
    .xSync = observation_sync,
    .xCommit = observation_commit,
    .xRollback = observation_rollback,
    .xSavepoint = observation_savepoint,
    .xRelease = observation_release,
    .xRollbackTo = observation_rollback_to,
};

static void observation_destroy_registration(void *data) {
    HealthObservationRegistration *registration = data;
    if (registration->destroy_context) {
        registration->destroy_context(registration->context);
    }
    sqlite3_free(registration);
}

int checklist_register_health_observation(sqlite3 *db, const char *module_name, void *context,
                                          checklist_health_observation_event event,
                                          checklist_health_observation_append append,
                                          void (*destroy_context)(void *)) {
    int valid = db && module_name && module_name[0] && event && append;
    HealthObservationRegistration *registration = valid ? sqlite3_malloc64(sizeof(*registration)) : NULL;
    if (!registration) {
        if (destroy_context) {
            destroy_context(context);
        }
        return valid ? SQLITE_NOMEM : SQLITE_MISUSE;
    }
    *registration = (HealthObservationRegistration){context, event, append, destroy_context};
    // SQLite calls the module destructor on failed registration as well.
    return sqlite3_create_module_v2(db, module_name, &observation_module, registration,
                                    observation_destroy_registration);
}
