#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "textkit.h"

static int usage(void) {
  fprintf(stderr, "usage: textkit reverse <word>... | textkit merge <a-b>...\n");
  return 2;
}

static int reverse(int argc, char **argv) {
  char line[1024] = "";
  for (int i = 0; i < argc; i++) {
    if (strlen(line) + strlen(argv[i]) + 2 > sizeof(line)) {
      fprintf(stderr, "textkit: input too long\n");
      return 1;
    }
    if (i > 0) {
      strcat(line, " ");
    }
    strcat(line, argv[i]);
  }
  reverse_words(line);
  printf("%s\n", line);
  return 0;
}

static int merge(int argc, char **argv) {
  Interval *v = malloc(sizeof(Interval) * (argc > 0 ? argc : 1));
  for (int i = 0; i < argc; i++) {
    if (sscanf(argv[i], "%d-%d", &v[i].start, &v[i].end) != 2) {
      fprintf(stderr, "textkit: bad interval %s\n", argv[i]);
      return 1;
    }
  }
  int n = merge_intervals(v, argc);
  for (int i = 0; i < n; i++) {
    printf(i == 0 ? "%d-%d" : " %d-%d", v[i].start, v[i].end);
  }
  printf("\n");
  free(v);
  return 0;
}

int main(int argc, char **argv) {
  if (argc < 2) {
    return usage();
  }
  if (strcmp(argv[1], "reverse") == 0) {
    return reverse(argc - 2, argv + 2);
  }
  if (strcmp(argv[1], "merge") == 0) {
    return merge(argc - 2, argv + 2);
  }
  return usage();
}
