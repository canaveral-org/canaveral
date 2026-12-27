#define _POSIX_C_SOURCE 200809L
#include <errno.h>
#include <fcntl.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

// The host put this program on the volume, owned by root and set-user-ID.
static int planted_program_runs(void) {
    struct stat info;
    if (stat("/config/planted", &info) != 0 || info.st_uid != 0
        || (info.st_mode & S_ISUID) == 0) {
        return 1;
    }
    pid_t child = fork();
    if (child == 0) {
        execl("/config/planted", "planted", (char *)NULL);
        _exit(errno == EACCES ? 0 : 1);
    }
    int status = 1;
    return child < 0 || waitpid(child, &status, 0) != child || status != 0;
}

static int directory_probe(void) {
    int marker = open("/config/ran", O_WRONLY | O_CREAT | O_EXCL, 0600);
    if (marker < 0) {
        return 2;
    }
    int file = open("/media/forbidden", O_WRONLY | O_CREAT | O_EXCL, 0600);
    if (file >= 0 || errno != EROFS) {
        return 3;
    }
    if (planted_program_runs()) {
        return 5;
    }
    if (write(marker, "ready", 5) != 5 || close(marker) != 0) {
        return 4;
    }
    return 0;
}

int main(int argc, char **argv) {
    if (argc == 2 && strcmp(argv[1], "directory-probe") == 0) {
        int result = directory_probe();
        if (result != 0) {
            return result;
        }
    }
    const struct timespec run = { .tv_sec = 120, .tv_nsec = 0 };
    return nanosleep(&run, 0) != 0;
}
