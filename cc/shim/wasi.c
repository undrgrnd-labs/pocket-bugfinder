// What wasi-libc lacks that wcc uses: temporary files. They go in /tmp, which
// these create if the machine has none.
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

static unsigned next_name(void) {
  static unsigned counter;
  struct timespec now;
  clock_gettime(CLOCK_REALTIME, &now);
  return (unsigned)now.tv_nsec * 2654435761u + ++counter * 40503u;
}

int mkstemps(char *template, int suffixlen) {
  size_t len = strlen(template);
  if (suffixlen < 0 || len < (size_t)suffixlen + 6) {
    errno = EINVAL;
    return -1;
  }
  char *xs = template + len - suffixlen - 6;
  if (memcmp(xs, "XXXXXX", 6) != 0) {
    errno = EINVAL;
    return -1;
  }
  mkdir("/tmp", 0777);
  static const char digits[] = "abcdefghijklmnopqrstuvwxyz0123456789";
  for (int attempt = 0; attempt < 100; ++attempt) {
    unsigned name = next_name();
    for (int i = 0; i < 6; ++i) {
      xs[i] = digits[name % 36];
      name /= 36;
    }
    int fd = open(template, O_RDWR | O_CREAT | O_EXCL, 0600);
    if (fd >= 0 || errno != EEXIST) {
      return fd;
    }
  }
  errno = EEXIST;
  return -1;
}

FILE *tmpfile(void) {
  char template[] = "/tmp/wcc-XXXXXX";
  int fd = mkstemps(template, 0);
  if (fd < 0) {
    return NULL;
  }
  unlink(template);
  return fdopen(fd, "w+");
}
