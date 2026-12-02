#define _GNU_SOURCE
#undef open
#undef ioctl
#undef execl
#include <errno.h>
#include <fcntl.h>
#include <linux/btrfs.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <unistd.h>

static ino_t opened_inode;
static int opened_fd = -1;
static int open_count;

static void replace_path(void)
{
    if (rename(getenv("FIXTURE_ROOT"), getenv("FIXTURE_DETACHED")) != 0 ||
        rename(getenv("FIXTURE_FOREIGN"), getenv("FIXTURE_ROOT")) != 0)
        exit(2);
}

int fixture_open(const char *path, int flags, ...)
{
    const char *scenario = getenv("FIXTURE_CASE");
    if (++open_count != 1 || strcmp(path, "/mnt/pool/backups/checklist") ||
        flags != (O_RDONLY | O_DIRECTORY | O_NOFOLLOW))
        exit(2);
    if (!strcmp(scenario, "missing")) {
        errno = ENOENT;
        return -1;
    }
    if (!strcmp(scenario, "replaced-before"))
        replace_path();
    int fd = open(getenv("FIXTURE_ROOT"), flags);
    struct stat attributes;
    if (fd < 0 || fstat(fd, &attributes) != 0)
        exit(2);
    opened_fd = fd;
    opened_inode = attributes.st_ino;
    return fd;
}

int fixture_ioctl(int fd, unsigned long request, ...)
{
    if (fd != opened_fd || request != BTRFS_IOC_FS_INFO)
        exit(2);
    const char *scenario = getenv("FIXTURE_CASE");
    if (!strcmp(scenario, "not-btrfs")) {
        errno = ENOTTY;
        return -1;
    }
    if (!strcmp(scenario, "replaced-after"))
        replace_path();
    struct stat attributes;
    if (fstat(fd, &attributes) != 0 || attributes.st_ino != opened_inode)
        exit(2);

    va_list arguments;
    va_start(arguments, request);
    struct btrfs_ioctl_fs_info_args *info = va_arg(arguments, struct btrfs_ioctl_fs_info_args *);
    va_end(arguments);
    const unsigned char approved[] = {
        0x12, 0x63, 0xc0, 0xb5, 0x99, 0xbe, 0x4b, 0xd5,
        0xa8, 0x37, 0x2c, 0x43, 0x8a, 0xb7, 0x3c, 0xfa,
    };
    if (!strcmp(scenario, "replaced-before"))
        memset(info->fsid, 0xff, sizeof(info->fsid));
    else
        memcpy(info->fsid, approved, sizeof(approved));
    return 0;
}

int fixture_execl(const char *path, const char *name, ...)
{
    va_list arguments;
    va_start(arguments, name);
    const char *mode = va_arg(arguments, char *);
    const char *end = va_arg(arguments, char *);
    va_end(arguments);
    struct stat attributes;
    if (strcmp(path, "/usr/local/bin/checklist-server") || strcmp(name, "checklist-server") ||
        strcmp(mode, "--private-backup-worker-btrfs-fd") || end != NULL ||
        fstat(3, &attributes) != 0 || attributes.st_ino != opened_inode ||
        (fcntl(3, F_GETFD) & FD_CLOEXEC) != 0)
        exit(2);
    int file = openat(3, "fd-write", O_CREAT | O_EXCL | O_WRONLY, 0600);
    if (file < 0 || write(file, "verified\n", 9) != 9 || close(file) != 0)
        exit(2);
    puts("WORKER_ADOPTED_FD");
    exit(0);
}
