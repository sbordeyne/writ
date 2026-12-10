/* Writ runtime for compiled programs: reference-counted heap values, failure
 * messages, capabilities and the entry point. Compiled with -DWRIT_TESTS for
 * `writ test --compiled`, where the program runs the test whose number is
 * argv[1] and reports on stdout.
 *
 * Every heap object starts with a count and a descriptor. A negative count
 * marks a static object (literals, unit variants) that is never freed. */

#include <math.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

enum { KIND_DATA = 0, KIND_LIST = 1, KIND_STRING = 2 };
/* Field kinds, one letter each in writ_desc.kinds. */
enum { F_INT = 'i', F_FLOAT = 'f', F_BOOL = 'b', F_UNIT = 'u', F_HEAP = 'h' };

typedef struct writ_desc {
    int64_t kind;
    int64_t tag;
    const char *name;
    int64_t name_len;
    int64_t nfields;
    const char *kinds;  /* a field kind per field; for a list, the item kind */
    const char *names;  /* field names, each followed by a NUL */
    int64_t positional; /* displayed as Name(value) */
} writ_desc;

typedef struct obj {
    int64_t rc;
    const writ_desc *desc;
    int64_t slots[];
} obj;

/* Strings: slots[0] is the length in bytes, the bytes follow. */
/* Lists: slots[0] is the length, slots[1] the capacity, items follow. */

const writ_desc writ_string_desc = {KIND_STRING, 0, "String", 6, 0, "", "", 0};

int64_t writ_depth = 0;
/* Objects allocated and not yet freed: a passing compiled test must end at 0. */
static int64_t live = 0;

static _Noreturn void out_of_memory(void) {
    fputs("error: out of memory\n", stderr);
    exit(101);
}

obj *writ_alloc(const writ_desc *desc, int64_t slots) {
    obj *o = malloc(sizeof(obj) + (size_t)slots * sizeof(int64_t));
    if (!o) out_of_memory();
    o->rc = 1;
    o->desc = desc;
    live++;
    return o;
}

void writ_retain(obj *o) {
    if (o && o->rc > 0) o->rc++;
}

static char item_kind(const obj *list) { return list->desc->kinds[0]; }

void writ_release(obj *o) {
    if (!o || o->rc <= 0 || --o->rc > 0) return;
    const writ_desc *d = o->desc;
    if (d->kind == KIND_DATA) {
        for (int64_t i = 0; i < d->nfields; i++)
            if (d->kinds[i] == F_HEAP) writ_release((obj *)o->slots[i]);
    } else if (d->kind == KIND_LIST && item_kind(o) == F_HEAP) {
        for (int64_t i = 0; i < o->slots[0]; i++) writ_release((obj *)o->slots[2 + i]);
    }
    live--;
    free(o);
}

/* ------------------------------------------------------------ strings */

static const char *bytes(const obj *s) { return (const char *)&s->slots[1]; }
static int64_t blen(const obj *s) { return s->slots[0]; }

static obj *new_string(const char *b, size_t n) {
    obj *s = writ_alloc(&writ_string_desc, 1 + (int64_t)((n + 7) / 8));
    s->slots[0] = (int64_t)n;
    memcpy((char *)&s->slots[1], b, n);
    return s;
}

obj *writ_str_concat(const obj *a, const obj *b) {
    size_t n = (size_t)(blen(a) + blen(b));
    obj *s = writ_alloc(&writ_string_desc, 1 + (int64_t)((n + 7) / 8));
    s->slots[0] = (int64_t)n;
    memcpy((char *)&s->slots[1], bytes(a), (size_t)blen(a));
    memcpy((char *)&s->slots[1] + blen(a), bytes(b), (size_t)blen(b));
    return s;
}

/* Byte order, as the interpreter compares strings. */
int64_t writ_str_cmp(const obj *a, const obj *b) {
    size_t n = (size_t)(blen(a) < blen(b) ? blen(a) : blen(b));
    int c = memcmp(bytes(a), bytes(b), n);
    if (c) return c < 0 ? -1 : 1;
    return blen(a) < blen(b) ? -1 : blen(a) > blen(b);
}

int64_t writ_str_len(const obj *s) {
    int64_t count = 0;
    for (int64_t i = 0; i < blen(s); i++)
        if ((bytes(s)[i] & 0xC0) != 0x80) count++;
    return count;
}

/* ------------------------------------------------------------ text output */

typedef struct buf {
    char *data;
    size_t len, cap;
} buf;

static void put(buf *b, const char *s, size_t n) {
    if (b->len + n > b->cap) {
        size_t cap = b->cap ? b->cap * 2 : 64;
        while (cap < b->len + n) cap *= 2;
        b->data = realloc(b->data, cap);
        if (!b->data) out_of_memory();
        b->cap = cap;
    }
    memcpy(b->data + b->len, s, n);
    b->len += n;
}

static void put_int(buf *b, int64_t v) {
    char s[32];
    int n = snprintf(s, sizeof s, "%lld", (long long)v);
    put(b, s, (size_t)n);
}

/* As Rust prints an f64 (the interpreter's format): the shortest digits that
 * read back as the same number, written without an exponent. */
static void put_float(buf *b, double x) {
    if (isnan(x)) { put(b, "NaN", 3); return; }
    if (isinf(x)) { x < 0 ? put(b, "-inf", 4) : put(b, "inf", 3); return; }
    char e[40];
    int p;
    for (p = 0; p < 17; p++) {
        snprintf(e, sizeof e, "%.*e", p, x);
        if (strtod(e, NULL) == x) break;
    }
    char digits[24];
    size_t n = 0;
    const char *c = e;
    if (*c == '-') { put(b, "-", 1); c++; }
    for (; *c && *c != 'e'; c++)
        if (*c != '.') digits[n++] = *c;
    int point = atoi(c + 1) + 1;
    if (point <= 0) {
        put(b, "0.", 2);
        for (int i = 0; i < -point; i++) put(b, "0", 1);
        put(b, digits, n);
    } else if ((size_t)point >= n) {
        put(b, digits, n);
        for (size_t i = n; i < (size_t)point; i++) put(b, "0", 1);
    } else {
        put(b, digits, (size_t)point);
        put(b, ".", 1);
        put(b, digits + point, n - (size_t)point);
    }
}

static void put_value(buf *b, char kind, int64_t bits);

/* A heap value as the interpreter displays it. */
static void put_obj(buf *b, const obj *o) {
    if (!o) { put(b, "<capability>", 12); return; }
    const writ_desc *d = o->desc;
    if (d->kind == KIND_STRING) {
        put(b, bytes(o), (size_t)blen(o));
    } else if (d->kind == KIND_LIST) {
        put(b, "[", 1);
        for (int64_t i = 0; i < o->slots[0]; i++) {
            if (i) put(b, ", ", 2);
            put_value(b, item_kind(o), o->slots[2 + i]);
        }
        put(b, "]", 1);
    } else {
        put(b, d->name, (size_t)d->name_len);
        if (d->nfields == 0) return;
        if (d->positional) {
            put(b, "(", 1);
            put_value(b, d->kinds[0], o->slots[0]);
            put(b, ")", 1);
            return;
        }
        put(b, " { ", 3);
        const char *name = d->names;
        for (int64_t i = 0; i < d->nfields; i++) {
            if (i) put(b, ", ", 2);
            size_t n = strlen(name);
            put(b, name, n);
            put(b, ": ", 2);
            put_value(b, d->kinds[i], o->slots[i]);
            name += n + 1;
        }
        put(b, " }", 2);
    }
}

static void put_value(buf *b, char kind, int64_t bits) {
    double x;
    switch (kind) {
    case F_INT: put_int(b, bits); break;
    case F_FLOAT: memcpy(&x, &bits, sizeof x); put_float(b, x); break;
    case F_BOOL: bits ? put(b, "true", 4) : put(b, "false", 5); break;
    case F_UNIT: put(b, "Unit", 4); break;
    default: put_obj(b, (const obj *)bits);
    }
}

static obj *finish(buf *b) {
    obj *s = new_string(b->data ? b->data : "", b->len);
    free(b->data);
    return s;
}

/* A value as a string, for interpolation and `to_string`. */
obj *writ_display(int64_t kind, int64_t bits) {
    buf b = {0};
    put_value(&b, (char)kind, bits);
    return finish(&b);
}

/* ------------------------------------------------------------ equality */

static int value_eq(char kind, int64_t a, int64_t b);

int64_t writ_eq(const obj *a, const obj *b) {
    if (a == b) return 1;
    if (!a || !b || a->desc != b->desc) return 0;
    const writ_desc *d = a->desc;
    if (d->kind == KIND_STRING) return writ_str_cmp(a, b) == 0;
    if (d->kind == KIND_LIST) {
        if (a->slots[0] != b->slots[0]) return 0;
        for (int64_t i = 0; i < a->slots[0]; i++)
            if (!value_eq(item_kind(a), a->slots[2 + i], b->slots[2 + i])) return 0;
        return 1;
    }
    for (int64_t i = 0; i < d->nfields; i++)
        if (!value_eq(d->kinds[i], a->slots[i], b->slots[i])) return 0;
    return 1;
}

static int value_eq(char kind, int64_t a, int64_t b) {
    double x, y;
    switch (kind) {
    case F_FLOAT: memcpy(&x, &a, sizeof x); memcpy(&y, &b, sizeof y); return x == y;
    case F_UNIT: return 1;
    case F_HEAP: return (int)writ_eq((const obj *)a, (const obj *)b);
    default: return a == b;
    }
}

/* ------------------------------------------------------------ lists */

obj *writ_list_new(const writ_desc *desc, int64_t cap) {
    obj *l = writ_alloc(desc, 2 + cap);
    l->slots[0] = 0;
    l->slots[1] = cap;
    return l;
}

int64_t writ_list_len(const obj *l) { return l->slots[0]; }

int64_t writ_list_at(const obj *l, int64_t i) {
    int64_t v = l->slots[2 + i];
    if (item_kind(l) == F_HEAP) writ_retain((obj *)v);
    return v;
}

/* A new list with `item` added; the item is retained, not consumed. */
obj *writ_list_push(const obj *l, int64_t item) {
    int64_t n = l->slots[0];
    obj *m = writ_list_new(l->desc, n + 1 > 4 ? n + 1 : 4);
    for (int64_t i = 0; i < n; i++) {
        m->slots[2 + i] = l->slots[2 + i];
        if (item_kind(l) == F_HEAP) writ_retain((obj *)l->slots[2 + i]);
    }
    if (item_kind(l) == F_HEAP) writ_retain((obj *)item);
    m->slots[2 + n] = item;
    m->slots[0] = n + 1;
    return m;
}

/* ------------------------------------------------------------ failures */

static buf msg;

void writ_msg_text(const char *s, int64_t n) { put(&msg, s, (size_t)n); }
void writ_msg_int(int64_t v) { put_int(&msg, v); }
void writ_msg_bool(int64_t v) { v ? put(&msg, "true", 4) : put(&msg, "false", 5); }
void writ_msg_float(double x) { put_float(&msg, x); }
void writ_msg_obj(const obj *o) { put_obj(&msg, o); }

void writ_fail(const char *where, int64_t where_len, int64_t module, int64_t lo, int64_t hi) {
#ifdef WRIT_TESTS
    (void)where; (void)where_len;
    printf("FAIL\t%lld\t%lld\t%lld\n%.*s\n", (long long)module, (long long)lo, (long long)hi,
           (int)msg.len, msg.data ? msg.data : "");
    fflush(stdout);
    exit(1);
#else
    (void)module; (void)lo; (void)hi;
    fflush(stdout);
    fprintf(stderr, "error: %.*s\n  --> %.*s\n", (int)msg.len, msg.data ? msg.data : "",
            (int)where_len, where);
    exit(101);
#endif
}

/* ------------------------------------------------------------ capabilities */

static int g_argc;
static char **g_argv;

static void write_str(FILE *f, const obj *s, int newline) {
    fwrite(bytes(s), 1, (size_t)blen(s), f);
    if (newline) fputc('\n', f);
}

void writ_console_print(const obj *s) { write_str(stdout, s, 1); }
void writ_console_write(const obj *s) { write_str(stdout, s, 0); fflush(stdout); }
void writ_console_error(const obj *s) { fflush(stdout); write_str(stderr, s, 1); }

/* `Some(text)` with the descriptor given, or the static `None`. */
static obj *some_text(const writ_desc *some, obj *none, const char *b, size_t n) {
    if (!b) return none;
    obj *o = writ_alloc(some, 1);
    o->slots[0] = (int64_t)new_string(b, n);
    return o;
}

obj *writ_console_read_line(const writ_desc *some, obj *none) {
    fflush(stdout);
    buf line = {0};
    int c, any = 0;
    while ((c = getchar()) != EOF) {
        any = 1;
        if (c == '\n') break;
        char ch = (char)c;
        put(&line, &ch, 1);
    }
    if (!any) return none;
    if (line.len && line.data[line.len - 1] == '\r') line.len--;
    obj *o = some_text(some, none, line.data ? line.data : "", line.len);
    free(line.data);
    return o;
}

obj *writ_env_args(const writ_desc *list) {
    obj *l = writ_list_new(list, g_argc > 1 ? g_argc - 1 : 0);
    for (int i = 1; i < g_argc; i++) {
        l->slots[2 + i - 1] = (int64_t)new_string(g_argv[i], strlen(g_argv[i]));
        l->slots[0] = i;
    }
    return l;
}

static int visible(const obj *env, const obj *name) {
    if (!env) return 1;
    for (int64_t i = 0; i < env->slots[0]; i++)
        if (writ_str_cmp((const obj *)env->slots[2 + i], name) == 0) return 1;
    return 0;
}

obj *writ_env_get(const obj *env, const obj *name, const writ_desc *some, obj *none) {
    if (!visible(env, name)) return none;
    char *key = malloc((size_t)blen(name) + 1);
    if (!key) out_of_memory();
    memcpy(key, bytes(name), (size_t)blen(name));
    key[blen(name)] = 0;
    const char *value = getenv(key);
    free(key);
    return some_text(some, none, value, value ? strlen(value) : 0);
}

/* The names both visible now and listed: the narrowed environment. */
obj *writ_env_only(const obj *env, const obj *names) {
    obj *l = writ_list_new(names->desc, names->slots[0]);
    for (int64_t i = 0; i < names->slots[0]; i++) {
        obj *name = (obj *)names->slots[2 + i];
        if (!visible(env, name)) continue;
        writ_retain(name);
        l->slots[2 + l->slots[0]++] = (int64_t)name;
    }
    return l;
}

int64_t writ_clock_now(void) {
    struct timespec t;
    clock_gettime(CLOCK_REALTIME, &t);
    return (int64_t)t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static uint64_t rng_state;

int64_t writ_random_int(int64_t low, int64_t high) {
    if (!rng_state) {
        FILE *f = fopen("/dev/urandom", "rb");
        if (!f || fread(&rng_state, sizeof rng_state, 1, f) != 1)
            rng_state = (uint64_t)time(NULL) ^ (uint64_t)clock();
        if (f) fclose(f);
        rng_state |= 1;
    }
    rng_state ^= rng_state << 13;
    rng_state ^= rng_state >> 7;
    rng_state ^= rng_state << 17;
    uint64_t span = (uint64_t)high - (uint64_t)low;
    return (int64_t)((uint64_t)low + rng_state % span);
}

void writ_exit(int64_t code) {
    fflush(stdout);
    exit((int)code);
}

void writ_main_error(int64_t kind, int64_t bits) {
    buf b = {0};
    put_value(&b, (char)kind, bits);
    fflush(stdout);
    fprintf(stderr, "error: %.*s\n", (int)b.len, b.data ? b.data : "");
    exit(1);
}

/* ------------------------------------------------------------ entry */

void writ_entry(int64_t n);

int main(int argc, char **argv) {
    g_argc = argc;
    g_argv = argv;
#ifdef WRIT_TESTS
    if (argc < 2) return 2;
    writ_entry(strtoll(argv[1], NULL, 10));
    if (live != 0) {
        printf("LEAK\t%lld\n", (long long)live);
        return 1;
    }
    printf("PASS\n");
#else
    writ_entry(0);
#endif
    fflush(stdout);
    return 0;
}
