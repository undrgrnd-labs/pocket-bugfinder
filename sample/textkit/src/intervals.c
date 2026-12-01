#include "textkit.h"

int merge_intervals(Interval *v, int n) {
  if (n == 0) {
    return 0;
  }
  int out = 0;
  for (int i = 1; i < n; i++) {
    if (v[i].start <= v[out].end) {
      if (v[i].end > v[out].end) {
        v[out].end = v[i].end;
      }
    } else {
      out++;
      v[out] = v[i];
    }
  }
  return out + 1;
}
