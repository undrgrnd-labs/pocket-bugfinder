#include <string.h>

#include "textkit.h"

static void reverse_range(char *s, int i, int j) {
  while (i < j) {
    char t = s[i];
    s[i] = s[j];
    s[j] = t;
    i++;
    j--;
  }
}

// Reverse the whole string, then put each word back the right way round.
void reverse_words(char *s) {
  int n = strlen(s);
  reverse_range(s, 0, n - 1);
  int start = 0;
  for (int i = 0; i < n; i++) {
    if (s[i] == ' ') {
      reverse_range(s, start, i - 1);
      start = i + 1;
    }
  }
}
