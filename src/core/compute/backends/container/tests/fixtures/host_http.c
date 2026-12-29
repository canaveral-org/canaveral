#define _POSIX_C_SOURCE 200809L
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <sys/time.h>
#include <time.h>
#include <unistd.h>

static const char response[] =
    "HTTP/1.1 200 OK\r\nContent-Length: 15\r\nConnection: close\r\n\r\nhello-canaveral";
// The process has no capability, so this also proves that it may listen on a
// low port in the network namespace that it shares with its project's network.
static const uint16_t port = 80;

static int write_all(int fd, const char *bytes, size_t count) {
    while (count != 0) {
        ssize_t sent = send(fd, bytes, count, MSG_NOSIGNAL);
        if (sent <= 0) return 0;
        count -= (size_t)sent;
        bytes += sent;
    }
    return 1;
}

/* Task stdio is a pipe or /dev/null. send() only works on sockets. */
static int write_stdio(int fd, const char *bytes, size_t count) {
    while (count != 0) {
        ssize_t written = write(fd, bytes, count);
        if (written < 0 && errno == EINTR) continue;
        if (written <= 0) {
            if (written < 0) perror("fixture write to task stdio");
            return 0;
        }
        count -= (size_t)written;
        bytes += written;
    }
    return 1;
}

static void timeout(int fd) {
    const struct timeval limit = { .tv_sec = 1 };
    (void)setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &limit, sizeof limit);
    (void)setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &limit, sizeof limit);
}

static int serve(void) {
    const char ready[] = "fixture: running output\n";
    if (!write_stdio(STDOUT_FILENO, ready, sizeof ready - 1)) return 5;
    for (;;) {
        int server = socket(AF_INET, SOCK_STREAM, 0);
        if (server < 0) return 1;
        const int yes = 1;
        if (setsockopt(server, SOL_SOCKET, SO_REUSEADDR, &yes, sizeof yes)) return 2;
        struct sockaddr_in local = { .sin_family = AF_INET, .sin_port = htons(port) };
        if (bind(server, (struct sockaddr *)&local, sizeof local) || listen(server, 8)) return 3;
        int served = 0;
        while (!served) {
            int client = accept(server, NULL, NULL);
            if (client < 0) return 4;
            timeout(client);
            char request[256] = {0};
            size_t received = 0;
            while (received < sizeof request - 1) {
                ssize_t count = recv(client, request + received, sizeof request - 1 - received, 0);
                if (count <= 0) break;
                received += (size_t)count;
                if (strstr(request, "\r\n\r\n") != NULL) {
                    if (received >= 6 && !memcmp(request, "GET / ", 6))
                        served = write_all(client, response, sizeof response - 1);
                    // A client connection's check. It leaves the listener up.
                    else if (received >= 7 && !memcmp(request, "HEAD / ", 7))
                        (void)write_all(client, response,
                                        (size_t)(strstr(response, "\r\n\r\n") - response) + 4);
                    break;
                }
            }
            close(client);
        }
        // Exercise D37 by withdrawing the listener while the task stays alive.
        close(server);
        const struct timespec unready = { .tv_sec = 15 };
        (void)nanosleep(&unready, NULL);
    }
}

// How one lookup ended. A silent resolver and an answer without the address
// point at different causes, so the client reports them apart.
enum lookup_result { LOOKUP_OK, LOOKUP_SILENT, LOOKUP_NO_ADDRESS };

// One A query for `name` to the first nameserver in `config`. On an answer
// without the address, `rcode` holds its response code (0 for an answer
// that was malformed or empty).
static enum lookup_result query(const char *config_path, const char *name,
                                struct in_addr *address, int *rcode) {
    *rcode = 0;
    char resolver[INET_ADDRSTRLEN];
    FILE *config = fopen(config_path, "r");
    if (config == NULL) return LOOKUP_NO_ADDRESS;
    int parsed = fscanf(config, "nameserver %15s", resolver);
    fclose(config);
    struct sockaddr_in gateway = { .sin_family = AF_INET, .sin_port = htons(53) };
    if (parsed != 1 || inet_pton(AF_INET, resolver, &gateway.sin_addr) != 1)
        return LOOKUP_NO_ADDRESS;
    unsigned char question[128] = {0x43, 0x4e, 1, 0, 0, 1};
    size_t size = 12;
    const char *zone = strrchr(name, '.');
    // The project zone is `cvl`; `cnv` is the previous release's zone, which
    // the project resolver still answers for one release.
    if (zone == NULL || (strcmp(zone, ".cvl") && strcmp(zone, ".cnv"))
        || strlen(name) > 100)
        return LOOKUP_NO_ADDRESS;
    for (const char *label = name; label != NULL;) {
        const char *dot = strchr(label, '.');
        size_t length = dot == NULL ? strlen(label) : (size_t)(dot - label);
        if (length == 0 || length > 63) return LOOKUP_NO_ADDRESS;
        question[size++] = (unsigned char)length;
        memcpy(question + size, label, length);
        size += length;
        label = dot == NULL ? NULL : dot + 1;
    }
    const unsigned char suffix[] = {0, 0, 1, 0, 1};
    memcpy(question + size, suffix, sizeof suffix);
    size += sizeof suffix;
    int fd = socket(AF_INET, SOCK_DGRAM, 0);
    if (fd < 0) return LOOKUP_SILENT;
    timeout(fd);
    unsigned char answer[512];
    ssize_t count = -1;
    if (!connect(fd, (struct sockaddr *)&gateway, sizeof gateway)
        && send(fd, question, size, 0) == (ssize_t)size)
        count = recv(fd, answer, sizeof answer, 0);
    close(fd);
    if (count < 4 || answer[0] != question[0] || answer[1] != question[1]
        || !(answer[2] & 0x80)) return LOOKUP_SILENT;
    *rcode = answer[3] & 15;
    if (count != (ssize_t)(size + 16) || *rcode || answer[6] || answer[7] != 1
        || memcmp(answer + 12, question + 12, size - 12)
        || memcmp(answer + size, "\xc0\x0c\x00\x01\x00\x01", 6)
        || answer[size + 10] || answer[size + 11] != 4) return LOOKUP_NO_ADDRESS;
    memcpy(address, answer + size + 12, sizeof *address);
    return LOOKUP_OK;
}

static enum lookup_result lookup(const char *name, struct in_addr *address) {
    int rcode;
    enum lookup_result result = query("/etc/resolv.conf", name, address, &rcode);
    // Task output is not collected today; this line serves a future log.
    if (result != LOOKUP_OK)
        (void)fprintf(stderr, "lookup %s: %s rcode %d\n", name,
                      result == LOOKUP_SILENT ? "silent" : "no-address", rcode);
    return result;
}

enum fetch_result { FETCH_OK, FETCH_DNS = 6, FETCH_TCP, FETCH_RESPONSE };

static enum fetch_result request(struct in_addr address) {
    struct sockaddr_in server = { .sin_family = AF_INET, .sin_port = htons(port),
                                  .sin_addr = address };
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    if (fd < 0) return FETCH_TCP;
    timeout(fd);
    if (connect(fd, (struct sockaddr *)&server, sizeof server)) {
        close(fd);
        return FETCH_TCP;
    }
    const char get[] = "GET / HTTP/1.1\r\nHost: canaveral\r\nConnection: close\r\n\r\n";
    char body[sizeof response];
    size_t size = 0;
    if (write_all(fd, get, sizeof get - 1)) {
        while (size != sizeof body) {
            ssize_t count = recv(fd, body + size, sizeof body - size, 0);
            if (count <= 0) break;
            size += (size_t)count;
        }
    }
    close(fd);
    return size == sizeof response - 1 && !memcmp(body, response, size)
        ? FETCH_OK : FETCH_RESPONSE;
}

static enum fetch_result fetch(const char *name) {
    struct in_addr address;
    if (lookup(name, &address) != LOOKUP_OK) return FETCH_DNS;
    return request(address);
}

// Exit statuses of `steady`, each naming one failure. 6 to 8 are shared with
// `fetch`: no DNS answer ever, no TCP connection, no verified response.
enum steady_result {
    STEADY_NO_ADDRESS = 9,
    STEADY_ADDRESS_CHANGED = 10,
    STEADY_RESOLVER_SILENT = 11,
};

// Once the name first resolves, every lookup every 250 ms for `seconds` must
// return the same address, and the request goes to the address of the last
// one. The request comes last because the server stops listening for a
// while after serving one. Lookups are made from this container's own
// namespace.
static int steady(const char *name, unsigned long seconds) {
    struct in_addr first, again;
    const struct timespec retry = { .tv_nsec = 100000000 };
    unsigned attempt = 0;
    while (lookup(name, &first) != LOOKUP_OK) {
        if (++attempt == 120) return FETCH_DNS;
        (void)nanosleep(&retry, NULL);
    }
    again = first;
    const struct timespec step = { .tv_nsec = 250000000 };
    for (unsigned long sample = 0; sample <= seconds * 4; ++sample) {
        (void)nanosleep(&step, NULL);
        switch (lookup(name, &again)) {
        case LOOKUP_OK: break;
        case LOOKUP_SILENT: return STEADY_RESOLVER_SILENT;
        case LOOKUP_NO_ADDRESS: return STEADY_NO_ADDRESS;
        }
        if (again.s_addr != first.s_addr) return STEADY_ADDRESS_CHANGED;
    }
    enum fetch_result result = request(again);
    if (result != FETCH_OK) return result;
    const struct timespec running = { .tv_sec = 2 };
    (void)nanosleep(&running, NULL);
    return 0;
}

// The fixture's observer: from a namespace it joined with nsenter, look up
// `name` every 250 ms for `seconds` through the nameserver in `config`, and
// print one timestamped line per lookup, starting with `label`. Attached
// mode requires the first query to resolve within the fixture's bound.
static int watch(const char *name, unsigned long seconds, const char *config,
                 const char *label, int require_first) {
    const struct timespec step = { .tv_nsec = 250000000 };
    for (unsigned long sample = 0; sample < seconds * 4; ++sample) {
        struct timespec sent, started, done;
        struct in_addr address;
        int rcode;
        (void)clock_gettime(CLOCK_REALTIME, &sent);
        (void)clock_gettime(CLOCK_MONOTONIC, &started);
        enum lookup_result result = query(config, name, &address, &rcode);
        (void)clock_gettime(CLOCK_MONOTONIC, &done);
        char text[INET_ADDRSTRLEN] = "-";
        if (result == LOOKUP_OK) (void)inet_ntop(AF_INET, &address, text, sizeof text);
        long took = (done.tv_sec - started.tv_sec) * 1000 + (done.tv_nsec - started.tv_nsec) / 1000000;
        (void)fprintf(stderr, "%s %lld.%03ld #%lu %s rcode=%d address=%s took_ms=%ld\n",
                      label, (long long)sent.tv_sec, sent.tv_nsec / 1000000, sample,
                      result == LOOKUP_OK ? "ok"
                          : result == LOOKUP_SILENT ? "silent" : "no-address",
                      rcode, text, took);
        if (require_first && sample == 0 && (result != LOOKUP_OK || took > 250))
            return FETCH_DNS;
        (void)nanosleep(&step, NULL);
    }
    return 0;
}

static int seconds_argument(const char *text, unsigned long *seconds) {
    char *end = NULL;
    *seconds = strtoul(text, &end, 10);
    return end != text && !*end && *seconds != 0 && *seconds <= 600;
}

static int fail_with_output(void) {
    const char line[] = "fixture: known container stderr\n";
    return write_stdio(STDERR_FILENO, line, sizeof line - 1) ? 42 : 5;
}

/* Hold the volume until SIGTERM, then take three seconds to leave a file. */
static int leave_cleanly(int directory) {
    sigset_t term;
    int signal = 0;
    if (sigemptyset(&term) || sigaddset(&term, SIGTERM)
        || sigprocmask(SIG_BLOCK, &term, NULL) || sigwait(&term, &signal)) return 86;
    const struct timespec busy = { .tv_sec = 3 };
    (void)nanosleep(&busy, NULL);
    int fd = openat(directory, "clean", O_CREAT | O_EXCL | O_WRONLY | O_NOFOLLOW, 0600);
    return fd < 0 || fsync(fd) || fsync(directory) ? 86 : 0;
}

/* The one secret of the service: readable by this user alone, and fixed. */
/* The text is shifted by one, so that a search for the value on the host */
/* does not find this program. */
static int has_secret(void) {
    const char shifted[] = "tzouifujd!gjyuvsf!tfdsfu";
    const char path[] = "/run/secrets/fixture-token";
    char actual[sizeof shifted];
    struct stat info;
    int fd = open(path, O_RDONLY | O_NOFOLLOW);
    if (fd < 0 || fstat(fd, &info) || info.st_uid != getuid() || (info.st_mode & 07777) != 0400 ||
        read(fd, actual, sizeof actual) != (ssize_t)(sizeof shifted - 1) || close(fd)) return 0;
    for (size_t index = 0; index < sizeof shifted - 1; ++index)
        if (actual[index] + 1 != shifted[index]) return 0;
    /* The launcher sets the same value, and is not there to be changed. */
    const char *variable = getenv("FIXTURE_SECRET");
    if (!variable || strlen(variable) != sizeof shifted - 1 ||
        memcmp(variable, actual, sizeof shifted - 1)) return 0;
    if (open("/run/canaveral/launch", O_WRONLY) >= 0) return 0;
    return open(path, O_WRONLY) < 0
        && open("/run/secrets/another", O_CREAT | O_WRONLY, 0600) < 0;
}

/* The files of the service's model can be read, and nothing there changes. */
static int has_model(void) {
    const char expected[] = "fixture-model-marker\n";
    const char path[] = "/run/model/tiny.gguf";
    char actual[sizeof expected];
    int fd = open(path, O_RDONLY | O_NOFOLLOW);
    if (fd < 0 || read(fd, actual, sizeof actual) != (ssize_t)(sizeof expected - 1) ||
        memcmp(actual, expected, sizeof expected - 1) || close(fd)) return 0;
    return open(path, O_WRONLY) < 0 && unlink(path) &&
        open("/run/model/another", O_CREAT | O_WRONLY, 0600) < 0;
}

/* Start once, then require a fresh execution to reopen the same copy. */
/* With `hold`, the first run keeps writing to the volume until it is killed. */
/* With `term`, it ends on SIGTERM and the next run needs what it left. */
static int persist(int hold, int term) {
    const char *greeting = getenv("FIXTURE_GREETING");
    if (greeting == NULL || strcmp(greeting, "hello from the service")) return 85;
    if (!has_secret()) return 88;
    if (!has_model()) return 87;
    const char value[] = "fixture-volume-marker\n";
    int directory = open("/var/lib/data", O_RDONLY | O_DIRECTORY | O_NOFOLLOW);
    if (directory < 0) return 80;
    int fd = openat(directory, "marker", O_CREAT | O_EXCL | O_WRONLY | O_NOFOLLOW, 0600);
    if (fd >= 0) {
        if (!write_stdio(fd, value, sizeof value - 1) || fsync(fd) || fsync(directory)) return 81;
        if (term) return leave_cleanly(directory);
        const struct timespec between = { .tv_nsec = 20000000 };
        int busy = hold ? openat(directory, "busy", O_CREAT | O_WRONLY | O_NOFOLLOW, 0600) : -1;
        while (hold) {
            if (busy < 0 || pwrite(busy, value, sizeof value, 0) < 0 || fsync(busy)) return 86;
            (void)nanosleep(&between, NULL);
        }
        if (close(fd) || close(directory)) return 81;
        return 42;
    }
    if (errno != EEXIST) return 82;
    if (term && faccessat(directory, "clean", F_OK, 0)) return 87;
    fd = openat(directory, "marker", O_RDONLY | O_NOFOLLOW);
    char actual[sizeof value];
    if (fd < 0 || read(fd, actual, sizeof actual) != (ssize_t)(sizeof value - 1) ||
        memcmp(actual, value, sizeof value - 1) || close(fd) || close(directory)) return 83;
    return write_stdio(STDOUT_FILENO, actual, sizeof value - 1) ? 0 : 84;
}

static int larger_than(int directory, unsigned mebibytes) {
    struct statvfs volume;
    return !fstatvfs(directory, &volume)
        && (uint64_t)volume.f_blocks * volume.f_frsize > (uint64_t)mebibytes << 20;
}

/* Fill `bulk` with one byte per MiB block, from `first` up to `last`. */
static int fill(int directory, unsigned first, unsigned last) {
    static char block[1 << 20];
    int fd = openat(directory, "bulk", O_CREAT | O_WRONLY | O_APPEND | O_NOFOLLOW, 0600);
    if (fd < 0) return 0;
    for (unsigned at = first; at < last; ++at) {
        memset(block, 'a' + (int)(at % 26), sizeof block);
        // On a slow disk, more waiting data could pass the memory of the container.
        if (!write_stdio(fd, block, sizeof block) || fsync(fd)) return 0;
    }
    return !close(fd);
}

static int filled(int directory, unsigned last) {
    static char block[1 << 16];
    int fd = openat(directory, "bulk", O_RDONLY | O_NOFOLLOW);
    if (fd < 0) return 0;
    for (unsigned at = 0; at < last * 16; ++at) {
        if (read(fd, block, sizeof block) != (ssize_t)sizeof block) return 0;
        for (size_t i = 0; i < sizeof block; ++i)
            if (block[i] != 'a' + (int)(at / 16 % 26)) return 0;
    }
    return !close(fd);
}

/* The volume starts at 16 MiB. The first run uses it, waits until it is 32 MiB
 * and writes past the old end. The next run must find 48 MiB at once. */
static int grow(void) {
    const char value[] = "fixture-volume-marker\n";
    const struct timespec retry = { .tv_nsec = 100000000 };
    int directory = open("/var/lib/data", O_RDONLY | O_DIRECTORY | O_NOFOLLOW);
    if (directory < 0) return 80;
    int fd = openat(directory, "marker", O_CREAT | O_EXCL | O_WRONLY | O_NOFOLLOW, 0600);
    if (fd < 0) {
        if (errno != EEXIST || !larger_than(directory, 36)) return 85;
        if (!filled(directory, 20) || !fill(directory, 20, 34) || !filled(directory, 34)) return 86;
        return write_stdio(STDOUT_FILENO, value, sizeof value - 1) ? 0 : 84;
    }
    if (larger_than(directory, 16) || fsync(directory)) return 81;
    for (unsigned attempt = 0; !larger_than(directory, 20); ++attempt) {
        if (attempt == 600) return 87;
        (void)nanosleep(&retry, NULL);
    }
    if (!fill(directory, 0, 20)) return 88;
    if (openat(directory, "grown", O_CREAT | O_EXCL | O_WRONLY | O_NOFOLLOW, 0600) < 0) return 89;
    for (;;) (void)pause();
}

/* Number a line every 100 ms and let the health check connect, for ever. */
static int count(void) {
    int server = socket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_in local = { .sin_family = AF_INET, .sin_port = htons(port) };
    if (server < 0 || bind(server, (struct sockaddr *)&local, sizeof local)
        || listen(server, 8) || fcntl(server, F_SETFL, O_NONBLOCK)) return 3;
    const struct timespec step = { .tv_nsec = 100000000 };
    for (unsigned long number = 0;; ++number) {
        char line[32];
        int size = snprintf(line, sizeof line, "count %lu\n", number);
        if (!write_stdio(STDOUT_FILENO, line, (size_t)size)) return 5;
        for (int client; (client = accept(server, NULL, NULL)) >= 0;) close(client);
        (void)nanosleep(&step, NULL);
    }
}

/* Fill the volume, and go on once somebody made room in it. */
static int full(void) {
    static char block[1 << 20];
    const char value[] = "fixture-volume-marker\n";
    const struct timespec retry = { .tv_nsec = 100000000 };
    int directory = open("/var/lib/data", O_RDONLY | O_DIRECTORY | O_NOFOLLOW);
    if (directory < 0) return 80;
    int marker = openat(directory, "marker", O_CREAT | O_EXCL | O_WRONLY | O_NOFOLLOW, 0600);
    int fd = openat(directory, "bulk", O_CREAT | O_EXCL | O_WRONLY | O_NOFOLLOW, 0600);
    if (marker < 0 || fd < 0) return 81;
    unsigned written = 0;
    for (; write(fd, block, sizeof block) == (ssize_t)sizeof block; ++written)
        if (written == 64) return 82;
    if (write(fd, block, sizeof block) >= 0 || errno != ENOSPC || written < 8) return 83;
    if (fsync(fd) || close(fd)) return 84;
    if (openat(directory, "full", O_CREAT | O_EXCL | O_WRONLY | O_NOFOLLOW, 0600) < 0) return 85;
    for (unsigned attempt = 0; !faccessat(directory, "bulk", F_OK, 0); ++attempt) {
        if (attempt == 900) return 86;
        (void)nanosleep(&retry, NULL);
    }
    if (!write_stdio(marker, value, sizeof value - 1) || fsync(marker)) return 87;
    return write_stdio(STDOUT_FILENO, value, sizeof value - 1) ? 0 : 88;
}

int main(int argc, char **argv) {
    if (argc == 2 && !strcmp(argv[1], "count")) return count();
    if (argc == 2 && !strcmp(argv[1], "persist-full")) return full();
    if (argc == 2 && !strcmp(argv[1], "persist-grow")) return grow();
    if (argc == 2 && !strcmp(argv[1], "persist")) return persist(0, 0);
    if (argc == 2 && !strcmp(argv[1], "persist-hold")) return persist(1, 0);
    if (argc == 2 && !strcmp(argv[1], "persist-term")) return persist(0, 1);
    unsigned long seconds;
    if (argc == 2 && !strcmp(argv[1], "fail-with-output")) return fail_with_output();
    if (argc == 2 && !strcmp(argv[1], "serve")) return serve();
    if (argc == 4 && !strcmp(argv[1], "steady"))
        return seconds_argument(argv[3], &seconds) ? steady(argv[2], seconds) : 5;
    if ((argc == 5 || argc == 6)
        && (!strcmp(argv[1], "watch") || !strcmp(argv[1], "watch-attached")))
        return seconds_argument(argv[3], &seconds)
            ? watch(argv[2], seconds, argv[4], argc == 6 ? argv[5] : "client-dns",
                    !strcmp(argv[1], "watch-attached")) : 5;
    if (argc != 3 || strcmp(argv[1], "fetch")) return 5;
    const struct timespec retry = { .tv_nsec = 100000000 };
    enum fetch_result furthest = FETCH_DNS;
    for (unsigned attempt = 0; attempt < 120; ++attempt) {
        enum fetch_result result = fetch(argv[2]);
        if (result == FETCH_OK) {
            const struct timespec running = { .tv_sec = 2 };
            (void)nanosleep(&running, NULL);
            return 0;
        }
        if (result > furthest) furthest = result;
        (void)nanosleep(&retry, NULL);
    }
    return furthest;
}
