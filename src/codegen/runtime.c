/* Writ runtime for compiled programs: failure messages and the entry point.
 * Compiled with -DWRIT_TESTS for `writ test --compiled`, where the program
 * runs the test whose number is argv[1] and reports on stdout. */

#include <math.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

int64_t writ_depth = 0;

static char msg[8192];
static size_t msg_len = 0;

static void put(const char *s, size_t n) {
    if (n > sizeof msg - msg_len) n = sizeof msg - msg_len;
    memcpy(msg + msg_len, s, n);
    msg_len += n;
}

void writ_msg_text(const char *s, int64_t n) { put(s, (size_t)n); }

void writ_msg_int(int64_t v) {
    char b[32];
    int n = snprintf(b, sizeof b, "%lld", (long long)v);
    put(b, (size_t)n);
}

void writ_msg_bool(int64_t v) { v ? put("true", 4) : put("false", 5); }

/* As Rust prints an f64 (the interpreter's format): the shortest digits that
 * read back as the same number, written without an exponent. */
void writ_msg_float(double x) {
    if (isnan(x)) { put("NaN", 3); return; }
    if (isinf(x)) { x < 0 ? put("-inf", 4) : put("inf", 3); return; }
    char e[40];
    int p;
    for (p = 0; p < 17; p++) {
        snprintf(e, sizeof e, "%.*e", p, x);
        if (strtod(e, NULL) == x) break;
    }
    char digits[24];
    size_t n = 0;
    const char *c = e;
    if (*c == '-') { put("-", 1); c++; }
    for (; *c && *c != 'e'; c++)
        if (*c != '.') digits[n++] = *c;
    int point = atoi(c + 1) + 1;
    if (point <= 0) {
        put("0.", 2);
        for (int i = 0; i < -point; i++) put("0", 1);
        put(digits, n);
    } else if ((size_t)point >= n) {
        put(digits, n);
        for (size_t i = n; i < (size_t)point; i++) put("0", 1);
    } else {
        put(digits, (size_t)point);
        put(".", 1);
        put(digits + point, n - (size_t)point);
    }
}

void writ_fail(const char *where, int64_t where_len, int64_t module, int64_t lo, int64_t hi) {
#ifdef WRIT_TESTS
    (void)where; (void)where_len;
    printf("FAIL\t%lld\t%lld\t%lld\n%.*s\n", (long long)module, (long long)lo, (long long)hi,
           (int)msg_len, msg);
    fflush(stdout);
    exit(1);
#else
    (void)module; (void)lo; (void)hi;
    fprintf(stderr, "error: %.*s\n  --> %.*s\n", (int)msg_len, msg, (int)where_len, where);
    exit(101);
#endif
}

void writ_entry(int64_t n);

int main(int argc, char **argv) {
#ifdef WRIT_TESTS
    if (argc < 2) return 2;
    writ_entry(strtoll(argv[1], NULL, 10));
    printf("PASS\n");
#else
    (void)argc; (void)argv;
    writ_entry(0);
#endif
    return 0;
}
