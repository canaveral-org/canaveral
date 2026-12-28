#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/netlink.h>
#include <netinet/in.h>
#include <sched.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/mount.h>
#include <sys/prctl.h>
#include <sys/sendfile.h>
#include <sys/shm.h>
#include <sys/signalfd.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <sys/types.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <unistd.h>

static int denied(long result) {
    return result == -1 && errno == ENOSYS;
}

static int data_path(void) {
    char body[] = "nginx data path";
    const char path[] = "/tmp/data-path";
    int file = open(path, O_RDWR | O_CREAT | O_EXCL, 0600);
    if (file < 0 || unlink(path) != 0) return 23;
    struct iovec tail = {.iov_base = body + 1, .iov_len = sizeof(body) - 1};
    // Keep the new kernel interface denied so libc can use positional I/O.
    if (!denied(syscall(SYS_pwritev2, file, &tail, 1, 1L, 0L, 0))) return 24;
    if (pwrite(file, body, 1, 0) != 1) return 25;
    if (pwritev2(file, &tail, 1, 1, 0) != (ssize_t)tail.iov_len) return 26;
    if (pwritev(file, &tail, 1, 1) != (ssize_t)tail.iov_len) return 27;
    char positioned[sizeof(body)];
    struct iovec read_back = {.iov_base = positioned, .iov_len = sizeof(positioned)};
    if (!denied(syscall(SYS_preadv2, file, &read_back, 1, 0L, 0L, 0))) return 28;
    if (preadv2(file, &read_back, 1, 0, 0) != (ssize_t)sizeof(positioned)
        || memcmp(positioned, body, sizeof(body)) != 0) return 29;
    memset(positioned, 0, sizeof(positioned));
    if (preadv(file, &read_back, 1, 0) != (ssize_t)sizeof(positioned)
        || memcmp(positioned, body, sizeof(body)) != 0) return 30;
    int sockets[2];
    if (socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, sockets) != 0) return 31;
    off_t offset = 0;
    if (sendfile(sockets[0], file, &offset, sizeof(body)) != (ssize_t)sizeof(body)
        || offset != (off_t)sizeof(body)) return 32;
    char received[sizeof(body)];
    if (recv(sockets[1], received, sizeof(received), MSG_WAITALL) != (ssize_t)sizeof(received)
        || memcmp(received, body, sizeof(body)) != 0) return 33;
    close(sockets[0]);
    close(sockets[1]);
    close(file);
    return 0;
}

static int pids_limited(void) {
    int descriptors[2];
    if (pipe2(descriptors, O_CLOEXEC) != 0) return 0;
    pid_t children[128];
    size_t spawned = 0;
    int limited = 0;
    while (spawned < sizeof(children) / sizeof(*children)) {
        pid_t child = fork();
        if (child == -1) {
            limited = errno == EAGAIN && spawned >= 16 && spawned <= 32;
            break;
        }
        if (child == 0) {
            close(descriptors[1]);
            char value;
            _exit(read(descriptors[0], &value, 1) == 0 ? 0 : 1);
        }
        children[spawned++] = child;
    }
    close(descriptors[1]);
    close(descriptors[0]);
    for (size_t i = 0; i < spawned; ++i) {
        int status = 0;
        if (waitpid(children[i], &status, 0) != children[i] || status != 0) limited = 0;
    }
    return limited;
}

static int tmpfs_limited(const char *path) {
    const size_t mib = 1024 * 1024;
    static char data[1024 * 1024];
    int file = open(path, O_WRONLY | O_CREAT | O_EXCL, 0600);
    if (file < 0) return 0;
    size_t total = 0;
    int limited = 0;
    while (total < 66 * mib) {
        ssize_t written = write(file, data, sizeof(data));
        if (written == -1) {
            limited = errno == ENOSPC && total >= 63 * mib && total <= 64 * mib;
            break;
        }
        if (written <= 0) break;
        total += (size_t)written;
    }
    close(file);
    unlink(path);
    return limited;
}

// Without a capability, in the network namespace that the runtime prepared.
static int low_port(void) {
    int listener = socket(AF_INET, SOCK_STREAM | SOCK_CLOEXEC, 0);
    struct sockaddr_in address = {.sin_family = AF_INET, .sin_port = htons(80)};
    int bound = listener >= 0
        && bind(listener, (struct sockaddr *)&address, sizeof(address)) == 0
        && listen(listener, 1) == 0;
    close(listener);
    return bound;
}

// Every place that is writable without a volume. The process may set the
// bits on a program of its own, and still can't run it from there.
static int set_user_id_gives_nothing(const char *path) {
    static char data[1 << 16];
    int source = open("/proc/self/exe", O_RDONLY | O_CLOEXEC);
    int copy = open(path, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0700);
    if (source < 0 || copy < 0) return 0;
    ssize_t size;
    while ((size = read(source, data, sizeof(data))) > 0) {
        if (write(copy, data, (size_t)size) != size) return 0;
    }
    struct stat info;
    const mode_t bits = S_ISUID | S_ISGID;
    if (size != 0 || fchmod(copy, bits | 0755) != 0 || fstat(copy, &info) != 0
        || (info.st_mode & bits) != bits || info.st_uid != 65534) return 0;
    close(source);
    close(copy);
    pid_t child = fork();
    if (child == 0) {
        execl(path, path, "--executed", (char *)NULL);
        _exit(errno == EACCES ? 0 : 1);
    }
    int status = 1;
    int refused = child > 0 && waitpid(child, &status, 0) == child && status == 0;
    return refused && chmod(path, 0600) == 0 && unlink(path) == 0;
}

static int file_lock(void) {
    int first = open("/tmp/lock", O_RDWR | O_CREAT | O_CLOEXEC, 0600);
    int second = open("/tmp/lock", O_RDWR | O_CLOEXEC);
    int locked = first >= 0 && second >= 0 && flock(first, LOCK_EX | LOCK_NB) == 0
        && flock(second, LOCK_EX | LOCK_NB) == -1 && errno == EWOULDBLOCK;
    close(first);
    close(second);
    return locked && unlink("/tmp/lock") == 0;
}

static int truncate_by_path(void) {
    struct stat info;
    int file = open("/tmp/dropped", O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
    int emptied = file >= 0 && write(file, "table", 5) == 5 && truncate("/tmp/dropped", 0) == 0
        && fstat(file, &info) == 0 && info.st_size == 0;
    close(file);
    return emptied && truncate("/isolation", 0) == -1 && (errno == EROFS || errno == EACCES)
        && unlink("/tmp/dropped") == 0;
}

// Two processes share it, and it is gone once both have let go.
static int shared_memory(void) {
    int segment = shmget(IPC_PRIVATE, 4096, IPC_CREAT | 0600);
    int *value = segment < 0 ? (void *)-1 : shmat(segment, NULL, 0);
    if (value == (void *)-1 || shmctl(segment, IPC_RMID, NULL) != 0) return 0;
    pid_t child = fork();
    if (child == 0) {
        *value = 7;
        _exit(shmdt(value) == 0 ? 0 : 1);
    }
    int status = 1;
    int shared = child > 0 && waitpid(child, &status, 0) == child && status == 0 && *value == 7;
    return shared && shmdt(value) == 0 && shmat(segment, NULL, 0) == (void *)-1;
}

static int timers_and_signals(void) {
    sigset_t set;
    sigemptyset(&set);
    sigaddset(&set, SIGALRM);
    if (sigprocmask(SIG_BLOCK, &set, NULL) != 0) return 0;
    int file = signalfd(-1, &set, SFD_CLOEXEC);
    struct itimerval soon = {.it_value = {.tv_usec = 1000}};
    struct signalfd_siginfo info;
    int told = file >= 0 && setitimer(ITIMER_REAL, &soon, NULL) == 0
        && read(file, &info, sizeof(info)) == sizeof(info) && info.ssi_signo == SIGALRM;
    close(file);
    return told && sigprocmask(SIG_UNBLOCK, &set, NULL) == 0;
}

static int scheduler_is_read_only(void) {
    struct sched_param param;
    int root = open("/", O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    int moved = root >= 0 && fchdir(root) == 0;
    close(root);
    // A libc may answer these itself, so ask the kernel.
    return moved && syscall(SYS_sched_getscheduler, 0) == SCHED_OTHER
        && syscall(SYS_sched_getparam, 0, &param) == 0
        && denied(syscall(SYS_sched_setscheduler, 0, SCHED_OTHER, &param))
        && denied(syscall(SYS_sched_setparam, 0, &param));
}

static int only_harmless_process_options(void) {
    return prctl(PR_SET_PDEATHSIG, SIGTERM) == 0 && prctl(PR_SET_PDEATHSIG, 0) == 0
        && denied(prctl(PR_SET_DUMPABLE, 0)) && denied(prctl(PR_SET_KEEPCAPS, 1))
        && denied(prctl(PR_CAP_AMBIENT, PR_CAP_AMBIENT_CLEAR_ALL, 0, 0, 0));
}

static int baseline(void) {
    if (geteuid() == 0) return 20;
    int netlink = socket(AF_NETLINK, SOCK_DGRAM | SOCK_CLOEXEC, NETLINK_ROUTE);
    if (netlink < 0) return 18;
    close(netlink);
    int uptime = open("/proc/uptime", O_RDONLY | O_CLOEXEC);
    char sample;
    if (uptime < 0 || read(uptime, &sample, 1) != 1) return 19;
    close(uptime);
    return 0;
}

int main(int argc, char **argv) {
    if (argc == 2 && strcmp(argv[1], "--baseline") == 0) return baseline();
    if (argc == 2 && strcmp(argv[1], "--executed") == 0) return 99;
    int data_path_status = data_path();
    if (data_path_status != 0) return data_path_status;
    if (!denied(syscall(SYS_clone3, NULL, 0))) return 34;
#if defined(__x86_64__)
    pid_t child = (pid_t)syscall(SYS_fork);
    if (child == 0) _exit(0);
    if (child < 0) {
        perror("native raw fork");
        return 21;
    }
    int status;
    if (waitpid(child, &status, 0) != child || status != 0) return 21;
    const char *path = "/tmp/legacy-io";
    int legacy_file = (int)syscall(SYS_creat, path, 0600);
    if (legacy_file < 0) {
        perror("native raw creat");
        return 22;
    }
    if (close(legacy_file) != 0) return 22;
    legacy_file = (int)syscall(SYS_open, path, O_RDONLY, 0);
    if (legacy_file < 0) {
        perror("native raw open");
        return 22;
    }
    if (close(legacy_file) != 0 || unlink(path) != 0) return 22;
#endif
    if (!denied(unshare(CLONE_NEWNS))) return 10;
    if (!denied(mount("tmpfs", "/tmp", "tmpfs", 0, "size=4096"))) return 11;
    if (!denied(socket(AF_VSOCK, SOCK_STREAM, 0))) return 12;
    // A protocol other than TCP and UDP would load its kernel module.
    if (!denied(socket(AF_INET, SOCK_STREAM, IPPROTO_SCTP))) return 35;
    if (!denied(socket(AF_INET6, SOCK_SEQPACKET | SOCK_CLOEXEC, IPPROTO_SCTP))) return 35;
    if (!denied(socket(AF_INET, SOCK_DCCP, IPPROTO_DCCP))) return 35;
    if (!denied(socket(AF_INET, SOCK_DGRAM, IPPROTO_UDPLITE))) return 35;
    const int flags = SOCK_CLOEXEC | SOCK_NONBLOCK;
    const int allowed[][2] = {
        {SOCK_STREAM, 0}, {SOCK_STREAM | flags, IPPROTO_TCP},
        {SOCK_DGRAM | SOCK_CLOEXEC, 0}, {SOCK_DGRAM | SOCK_NONBLOCK, IPPROTO_UDP},
    };
    for (size_t i = 0; i < sizeof(allowed) / sizeof(*allowed); ++i) {
        int internet = socket(AF_INET, allowed[i][0], allowed[i][1]);
        if (internet < 0) return 36;
        close(internet);
        // The host may lack IPv6, but the filter must not be what refuses it.
        internet = socket(AF_INET6, allowed[i][0], allowed[i][1]);
        if (denied(internet)) return 37;
        if (internet >= 0) close(internet);
    }
    int multipath = socket(AF_INET, SOCK_STREAM | flags, 262);
    if (denied(multipath)) return 38;
    if (multipath >= 0) close(multipath);
    // The kernel ignores the upper half of the protocol register.
    long padded = syscall(SYS_socket, (long)AF_INET, (long)SOCK_STREAM, (1L << 32) | IPPROTO_TCP);
    if (padded < 0) return 39;
    close((int)padded);
    int root = open("/was-writable", O_WRONLY | O_CREAT | O_EXCL, 0600);
    if (root != -1 || errno != EROFS) return 13;
    int kcore = open("/proc/kcore", O_RDONLY);
    if (kcore >= 0) {
        char sample;
        if (read(kcore, &sample, 1) != 0) return 14;
        close(kcore);
    } else if (errno != EACCES && errno != EPERM && errno != ENOENT) {
        return 14;
    }
    if (!denied(mknod("/tmp/unwanted-device", S_IFCHR | 0600, 0))) return 15;
    if (!pids_limited()) return 16;
    if (!tmpfs_limited("/tmp/write-budget")) return 17;
    if (!tmpfs_limited("/run/write-budget")) return 37;
    if (!low_port()) return 38;
    if (!set_user_id_gives_nothing("/tmp/own")) return 39;
    if (!set_user_id_gives_nothing("/run/own")) return 40;
    if (!file_lock()) return 41;
    if (!only_harmless_process_options()) return 42;
    if (!shared_memory()) return 43;
    if (!timers_and_signals()) return 44;
    if (!scheduler_is_read_only()) return 45;
    if (!truncate_by_path()) return 46;
    if (!denied(socket(AF_NETLINK, SOCK_DGRAM | SOCK_CLOEXEC, NETLINK_ROUTE))) return 18;
    int uptime = open("/proc/uptime", O_RDONLY | O_CLOEXEC);
    if (uptime < 0) return 19;
    char sample;
    if (read(uptime, &sample, 1) != 0) return 19;
    close(uptime);
    return 0;
}
