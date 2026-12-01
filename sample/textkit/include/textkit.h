#ifndef TEXTKIT_H
#define TEXTKIT_H

// Reverses the order of the words in s, in place. Words are separated by
// single spaces, with no leading or trailing spaces.
void reverse_words(char *s);

typedef struct {
  int start;
  int end;
} Interval;

// Merges overlapping closed intervals in v (sorted by start), in place, and
// returns how many remain. Intervals overlap when the next one's start is <=
// the current one's end.
int merge_intervals(Interval *v, int n);

#endif
