/* An application that keeps its rows in a SQLite database. It runs SQLite's
 * own check when it starts, says what it found and then writes one row after
 * another. It says a number only once the row is committed. */
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#include "sqlite3.h"

static void stop(int signal) {
    (void)signal;
    _exit(0);
}

static int text(void *into, int count, char **values, char **names) {
    (void)names;
    if (count > 0 && values[0] != NULL) snprintf(into, 128, "%s", values[0]);
    return 0;
}

static void run(sqlite3 *database, const char *query, char *into) {
    char *error = NULL;
    if (sqlite3_exec(database, query, into == NULL ? NULL : text, into, &error) != SQLITE_OK) {
        fprintf(stderr, "failed: %s: %s\n", query, error);
        exit(1);
    }
}

int main(int count, char **args) {
    if (count != 3) return 2;
    const char *path = args[1], *version = args[2];
    char integrity[128] = "", rows[128] = "", last[128] = "", insert[256];
    struct sigaction action;
    memset(&action, 0, sizeof action);
    action.sa_handler = stop;
    sigaction(SIGTERM, &action, NULL);
    sqlite3 *database = NULL;
    if (sqlite3_open(path, &database) != SQLITE_OK) {
        fprintf(stderr, "failed: open %s: %s\n", path, sqlite3_errmsg(database));
        return 1;
    }
    run(database, "PRAGMA journal_mode = WAL", NULL);
    run(database, "PRAGMA synchronous = FULL", NULL);
    run(database, "PRAGMA integrity_check", integrity);
    run(database, "CREATE TABLE IF NOT EXISTS kept (n INTEGER PRIMARY KEY, version TEXT, bytes BLOB)", NULL);
    run(database, "SELECT count(*) FROM kept", rows);
    run(database, "SELECT ifnull(max(n), 0) FROM kept", last);
    fprintf(stderr, "opened version=%s rows=%s last=%s check=%s\n", version, rows, last, integrity);
    snprintf(insert, sizeof insert,
             "INSERT INTO kept (version, bytes) VALUES ('%s', randomblob(2048))", version);
    for (;;) {
        run(database, insert, NULL);
        fprintf(stderr, "kept %lld\n", sqlite3_last_insert_rowid(database));
        const struct timespec pause = { .tv_nsec = 50 * 1000 * 1000 };
        nanosleep(&pause, NULL);
    }
}
