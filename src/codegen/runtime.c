/* Writ runtime for compiled programs: reference-counted heap values, failure
 * messages, capabilities and the entry point. Compiled with -DWRIT_TESTS for
 * `writ test --compiled`, where the program runs the test whose number is
 * argv[1] and reports on stdout. Compiled with -DWRIT_SQLITE (and linked with
 * -lsqlite3) for programs that use the `Sql` capability.
 *
 * Every heap object starts with a count and a descriptor. A negative count
 * marks a static object (literals, unit variants) that is never freed. */

#include <math.h>

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <dirent.h>
#include <arpa/inet.h>
#include <netdb.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <strings.h>
#include <sys/socket.h>
#include <errno.h>
#include <fcntl.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <signal.h>
#ifdef __linux__
#include <sys/prctl.h>
#endif
#include <unistd.h>

enum { KIND_DATA = 0, KIND_LIST = 1, KIND_STRING = 2, KIND_BIG = 3, KIND_FN = 4, KIND_MAP = 5, KIND_SET = 6, KIND_BYTES = 7 };
/* Field kinds, one letter each in writ_desc.kinds. */
enum { F_INT = 'i', F_FLOAT = 'f', F_BOOL = 'b', F_UNIT = 'u', F_HEAP = 'h', F_OPT = 'o' };
/* F_OPT: an Option of a heap value kept off the heap (D197): the payload's pointer for Some, null
 * for None. Functions returning an Option get a null `some` descriptor and `none` for it. */

typedef struct writ_desc {
    int64_t kind;
    int64_t tag;
    const char *name;
    int64_t name_len;
    int64_t nfields;
    const char *kinds;  /* a field kind per field; for a list, the item kind */
    const char *names;  /* field names, each followed by a NUL */
    int64_t positional; /* displayed as Name(value) */
    int64_t type;       /* the program's type number, for interface dispatch */
} writ_desc;

typedef struct obj {
    int64_t rc;
    const writ_desc *desc;
    int64_t slots[];
} obj;

/* An Int word holding a big integer (see "integers"). */
#define IS_BIG(w) ((w) & 1)
#define BIG(w) ((obj *)((w) ^ 1))

/* Strings: slots[0] is the length in bytes, the bytes follow. */
/* Lists: slots[0] is the length, slots[1] the capacity, items follow. */
/* Maps: as lists, with a key and a value per entry; kinds are "kv". */

const writ_desc writ_string_desc = {KIND_STRING, 0, "String", 6, 0, "", "", 0, -1};
/* Bytes are laid out as strings are. */
const writ_desc writ_bytes_desc = {KIND_BYTES, 0, "Bytes", 5, 0, "", "", 0, -1};

int64_t writ_depth = 0;
/* Objects allocated and not yet freed: a passing compiled test must end at 0. */
static int64_t live = 0;

static _Noreturn void out_of_memory(void) {
    fputs("error: out of memory\n", stderr);
    exit(101);
}

/* Freed small objects, kept by usable size (bucket k holds blocks of at least 16k bytes) and
 * reused before asking malloc: most objects are small and short-lived. */
#define POOL_BUCKETS 10
#define POOL_KEEP 4096
static void *pool[POOL_BUCKETS];
static int pool_count[POOL_BUCKETS];

/* A lower bound on the bytes an object occupies, from its own fields (asking malloc is slow):
 * data and closures have at least their fields, strings and bytes their length, lists their
 * capacity. 0 for the rest, which go back to malloc. */
static size_t object_size(const obj *o) {
    const writ_desc *d = o->desc;
    switch (d->kind) {
    case KIND_DATA:
    case KIND_FN: return sizeof(obj) + (size_t)d->nfields * sizeof(int64_t);
    case KIND_STRING:
    case KIND_BYTES: return sizeof(obj) + (size_t)(1 + (o->slots[0] + 7) / 8) * sizeof(int64_t);
    case KIND_LIST: return sizeof(obj) + (size_t)(2 + o->slots[1]) * sizeof(int64_t);
    default: return 0;
    }
}

static void pool_free(obj *p) {
    size_t k = object_size(p) / 16;
    if (k > 0 && k < POOL_BUCKETS && pool_count[k] < POOL_KEEP) {
        *(void **)p = pool[k];
        pool[k] = p;
        pool_count[k]++;
        return;
    }
    free(p);
}

obj *writ_alloc(const writ_desc *desc, int64_t slots) {
    size_t size = sizeof(obj) + (size_t)slots * sizeof(int64_t), k = (size + 15) / 16;
    obj *o;
    if (k < POOL_BUCKETS && pool[k]) {
        o = pool[k];
        pool[k] = *(void **)o;
        pool_count[k]--;
    } else {
        o = malloc(size);
    }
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

/* The object a slot of this kind holds, if any. */
static obj *slot_obj(char kind, int64_t bits) {
    if (kind == F_HEAP || kind == F_OPT) return (obj *)bits;
    if (kind == F_INT && IS_BIG(bits)) return BIG(bits);
    return NULL;
}

static void map_free(obj *m);

void writ_release(obj *o) {
    if (!o || o->rc <= 0 || --o->rc > 0) return;
    const writ_desc *d = o->desc;
    if (d->kind == KIND_DATA || d->kind == KIND_FN) {
        for (int64_t i = 0; i < d->nfields; i++) writ_release(slot_obj(d->kinds[i], o->slots[i]));
    } else if (d->kind == KIND_LIST) {
        for (int64_t i = 0; i < o->slots[0]; i++)
            writ_release(slot_obj(item_kind(o), o->slots[2 + i]));
    } else if (d->kind == KIND_MAP || d->kind == KIND_SET) {
        map_free(o);
    }
    live--;
    pool_free(o);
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

/* How many leading bytes are strict UTF-8, as Rust's `valid_up_to`. */
static size_t utf8_prefix(const unsigned char *s, size_t n) {
    size_t i = 0;
    while (i < n) {
        unsigned c = s[i];
        size_t len = c < 0x80 ? 1 : (c >> 5) == 6 ? 2 : (c >> 4) == 14 ? 3 : (c >> 3) == 30 ? 4 : 0;
        if (!len || i + len > n) return i;
        uint32_t cp = len == 1 ? c : c & (0x7F >> len);
        for (size_t k = 1; k < len; k++) {
            if ((s[i + k] & 0xC0) != 0x80) return i;
            cp = (cp << 6) | (s[i + k] & 0x3F);
        }
        static const uint32_t least[] = {0, 0, 0x80, 0x800, 0x10000};
        if (cp < least[len] || cp > 0x10FFFF || (cp >= 0xD800 && cp <= 0xDFFF)) return i;
        i += len;
    }
    return n;
}

static int valid_utf8(const unsigned char *s, size_t n) { return utf8_prefix(s, n) == n; }

static obj *new_bytes(const char *b, size_t n) {
    obj *s = new_string(b, n);
    s->desc = &writ_bytes_desc;
    return s;
}

obj *writ_bytes_empty(void) { return new_bytes("", 0); }

obj *writ_str_to_bytes(const obj *s) { return new_bytes(bytes(s), (size_t)blen(s)); }

int64_t writ_bytes_len(const obj *b) { return blen(b); }

/* The byte at a checked index (an Int word). */
int64_t writ_bytes_at(const obj *b, int64_t index) {
    return (unsigned char)bytes(b)[index >> 1];
}

/* Bytes from..to, both checked Int words. */
obj *writ_bytes_slice(const obj *b, int64_t from, int64_t to) {
    return new_bytes(bytes(b) + (from >> 1), (size_t)((to >> 1) - (from >> 1)));
}

obj *writ_str_concat(const obj *a, const obj *b);

obj *writ_bytes_concat(const obj *a, const obj *b) {
    obj *r = writ_str_concat(a, b);
    r->desc = &writ_bytes_desc;
    return r;
}

/* `Bytes.of(items)`: the items are Int words already checked in 0..256. */
obj *writ_bytes_of(const obj *list) {
    int64_t n = list->slots[0];
    char *b = malloc((size_t)(n ? n : 1));
    if (!b) out_of_memory();
    for (int64_t i = 0; i < n; i++) b[i] = (char)(list->slots[2 + i] >> 1);
    obj *r = new_bytes(b, (size_t)n);
    free(b);
    return r;
}

obj *writ_list_new(const writ_desc *desc, int64_t cap);

obj *writ_bytes_to_list(const obj *b, const writ_desc *list) {
    obj *l = writ_list_new(list, blen(b));
    for (int64_t i = 0; i < blen(b); i++) l->slots[2 + i] = (int64_t)(unsigned char)bytes(b)[i] << 1;
    l->slots[0] = blen(b);
    return l;
}

/* `Ok(text)`, or `Err(Bytes.NotUtf8 { at })` where the UTF-8 stops. */
obj *writ_bytes_to_text(const obj *b, const writ_desc *ok, const writ_desc *err,
                        const writ_desc *not_utf8) {
    size_t n = (size_t)blen(b), valid = utf8_prefix((const unsigned char *)bytes(b), n);
    if (valid == n) {
        obj *r = writ_alloc(ok, 1);
        r->slots[0] = (int64_t)new_string(bytes(b), n);
        return r;
    }
    obj *why = writ_alloc(not_utf8, 1);
    why->slots[0] = (int64_t)valid << 1;
    obj *r = writ_alloc(err, 1);
    r->slots[0] = (int64_t)why;
    return r;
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

obj *writ_list_new(const writ_desc *desc, int64_t cap);

/* `text.chars()`: each Unicode scalar as a string of its own. */
obj *writ_str_chars(const obj *s, const writ_desc *list) {
    obj *l = writ_list_new(list, writ_str_len(s));
    const char *b = bytes(s);
    int64_t n = blen(s), i = 0;
    while (i < n) {
        int64_t j = i + 1;
        while (j < n && (b[j] & 0xC0) == 0x80) j++;
        l->slots[2 + l->slots[0]++] = (int64_t)new_string(b + i, (size_t)(j - i));
        i = j;
    }
    return l;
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


/* ------------------------------------------------------------ integers */

/* An Int is one word. A small integer n (-2^62 <= n < 2^62) is n << 1, so its
 * low bit is 0; a bigger one is a pointer to a big integer object, plus 1.
 * Values are normalised: a big object never holds a number that fits. */
#define LIMBS(o) ((uint32_t *)&(o)->slots[1])

/* Big integers: slots[0] is the limb count, negative for a negative number;
 * base 2^32 limbs follow, least significant first. */
const writ_desc writ_big_desc = {KIND_BIG, 0, "Int", 3, 0, "", "", 0, -1};

typedef struct num {
    int neg;
    size_t n;
    const uint32_t *d;
    uint32_t small[2];
} num;

static void unpack(int64_t w, num *x) {
    if (IS_BIG(w)) {
        int64_t c = BIG(w)->slots[0];
        x->neg = c < 0;
        x->n = (size_t)(c < 0 ? -c : c);
        x->d = LIMBS(BIG(w));
        return;
    }
    int64_t v = w >> 1;
    uint64_t m = v < 0 ? 0 - (uint64_t)v : (uint64_t)v;
    x->neg = v < 0;
    x->small[0] = (uint32_t)m;
    x->small[1] = (uint32_t)(m >> 32);
    x->n = m == 0 ? 0 : (m >> 32 ? 2 : 1);
    x->d = x->small;
}

/* The word for sign and magnitude `d[0..n]`. */
static int64_t pack(int neg, const uint32_t *d, size_t n) {
    while (n && !d[n - 1]) n--;
    if (n == 0) return 0;
    if (n <= 2) {
        uint64_t m = d[0] | (n == 2 ? (uint64_t)d[1] << 32 : 0);
        uint64_t limit = (uint64_t)1 << 62;
        if (!neg && m < limit) return (int64_t)(m << 1);
        if (neg && m <= limit) return (int64_t)(0 - (m << 1));
    }
    obj *o = writ_alloc(&writ_big_desc, 1 + (int64_t)((n + 1) / 2));
    o->slots[0] = neg ? -(int64_t)n : (int64_t)n;
    o->slots[(n + 1) / 2] = 0;
    memcpy(LIMBS(o), d, n * sizeof(uint32_t));
    return (int64_t)o | 1;
}

static uint32_t *limbs(size_t n) {
    uint32_t *d = calloc(n ? n : 1, sizeof(uint32_t));
    if (!d) out_of_memory();
    return d;
}

static int cmp_mag(const num *x, const num *y) {
    if (x->n != y->n) return x->n < y->n ? -1 : 1;
    for (size_t i = x->n; i-- > 0;)
        if (x->d[i] != y->d[i]) return x->d[i] < y->d[i] ? -1 : 1;
    return 0;
}

/* x + y with y's sign flipped when `minus`. */
static int64_t add_signed(const num *x, const num *y, int minus) {
    int yneg = y->neg != minus;
    size_t n = (x->n > y->n ? x->n : y->n) + 1;
    uint32_t *r = limbs(n);
    int neg;
    if (x->neg == yneg) {
        uint64_t carry = 0;
        for (size_t i = 0; i < n; i++) {
            uint64_t s = carry + (i < x->n ? x->d[i] : 0) + (i < y->n ? y->d[i] : 0);
            r[i] = (uint32_t)s;
            carry = s >> 32;
        }
        neg = x->neg;
    } else {
        const num *a = x, *b = y;
        neg = x->neg;
        if (cmp_mag(x, y) < 0) { a = y; b = x; neg = yneg; }
        int64_t borrow = 0;
        for (size_t i = 0; i < a->n; i++) {
            int64_t d = (int64_t)a->d[i] - (i < b->n ? b->d[i] : 0) - borrow;
            borrow = d < 0;
            r[i] = (uint32_t)(d + (borrow ? (int64_t)1 << 32 : 0));
        }
    }
    int64_t w = pack(neg, r, n);
    free(r);
    return w;
}

int64_t writ_int_add(int64_t a, int64_t b) {
    num x, y;
    unpack(a, &x);
    unpack(b, &y);
    return add_signed(&x, &y, 0);
}

int64_t writ_int_sub(int64_t a, int64_t b) {
    num x, y;
    unpack(a, &x);
    unpack(b, &y);
    return add_signed(&x, &y, 1);
}

int64_t writ_int_neg(int64_t a) {
    num x, zero = {0, 0, NULL, {0, 0}};
    unpack(a, &x);
    return add_signed(&zero, &x, 1);
}

int64_t writ_int_mul(int64_t a, int64_t b) {
    num x, y;
    unpack(a, &x);
    unpack(b, &y);
    size_t n = x.n + y.n;
    uint32_t *r = limbs(n);
    for (size_t i = 0; i < x.n; i++) {
        uint64_t carry = 0;
        for (size_t j = 0; j < y.n; j++) {
            uint64_t t = (uint64_t)x.d[i] * y.d[j] + r[i + j] + carry;
            r[i + j] = (uint32_t)t;
            carry = t >> 32;
        }
        r[i + y.n] = (uint32_t)carry;
    }
    int64_t w = pack(x.neg != y.neg, r, n);
    free(r);
    return w;
}

/* Magnitude division, u = q * v + r, with v->n >= 1 and v's top limb set:
 * Knuth's algorithm D, as in Hacker's Delight (divmnu). */
static void divrem_mag(const num *u, const num *v, uint32_t *q, uint32_t *r) {
    size_t m = u->n, n = v->n;
    if (n == 1) {
        uint64_t rem = 0;
        for (size_t i = m; i-- > 0;) {
            uint64_t cur = (rem << 32) | u->d[i];
            q[i] = (uint32_t)(cur / v->d[0]);
            rem = cur % v->d[0];
        }
        r[0] = (uint32_t)rem;
        return;
    }
    const uint64_t b = (uint64_t)1 << 32;
    int s = __builtin_clz(v->d[n - 1]);
    uint32_t *vn = limbs(n), *un = limbs(m + 1);
    for (size_t i = n - 1; i > 0; i--)
        vn[i] = (v->d[i] << s) | (uint32_t)((uint64_t)v->d[i - 1] >> (32 - s));
    vn[0] = v->d[0] << s;
    un[m] = (uint32_t)((uint64_t)u->d[m - 1] >> (32 - s));
    for (size_t i = m - 1; i > 0; i--)
        un[i] = (u->d[i] << s) | (uint32_t)((uint64_t)u->d[i - 1] >> (32 - s));
    un[0] = u->d[0] << s;
    for (size_t j = m - n + 1; j-- > 0;) {
        uint64_t top = ((uint64_t)un[j + n] << 32) | un[j + n - 1];
        uint64_t qhat = top / vn[n - 1], rhat = top % vn[n - 1];
        while (qhat >= b || qhat * vn[n - 2] > ((rhat << 32) | un[j + n - 2])) {
            qhat--;
            rhat += vn[n - 1];
            if (rhat >= b) break;
        }
        int64_t k = 0, t;
        for (size_t i = 0; i < n; i++) {
            uint64_t p = qhat * vn[i];
            t = (int64_t)un[i + j] - k - (int64_t)(p & 0xFFFFFFFF);
            un[i + j] = (uint32_t)t;
            k = (int64_t)(p >> 32) - (t >> 32);
        }
        t = (int64_t)un[j + n] - k;
        un[j + n] = (uint32_t)t;
        q[j] = (uint32_t)qhat;
        if (t < 0) {
            q[j]--;
            uint64_t c = 0;
            for (size_t i = 0; i < n; i++) {
                uint64_t sum = (uint64_t)un[i + j] + vn[i] + c;
                un[i + j] = (uint32_t)sum;
                c = sum >> 32;
            }
            un[j + n] += (uint32_t)c;
        }
    }
    for (size_t i = 0; i < n - 1; i++)
        r[i] = (un[i] >> s) | (uint32_t)((uint64_t)un[i + 1] << (32 - s));
    r[n - 1] = un[n - 1] >> s;
    free(vn);
    free(un);
}

/* Truncating division (`rem` 0) or remainder (`rem` 1), as Rust's `/` and
 * `%`; the divisor is not zero. */
static int64_t divide(int64_t a, int64_t b, int rem) {
    num x, y;
    unpack(a, &x);
    unpack(b, &y);
    if (cmp_mag(&x, &y) < 0) {
        if (!rem) return 0;
        writ_retain(IS_BIG(a) ? BIG(a) : NULL);
        return a;
    }
    uint32_t *q = limbs(x.n), *r = limbs(y.n);
    divrem_mag(&x, &y, q, r);
    int64_t w = rem ? pack(x.neg, r, y.n) : pack(x.neg != y.neg, q, x.n);
    free(q);
    free(r);
    return w;
}

int64_t writ_int_div(int64_t a, int64_t b) { return divide(a, b, 0); }
int64_t writ_int_rem(int64_t a, int64_t b) { return divide(a, b, 1); }

int64_t writ_int_cmp(int64_t a, int64_t b) {
    num x, y;
    unpack(a, &x);
    unpack(b, &y);
    if (x.neg != y.neg) return x.neg ? -1 : 1;
    int c = cmp_mag(&x, &y);
    return x.neg ? -c : c;
}

void writ_int_retain(int64_t w) {
    if (IS_BIG(w)) writ_retain(BIG(w));
}

void writ_int_release(int64_t w) {
    if (IS_BIG(w)) writ_release(BIG(w));
}

/* The value as an i128 when its magnitude fits in 127 bits. */
static int small_enough(int64_t w, __int128 *out) {
    num x;
    unpack(w, &x);
    if (x.n > 4 || (x.n == 4 && x.d[3] >> 31)) return 0;
    unsigned __int128 m = 0;
    for (int i = (int)x.n - 1; i >= 0; i--) m = (m << 32) | x.d[i];
    *out = x.neg ? -(__int128)m : (__int128)m;
    return 1;
}

static void put_int(buf *b, int64_t w) {
    if (!IS_BIG(w)) {
        char s[32];
        int n = snprintf(s, sizeof s, "%lld", (long long)(w >> 1));
        put(b, s, (size_t)n);
        return;
    }
    num x;
    unpack(w, &x);
    uint32_t *d = limbs(x.n);
    memcpy(d, x.d, x.n * sizeof(uint32_t));
    size_t n = x.n, k = 0;
    uint32_t *chunks = limbs(x.n * 2 + 1);
    while (n) {
        uint64_t rem = 0;
        for (size_t i = n; i-- > 0;) {
            uint64_t cur = (rem << 32) | d[i];
            d[i] = (uint32_t)(cur / 1000000000);
            rem = cur % 1000000000;
        }
        chunks[k++] = (uint32_t)rem;
        while (n && !d[n - 1]) n--;
    }
    char s[16];
    if (x.neg) put(b, "-", 1);
    put(b, s, (size_t)snprintf(s, sizeof s, "%u", chunks[k - 1]));
    while (--k > 0) put(b, s, (size_t)snprintf(s, sizeof s, "%09u", chunks[k - 1]));
    free(d);
    free(chunks);
}

/* An optionally negative decimal number, or -1 (an odd word that is not a
 * valid pointer) when the text is not one. */
static int64_t parse_int(const char *s, size_t len) {
    size_t i = 0;
    int neg = 0;
    if (i < len && s[i] == '-') { neg = 1; i++; }
    if (i == len) return -1;
    uint32_t *d = limbs(len), n = 0;
    for (; i < len; i++) {
        if (s[i] < '0' || s[i] > '9') { free(d); return -1; }
        uint64_t carry = (uint64_t)(s[i] - '0');
        for (uint32_t j = 0; j < n; j++) {
            uint64_t t = (uint64_t)d[j] * 10 + carry;
            d[j] = (uint32_t)t;
            carry = t >> 32;
        }
        if (carry) d[n++] = (uint32_t)carry;
    }
    int64_t w = pack(neg, d, n);
    free(d);
    return w;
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
    } else if (d->kind == KIND_BYTES) {
        put(b, "Bytes(", 6);
        for (int64_t i = 0; i < blen(o); i++) {
            char hex[4];
            snprintf(hex, sizeof hex, i ? " %02x" : "%02x", (unsigned char)bytes(o)[i]);
            put(b, hex, strlen(hex));
        }
        put(b, ")", 1);
    } else if (d->kind == KIND_BIG) {
        put_int(b, (int64_t)o | 1);
    } else if (d->kind == KIND_FN) {
        put(b, "<function>", 10);
    } else if (d->kind == KIND_MAP || d->kind == KIND_SET) {
        int map = d->kind == KIND_MAP;
        put(b, map ? "Map(" : "Set(", 4);
        put_int(b, o->slots[4] << 1);
        put(b, map ? " entries)" : " items)", map ? 9 : 7);
    } else if (d->kind == KIND_LIST) {
        put(b, "[", 1);
        for (int64_t i = 0; i < o->slots[0]; i++) {
            if (i) put(b, ", ", 2);
            put_value(b, item_kind(o), o->slots[2 + i]);
        }
        put(b, "]", 1);
    } else if (d->positional && d->name_len == 0) {
        put_value(b, d->kinds[0], o->slots[0]); /* a boxed primitive shows as itself */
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
    case F_OPT:
        if (!bits) {
            put(b, "None", 4);
        } else {
            put(b, "Some(", 5);
            put_obj(b, (const obj *)bits);
            put(b, ")", 1);
        }
        break;
    default: put_obj(b, (const obj *)bits);
    }
}

/* `Some(payload)` as the caller's option type wants it: boxed with `some`, or the payload itself
 * when `some` is null (a nullable option, D197). The payload's reference moves in. */
static obj *some_of(const writ_desc *some, int64_t payload) {
    if (!some) return (obj *)payload;
    obj *o = writ_alloc(some, 1);
    o->slots[0] = payload;
    return o;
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

static int space(char c) { return c == ' ' || (c >= '\t' && c <= '\r'); }

/* `text.to_float()`: the grammar `String.to_float` accepts, then strtod,
 * which rounds correctly as Rust's parser does. */
obj *writ_str_to_float(const obj *s, const writ_desc *ok, const writ_desc *err) {
    const char *b = bytes(s);
    size_t lo = 0, hi = (size_t)blen(s), i;
    while (lo < hi && space(b[lo])) lo++;
    while (hi > lo && space(b[hi - 1])) hi--;
    i = lo + (lo < hi && (b[lo] == '-' || b[lo] == '+'));
    size_t whole = 0, frac = 0, exp = 1;
    while (i < hi && b[i] >= '0' && b[i] <= '9') i++, whole++;
    if (i < hi && b[i] == '.') {
        i++;
        while (i < hi && b[i] >= '0' && b[i] <= '9') i++, frac++;
    }
    if (i < hi && (b[i] == 'e' || b[i] == 'E')) {
        i++;
        if (i < hi && (b[i] == '-' || b[i] == '+')) i++;
        exp = 0;
        while (i < hi && b[i] >= '0' && b[i] <= '9') i++, exp++;
    }
    if (whole + frac > 0 && exp > 0 && i == hi) {
        char *text = malloc(hi - lo + 1);
        if (!text) out_of_memory();
        memcpy(text, b + lo, hi - lo);
        text[hi - lo] = 0;
        double x = strtod(text, NULL);
        free(text);
        obj *r = writ_alloc(ok, 1);
        memcpy(&r->slots[0], &x, sizeof x);
        return r;
    }
    buf m = {0};
    put(&m, "not a number: ", 14);
    put(&m, b, (size_t)blen(s));
    obj *r = writ_alloc(err, 1);
    r->slots[0] = (int64_t)finish(&m);
    return r;
}

/* `std.bits` on 64-bit words (refined to 0..2^64, so they fit in 127 bits). */
int64_t writ_bits(int64_t op, int64_t aw, int64_t bw) {
    __int128 a128 = 0, b128 = 0;
    small_enough(aw, &a128);
    small_enough(bw, &b128);
    uint64_t a = (uint64_t)a128, b = (uint64_t)b128, r;
    unsigned by = (unsigned)(b % 64);
    switch (op) {
    case 0: r = a & b; break;
    case 1: r = a | b; break;
    case 2: r = a ^ b; break;
    case 3: r = ~a; break;
    case 4: r = b >= 64 ? 0 : a << by; break;
    case 5: r = b >= 64 ? 0 : a >> by; break;
    case 6: r = by ? (a << by) | (a >> (64 - by)) : a; break;
    case 7: r = by ? (a >> by) | (a << (64 - by)) : a; break;
    default: r = (uint64_t)__builtin_popcountll(a);
    }
    uint32_t d[2] = {(uint32_t)r, (uint32_t)(r >> 32)};
    return pack(0, d, 2);
}

/* `x.to_bits()` (op 0) and `x.to_bits32()` (op 2) as an Int word. */
int64_t writ_float_to_bits(double x, int64_t op) {
    uint64_t r;
    if (op == 0) {
        memcpy(&r, &x, sizeof r);
    } else {
        float f = (float)x;
        uint32_t s;
        memcpy(&s, &f, sizeof s);
        r = s;
    }
    uint32_t d[2] = {(uint32_t)r, (uint32_t)(r >> 32)};
    return pack(0, d, 2);
}

/* `Float.from_bits(w)` (op 1) and `Float.from_bits32(w)` (op 3). */
double writ_float_from_bits(int64_t w, int64_t op) {
    __int128 v = 0;
    small_enough(w, &v);
    uint64_t r = (uint64_t)v;
    if (op == 1) {
        double x;
        memcpy(&x, &r, sizeof x);
        return x;
    }
    uint32_t s = (uint32_t)r;
    float f;
    memcpy(&f, &s, sizeof f);
    return (double)f;
}

/* `x.to_int()`: the whole part as an exact Int word, toward zero. */
obj *writ_float_to_int(double x, const writ_desc *ok, const writ_desc *err) {
    if (!isfinite(x)) {
        buf m = {0};
        put(&m, "not a finite number: ", 21);
        put_float(&m, x);
        obj *r = writ_alloc(err, 1);
        r->slots[0] = (int64_t)finish(&m);
        return r;
    }
    double t = trunc(x);
    int neg = t < 0;
    t = fabs(t);
    int e;
    double f = frexp(t, &e);
    /* t = m * 2^(e - 53) with m a 53-bit integer. */
    uint64_t m = (uint64_t)ldexp(f, 53);
    int shift = e - 53;
    uint32_t d[40] = {0};
    size_t n;
    if (shift <= 0) {
        uint64_t v = shift <= -64 ? 0 : m >> -shift;
        d[0] = (uint32_t)v, d[1] = (uint32_t)(v >> 32), n = 2;
    } else {
        int w = shift / 32, b = shift % 32;
        unsigned __int128 v = (unsigned __int128)m << b;
        d[w] = (uint32_t)v, d[w + 1] = (uint32_t)(v >> 32), d[w + 2] = (uint32_t)(v >> 64);
        n = (size_t)w + 3;
    }
    obj *r = writ_alloc(ok, 1);
    r->slots[0] = pack(neg, d, n);
    return r;
}

/* ------------------------------------------------------------ text primitives
 * Native versions of the prelude's `String` methods. Positions count Unicode scalars, as in Writ; a
 * valid UTF-8 needle can only match at a scalar boundary, so searching bytes is enough. */

static int64_t small_word(int64_t w) { return w >> 1; }

/* The byte offset of scalar `k` (clamped to the end). */
static int64_t scalar_byte(const obj *s, int64_t k) {
    const char *b = bytes(s);
    int64_t n = blen(s), i = 0;
    for (; i < n && k > 0; i++)
        if (i + 1 >= n || (b[i + 1] & 0xC0) != 0x80) k--;
    return i;
}

static int64_t scalars_before(const obj *s, int64_t byte) {
    int64_t count = 0;
    for (int64_t i = 0; i < byte; i++)
        if ((bytes(s)[i] & 0xC0) != 0x80) count++;
    return count;
}

/* The byte offset of the first occurrence of `p` in `s` at or after `from`, or -1. */
static int64_t find_bytes(const obj *s, const obj *p, int64_t from) {
    int64_t n = blen(s), m = blen(p);
    if (m == 0) return from <= n ? from : -1;
    const char *b = bytes(s), *q = bytes(p);
    for (int64_t i = from; i + m <= n; i++) {
        const char *hit = memchr(b + i, q[0], (size_t)(n - m - i + 1));
        if (!hit) return -1;
        i = hit - b;
        if (memcmp(hit, q, (size_t)m) == 0) return i;
    }
    return -1;
}

int64_t writ_str_position(const obj *s, const obj *p) {
    int64_t at = find_bytes(s, p, 0);
    return (at < 0 ? -1 : scalars_before(s, at)) * 2;
}

int64_t writ_bytes_position(const obj *s, const obj *p) { return find_bytes(s, p, 0) * 2; }

/* `parts.join(separator)` for a `List<String>`, in one allocation. */
obj *writ_list_join(const obj *list, const obj *sep) {
    int64_t n = list->slots[0], total = n > 1 ? (n - 1) * blen(sep) : 0;
    for (int64_t i = 0; i < n; i++) total += blen((const obj *)list->slots[2 + i]);
    obj *s = writ_alloc(&writ_string_desc, 1 + (total + 7) / 8);
    s->slots[0] = total;
    char *out = (char *)&s->slots[1];
    for (int64_t i = 0; i < n; i++) {
        if (i) memcpy(out, bytes(sep), (size_t)blen(sep)), out += blen(sep);
        const obj *part = (const obj *)list->slots[2 + i];
        memcpy(out, bytes(part), (size_t)blen(part));
        out += blen(part);
    }
    return s;
}

/* `text` in JSON quotes, with ", \ and control characters escaped. */
static void json_quote_into(buf *out, const obj *s) {
    static const char hex[] = "0123456789abcdef";
    put(out, "\"", 1);
    const char *b = bytes(s);
    int64_t n = blen(s), from = 0;
    for (int64_t i = 0; i < n; i++) {
        unsigned char c = (unsigned char)b[i];
        if (c >= 32 && c != '"' && c != '\\') continue;
        put(out, b + from, (size_t)(i - from));
        from = i + 1;
        char esc[6] = {'\\', (char)c, 0, 0, 0, 0};
        size_t len = 2;
        if (c == '\n') esc[1] = 'n';
        else if (c == '\r') esc[1] = 'r';
        else if (c == '\t') esc[1] = 't';
        else if (c < 32) esc[1] = 'u', esc[2] = '0', esc[3] = '0', esc[4] = hex[c >> 4], esc[5] = hex[c & 15], len = 6;
        put(out, esc, len);
    }
    put(out, b + from, (size_t)(n - from));
    put(out, "\"", 1);
}

obj *writ_json_quote(const obj *s) {
    buf out = {0};
    json_quote_into(&out, s);
    return finish(&out);
}

int64_t writ_str_starts_with(const obj *s, const obj *p) {
    return blen(p) <= blen(s) && memcmp(bytes(s), bytes(p), (size_t)blen(p)) == 0;
}

int64_t writ_str_ends_with(const obj *s, const obj *p) {
    return blen(p) <= blen(s) && memcmp(bytes(s) + blen(s) - blen(p), bytes(p), (size_t)blen(p)) == 0;
}

/* `s` itself, one more reference: strings are immutable, so an unchanged result need not be a copy. */
static obj *same(const obj *s) {
    writ_retain((obj *)s);
    return (obj *)s;
}

obj *writ_str_slice(const obj *s, int64_t from_word, int64_t to_word) {
    int64_t from = scalar_byte(s, small_word(from_word));
    int64_t to = scalar_byte(s, small_word(to_word));
    if (from == 0 && to == blen(s)) return same(s);
    return new_string(bytes(s) + from, (size_t)(to - from));
}

static obj *push_text(obj *l, const char *b, int64_t n);
static obj *list_append(obj *l, int64_t item);

obj *writ_str_split(const obj *s, const obj *sep, const writ_desc *list) {
    obj *l = writ_list_new(list, 4);
    int64_t start = 0, at;
    while ((at = find_bytes(s, sep, start)) >= 0) {
        l = push_text(l, bytes(s) + start, at - start);
        start = at + blen(sep);
    }
    return push_text(l, bytes(s) + start, blen(s) - start);
}

obj *writ_str_lines(const obj *s, const writ_desc *list) {
    obj *l = writ_list_new(list, 4);
    const char *b = bytes(s);
    int64_t n = blen(s), start = 0;
    for (int64_t i = 0; i < n; i++) {
        if (b[i] != '\n') continue;
        int64_t stop = i > start && b[i - 1] == '\r' ? i - 1 : i;
        l = push_text(l, b + start, stop - start);
        start = i + 1;
    }
    return start < n ? push_text(l, b + start, n - start) : l;
}

/* The scalar starting at byte `i`, and its length in `len`. */
static uint32_t scalar_at(const unsigned char *b, int64_t i, int *len) {
    uint32_t c = b[i];
    *len = c < 0x80 ? 1 : c < 0xE0 ? 2 : c < 0xF0 ? 3 : 4;
    if (*len > 1) c &= 0x7F >> *len;
    for (int k = 1; k < *len; k++) c = (c << 6) | (b[i + k] & 0x3F);
    return c;
}

/* Unicode White_Space, as the prelude defines it. */
static int white(uint32_t c) {
    return (c >= 9 && c <= 13) || c == 32 || c == 133 || c == 160 || c == 5760 || (c >= 8192 && c <= 8202) ||
           c == 8232 || c == 8233 || c == 8239 || c == 8287 || c == 12288;
}

static obj *trimmed(const obj *s, int front, int back) {
    const unsigned char *b = (const unsigned char *)bytes(s);
    int64_t from = 0, to = blen(s);
    int len;
    while (front && from < to && white(scalar_at(b, from, &len))) from += len;
    while (back && to > from) {
        int64_t at = to - 1;
        while (at > from && (b[at] & 0xC0) == 0x80) at--;
        if (!white(scalar_at(b, at, &len))) break;
        to = at;
    }
    if (from == 0 && to == blen(s)) return same(s);
    return new_string((const char *)b + from, (size_t)(to - from));
}

obj *writ_str_trim(const obj *s) { return trimmed(s, 1, 1); }

/* The bytes from..to of b without White_Space at either end, as a new string. */
static obj *trimmed_range(const unsigned char *b, int64_t from, int64_t to) {
    int len;
    while (from < to && white(scalar_at(b, from, &len))) from += len;
    while (to > from) {
        int64_t at = to - 1;
        while (at > from && (b[at] & 0xC0) == 0x80) at--;
        if (!white(scalar_at(b, at, &len))) break;
        to = at;
    }
    return new_string((const char *)b + from, (size_t)(to - from));
}

/* `Http.head_parts(head)`: what Http.parse_request reads from a request head, in one pass:
 * [method, target, version, name, value, ...] with names and values trimmed; [] when the request
 * line is not three parts ending in HTTP/1.x, [line] for the first header line without a colon.
 * Lines end with CR LF, as `head.split("\r\n")` would cut them. */
obj *writ_http_head(const obj *head, const writ_desc *list) {
    const unsigned char *b = (const unsigned char *)bytes(head);
    int64_t n = blen(head), line_end = n;
    for (int64_t i = 0; i + 1 < n; i++)
        if (b[i] == '\r' && b[i + 1] == '\n') { line_end = i; break; }
    int64_t sp1 = -1, sp2 = -1, spaces = 0;
    for (int64_t i = 0; i < line_end; i++)
        if (b[i] == ' ') {
            spaces++;
            if (sp1 < 0) sp1 = i;
            else if (sp2 < 0) sp2 = i;
        }
    obj *out = writ_list_new(list, 8);
    if (spaces != 2 || line_end - (sp2 + 1) < 7 || memcmp(b + sp2 + 1, "HTTP/1.", 7) != 0) return out;
    out = push_text(out, (const char *)b, sp1);
    out = push_text(out, (const char *)b + sp1 + 1, sp2 - sp1 - 1);
    out = push_text(out, (const char *)b + sp2 + 1, line_end - sp2 - 1);
    int64_t at = line_end + 2;
    while (line_end < n) {
        int64_t end = n;
        for (int64_t i = at; i + 1 < n; i++)
            if (b[i] == '\r' && b[i + 1] == '\n') { end = i; break; }
        int64_t colon = -1;
        for (int64_t i = at; i < end; i++)
            if (b[i] == ':') { colon = i; break; }
        if (colon < 0) {
            writ_release(out);
            obj *bad = writ_list_new(list, 1);
            return push_text(bad, (const char *)b + at, end - at);
        }
        out = list_append(out, (int64_t)trimmed_range(b, at, colon));
        out = list_append(out, (int64_t)trimmed_range(b, colon + 1, end));
        line_end = end;
        at = end + 2;
    }
    return out;
}
obj *writ_str_trim_start(const obj *s) { return trimmed(s, 1, 0); }
obj *writ_str_trim_end(const obj *s) { return trimmed(s, 0, 1); }

obj *writ_str_replace(const obj *s, const obj *old, const obj *new) {
    if (find_bytes(s, old, 0) < 0) return same(s);
    buf out = {0};
    int64_t start = 0, at;
    while ((at = find_bytes(s, old, start)) >= 0) {
        put(&out, bytes(s) + start, (size_t)(at - start));
        put(&out, bytes(new), (size_t)blen(new));
        start = at + blen(old);
    }
    put(&out, bytes(s) + start, (size_t)(blen(s) - start));
    return finish(&out);
}

/* The prelude's simple case mappings: Latin-1, Greek (with tonos) and Cyrillic. */
static uint32_t upper(uint32_t c) {
    if ((c >= 97 && c <= 122) || (c >= 224 && c <= 254 && c != 247) || (c >= 945 && c <= 969 && c != 962) ||
        (c >= 1072 && c <= 1103))
        return c - 32;
    if (c == 962) return 931;
    if (c == 940) return 902;
    if (c >= 941 && c <= 943) return c - 37;
    if (c == 972) return 908;
    if (c == 973 || c == 974) return c - 63;
    if (c >= 1104 && c <= 1119) return c - 80;
    return c;
}

static uint32_t lower(uint32_t c) {
    if ((c >= 65 && c <= 90) || (c >= 192 && c <= 222 && c != 215) || (c >= 913 && c <= 937 && c != 930) ||
        (c >= 1040 && c <= 1071))
        return c + 32;
    if (c == 902) return 940;
    if (c >= 904 && c <= 906) return c + 37;
    if (c == 908) return 972;
    if (c == 910 || c == 911) return c + 63;
    if (c >= 1024 && c <= 1039) return c + 80;
    return c;
}

static void put_scalar(buf *b, uint32_t c) {
    unsigned char u[4];
    int len;
    if (c < 0x80) u[0] = (unsigned char)c, len = 1;
    else if (c < 0x800) u[0] = (unsigned char)(0xC0 | c >> 6), u[1] = (unsigned char)(0x80 | (c & 0x3F)), len = 2;
    else if (c < 0x10000)
        u[0] = (unsigned char)(0xE0 | c >> 12), u[1] = (unsigned char)(0x80 | ((c >> 6) & 0x3F)),
        u[2] = (unsigned char)(0x80 | (c & 0x3F)), len = 3;
    else
        u[0] = (unsigned char)(0xF0 | c >> 18), u[1] = (unsigned char)(0x80 | ((c >> 12) & 0x3F)),
        u[2] = (unsigned char)(0x80 | ((c >> 6) & 0x3F)), u[3] = (unsigned char)(0x80 | (c & 0x3F)), len = 4;
    put(b, (const char *)u, (size_t)len);
}

static obj *mapped(const obj *s, uint32_t (*f)(uint32_t)) {
    const unsigned char *b = (const unsigned char *)bytes(s);
    buf out = {0};
    int len;
    int64_t i = 0;
    while (i < blen(s)) {
        uint32_t c = scalar_at(b, i, &len);
        if (f(c) != c) break;
        i += len;
    }
    if (i == blen(s)) return same(s);
    for (int64_t i = 0; i < blen(s); i += len) put_scalar(&out, f(scalar_at(b, i, &len)));
    return finish(&out);
}

obj *writ_str_to_upper(const obj *s) { return mapped(s, upper); }

int64_t writ_str_eq_ignore_case(const obj *a, const obj *b) {
    const unsigned char *x = (const unsigned char *)bytes(a), *y = (const unsigned char *)bytes(b);
    int64_t i = 0, j = 0;
    int la, lb;
    while (i < blen(a) && j < blen(b)) {
        if (lower(scalar_at(x, i, &la)) != lower(scalar_at(y, j, &lb))) return 0;
        i += la, j += lb;
    }
    return i == blen(a) && j == blen(b);
}
obj *writ_str_to_lower(const obj *s) { return mapped(s, lower); }

static void put_int(buf *b, int64_t w);
static void put_float(buf *b, double x);

static int variant_is(const obj *o, const char *name) {
    size_t n = strlen(name);
    return (size_t)o->desc->name_len == n && memcmp(o->desc->name, name, n) == 0;
}

/* A std.data::Data document as `Json.emit` writes it compactly; 0 when it holds a time or bytes,
 * which only the Writ writer handles. */
static int json_put(buf *b, const obj *d) {
    if (!d || d->desc->kind != KIND_DATA) return 0;
    if (variant_is(d, "Null")) {
        put(b, "null", 4);
    } else if (variant_is(d, "Bool")) {
        d->slots[0] ? put(b, "true", 4) : put(b, "false", 5);
    } else if (variant_is(d, "Int")) {
        put_int(b, d->slots[0]);
    } else if (variant_is(d, "Float")) {
        double x;
        memcpy(&x, &d->slots[0], sizeof x);
        buf t = {0};
        put_float(&t, x);
        if (isnan(x) || isinf(x)) {
            put(b, "null", 4);
        } else {
            put(b, t.data, t.len);
            if (!memchr(t.data, '.', t.len)) put(b, ".0", 2);
        }
        free(t.data);
    } else if (variant_is(d, "Text")) {
        json_quote_into(b, (const obj *)d->slots[0]);
    } else if (variant_is(d, "List")) {
        const obj *items = (const obj *)d->slots[0];
        put(b, "[", 1);
        for (int64_t i = 0; i < items->slots[0]; i++) {
            if (i) put(b, ",", 1);
            if (!json_put(b, (const obj *)items->slots[2 + i])) return 0;
        }
        put(b, "]", 1);
    } else if (variant_is(d, "Table")) {
        const obj *entries = (const obj *)d->slots[0];
        put(b, "{", 1);
        for (int64_t i = 0; i < entries->slots[0]; i++) {
            const obj *e = (const obj *)entries->slots[2 + i];
            if (i) put(b, ",", 1);
            json_quote_into(b, (const obj *)e->slots[0]);
            put(b, ":", 1);
            if (!json_put(b, (const obj *)e->slots[1])) return 0;
        }
        put(b, "}", 1);
    } else {
        return 0;
    }
    return 1;
}

obj *writ_json_compact(const obj *d) {
    buf b = {0};
    if (!json_put(&b, d)) {
        free(b.data);
        return new_string("", 0);
    }
    return finish(&b);
}

/* `text.codes()`: the scalar values, as Int words. */
obj *writ_str_codes(const obj *s, const writ_desc *list) {
    obj *l = writ_list_new(list, writ_str_len(s));
    const unsigned char *b = (const unsigned char *)bytes(s);
    int64_t n = blen(s), i = 0;
    while (i < n) {
        uint32_t c = b[i];
        int len = c < 0x80 ? 1 : c < 0xE0 ? 2 : c < 0xF0 ? 3 : 4;
        if (len > 1) c &= 0x7F >> len;
        for (int k = 1; k < len; k++) c = (c << 6) | (b[i + k] & 0x3F);
        l->slots[2 + l->slots[0]++] = (int64_t)c << 1;
        i += len;
    }
    return l;
}

/* `String.from_codes(codes)`: `Some(text)`, or `None` when a code is not a
 * Unicode scalar value. */
obj *writ_str_from_codes(const obj *list, const writ_desc *some, obj *none) {
    buf b = {0};
    for (int64_t i = 0; i < list->slots[0]; i++) {
        int64_t w = list->slots[2 + i];
        int64_t c = IS_BIG(w) ? -1 : w >> 1;
        if (c < 0 || c > 0x10FFFF || (c >= 0xD800 && c <= 0xDFFF)) {
            free(b.data);
            return none;
        }
        put_scalar(&b, (uint32_t)c);
    }
    return some_of(some, (int64_t)finish(&b));
}

/* `text.to_int()`: `Ok(n)` or `Err("not an integer: <text>")`, built with
 * the descriptors of the result type's two variants. */
obj *writ_str_to_int(const obj *s, const writ_desc *ok, const writ_desc *err) {
    const char *b = bytes(s);
    size_t lo = 0, hi = (size_t)blen(s);
    while (lo < hi && space(b[lo])) lo++;
    while (hi > lo && space(b[hi - 1])) hi--;
    int64_t w = parse_int(b + lo, hi - lo);
    if (w != -1) {
        obj *r = writ_alloc(ok, 1);
        r->slots[0] = w;
        return r;
    }
    buf m = {0};
    put(&m, "not an integer: ", 16);
    put(&m, b, (size_t)blen(s));
    obj *r = writ_alloc(err, 1);
    r->slots[0] = (int64_t)finish(&m);
    return r;
}

/* ------------------------------------------------------------ equality */

static int value_eq(char kind, int64_t a, int64_t b);
static int map_eq(const obj *a, const obj *b);

int64_t writ_eq(const obj *a, const obj *b) {
    if (a == b) return 1;
    if (!a || !b || a->desc != b->desc) return 0;
    const writ_desc *d = a->desc;
    if (d->kind == KIND_STRING || d->kind == KIND_BYTES) return writ_str_cmp(a, b) == 0;
    if (d->kind == KIND_BIG) return writ_int_cmp((int64_t)a | 1, (int64_t)b | 1) == 0;
    if (d->kind == KIND_FN) return 0; /* closures are equal only to themselves */
    if (d->kind == KIND_MAP || d->kind == KIND_SET) return map_eq(a, b);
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
    case F_INT: return IS_BIG(a) && IS_BIG(b) ? writ_int_cmp(a, b) == 0 : a == b;
    case F_HEAP:
    case F_OPT: return (int)writ_eq((const obj *)a, (const obj *)b);
    default: return a == b;
    }
}

/* ------------------------------------------------------------ order */

/* The order `compare` gives, as the interpreter's: numbers by value, floats
 * by IEEE totalOrder, text by bytes, lists item by item, data by variant and
 * then field by field. */
static int value_cmp(char kind, int64_t a, int64_t b);

static int obj_cmp(const obj *a, const obj *b) {
    const writ_desc *d = a->desc;
    if (d->kind == KIND_STRING || d->kind == KIND_BYTES) return (int)writ_str_cmp(a, b);
    if (d->kind == KIND_LIST) {
        int64_t n = a->slots[0] < b->slots[0] ? a->slots[0] : b->slots[0];
        for (int64_t i = 0; i < n; i++) {
            int c = value_cmp(item_kind(a), a->slots[2 + i], b->slots[2 + i]);
            if (c) return c;
        }
        return (a->slots[0] > b->slots[0]) - (a->slots[0] < b->slots[0]);
    }
    if (d->kind == KIND_DATA) {
        if (d->tag != b->desc->tag) return d->tag < b->desc->tag ? -1 : 1;
        for (int64_t i = 0; i < d->nfields; i++) {
            int c = value_cmp(d->kinds[i], a->slots[i], b->slots[i]);
            if (c) return c;
        }
    }
    return 0;
}

static int value_cmp(char kind, int64_t a, int64_t b) {
    switch (kind) {
    case F_INT:
        if (!IS_BIG(a) && !IS_BIG(b)) return (a > b) - (a < b);
        return (int)writ_int_cmp(a, b);
    case F_FLOAT:
        /* As Rust's f64::total_cmp. */
        a ^= (int64_t)((uint64_t)(a >> 63) >> 1);
        b ^= (int64_t)((uint64_t)(b >> 63) >> 1);
        return (a > b) - (a < b);
    case F_BOOL: return (a > b) - (a < b);
    case F_HEAP: return obj_cmp((const obj *)a, (const obj *)b);
    case F_OPT:
        /* Some (variant 0) before None (variant 1). */
        if (!a || !b) return (a == 0) - (b == 0);
        return obj_cmp((const obj *)a, (const obj *)b);
    default: return 0;
    }
}

int64_t writ_compare(int64_t kind, int64_t a, int64_t b) { return value_cmp((char)kind, a, b); }

/* ------------------------------------------------------------ maps */

/* Maps and sets: slots[0] is the number of entry places used, slots[1] their
 * capacity, slots[2] a hash index (an int32 array of positions: -1 empty, -2
 * removed) or 0, slots[3] its size, slots[4] the number of live entries,
 * slots[5] a byte per place marking removed entries, or 0 while none is.
 * Entries follow from slots[6], a key and a value each (a set's values are
 * Unit), in insertion order. The index is built on the first lookup of a map
 * of 8 or more places; removed places are compacted once they outnumber the
 * live ones. */
#define KEY(m, i) ((m)->slots[6 + 2 * (i)])
#define VAL(m, i) ((m)->slots[7 + 2 * (i)])
#define USED(m) ((m)->slots[0])
#define LIVE(m) ((m)->slots[4])

static int dead(const obj *m, int64_t i) {
    const unsigned char *d = (const unsigned char *)m->slots[5];
    return d && d[i];
}

/* Live entries of m, in order: `for (EACH(m, i))`. */
#define EACH(m, i) int64_t i = 0; i < USED(m); i++) if (!dead(m, i)

static void hash_into(char kind, int64_t bits, uint64_t *h);
obj *writ_list_new(const writ_desc *desc, int64_t cap);

static void fnv(uint64_t *h, const void *data, size_t n) {
    const unsigned char *p = data;
    for (size_t i = 0; i < n; i++) {
        *h ^= p[i];
        *h *= 0x100000001b3ULL;
    }
}

static void fnv_word(uint64_t *h, int64_t w) {
    unsigned char b[8];
    for (int i = 0; i < 8; i++) b[i] = (unsigned char)((uint64_t)w >> (8 * i));
    fnv(h, b, 8);
}

/* `hash`'s encoding, as the interpreter's: a tag byte, then the value. */
static void hash_into(char kind, int64_t bits, uint64_t *h) {
    if (kind == F_OPT) {
        fnv(h, bits ? "S" : "N", 1);
        if (bits) hash_into(F_HEAP, bits, h);
        return;
    }
    switch (kind) {
    case F_INT: {
        buf b = {0};
        put_int(&b, bits);
        fnv(h, "i", 1);
        fnv(h, b.data, b.len);
        free(b.data);
        return;
    }
    case F_BOOL: {
        unsigned char v[2] = {'b', (unsigned char)(bits != 0)};
        fnv(h, v, 2);
        return;
    }
    case F_FLOAT: {
        double x;
        memcpy(&x, &bits, sizeof x);
        if (x == 0.0) bits = 0;
        fnv(h, "f", 1);
        fnv_word(h, bits);
        return;
    }
    case F_UNIT:
        fnv(h, "d", 1);
        fnv_word(h, 0);
        return;
    default: break;
    }
    const obj *o = (const obj *)bits;
    if (!o) return;
    const writ_desc *d = o->desc;
    if (d->kind == KIND_STRING || d->kind == KIND_BYTES) {
        fnv(h, d->kind == KIND_STRING ? "s" : "y", 1);
        fnv_word(h, blen(o));
        fnv(h, bytes(o), (size_t)blen(o));
    } else if (d->kind == KIND_LIST) {
        fnv(h, "l", 1);
        fnv_word(h, o->slots[0]);
        for (int64_t i = 0; i < o->slots[0]; i++) hash_into(item_kind(o), o->slots[2 + i], h);
    } else if (d->kind == KIND_DATA) {
        fnv(h, "d", 1);
        fnv_word(h, d->tag);
        for (int64_t i = 0; i < d->nfields; i++) hash_into(d->kinds[i], o->slots[i], h);
    } else if (d->kind == KIND_MAP || d->kind == KIND_SET) {
        /* Order does not matter to `==`, so entries are summed. */
        uint64_t sum = 0;
        for (EACH(o, i)) {
            uint64_t e = 0xcbf29ce484222325ULL;
            hash_into(d->kinds[0], KEY(o, i), &e);
            hash_into(d->kinds[1], VAL(o, i), &e);
            sum += e;
        }
        fnv_word(h, (int64_t)sum);
    } else {
        fnv_word(h, bits);
    }
}

/* `value.hash()`: FNV-1a over the encoding, in 0..2^62. */
int64_t writ_hash(int64_t kind, int64_t bits) {
    uint64_t h = 0xcbf29ce484222325ULL;
    hash_into((char)kind, bits, &h);
    return (int64_t)(h & (((uint64_t)1 << 62) - 1));
}

/* The index's hash: cheaper for small integers, else `hash`'s. */
static uint64_t key_hash(char kind, int64_t key) {
    if (kind == F_INT && !IS_BIG(key)) {
        uint64_t x = (uint64_t)key + 0x9e3779b97f4a7c15ULL;
        x = (x ^ (x >> 30)) * 0xbf58476d1ce4e5b9ULL;
        x = (x ^ (x >> 27)) * 0x94d049bb133111ebULL;
        return x ^ (x >> 31);
    }
    uint64_t h = 0xcbf29ce484222325ULL;
    hash_into(kind, key, &h);
    return h;
}

static void drop_index(obj *m) {
    free((void *)m->slots[2]);
    m->slots[2] = 0;
    m->slots[3] = 0;
}

static void build_index(obj *m) {
    drop_index(m);
    int64_t size = 16;
    while (size < 2 * USED(m)) size *= 2;
    int32_t *ix = malloc((size_t)size * sizeof(int32_t));
    if (!ix) out_of_memory();
    memset(ix, 0xff, (size_t)size * sizeof(int32_t));
    for (EACH(m, i)) {
        uint64_t s = key_hash(m->desc->kinds[0], KEY(m, i)) & (uint64_t)(size - 1);
        while (ix[s] >= 0) s = (s + 1) & (uint64_t)(size - 1);
        ix[s] = (int32_t)i;
    }
    m->slots[2] = (int64_t)ix;
    m->slots[3] = size;
}

/* The position of `key`'s entry, or -1. */
static int64_t map_find(const obj *m, int64_t key) {
    char k = m->desc->kinds[0];
    if (USED(m) < 8) {
        for (EACH(m, i))
            if (value_eq(k, KEY(m, i), key)) return i;
        return -1;
    }
    if (!m->slots[2]) build_index((obj *)m);
    const int32_t *ix = (const int32_t *)m->slots[2];
    uint64_t mask = (uint64_t)m->slots[3] - 1, s = key_hash(k, key) & mask;
    for (; ix[s] != -1; s = (s + 1) & mask)
        if (ix[s] >= 0 && value_eq(k, KEY(m, ix[s]), key)) return ix[s];
    return -1;
}

static obj *map_alloc(const writ_desc *desc, int64_t cap) {
    obj *m = writ_alloc(desc, 6 + 2 * cap);
    for (int i = 0; i < 6; i++) m->slots[i] = 0;
    m->slots[1] = cap;
    return m;
}

/* Frees what a map holds besides itself. */
static void map_free(obj *m) {
    for (EACH(m, i)) {
        writ_release(slot_obj(m->desc->kinds[0], KEY(m, i)));
        writ_release(slot_obj(m->desc->kinds[1], VAL(m, i)));
    }
    free((void *)m->slots[2]);
    free((void *)m->slots[5]);
}

/* Adds an entry at the end of a map no one else holds, retaining it. */
static obj *map_append(obj *m, int64_t key, int64_t value) {
    const char *k = m->desc->kinds;
    int64_t n = USED(m);
    if (n == m->slots[1]) {
        int64_t cap = n < 4 ? 4 : n * 2;
        m = realloc(m, sizeof(obj) + (size_t)(6 + 2 * cap) * sizeof(int64_t));
        if (!m) out_of_memory();
        m->slots[1] = cap;
        if (m->slots[5]) {
            unsigned char *d = realloc((void *)m->slots[5], (size_t)cap);
            if (!d) out_of_memory();
            memset(d + n, 0, (size_t)(cap - n));
            m->slots[5] = (int64_t)d;
        }
    }
    writ_retain(slot_obj(k[0], key));
    writ_retain(slot_obj(k[1], value));
    KEY(m, n) = key;
    VAL(m, n) = value;
    USED(m) = n + 1;
    LIVE(m)++;
    if (m->slots[2]) {
        if (2 * (n + 1) > m->slots[3]) {
            build_index(m);
        } else {
            int32_t *ix = (int32_t *)m->slots[2];
            uint64_t mask = (uint64_t)m->slots[3] - 1, s = key_hash(k[0], key) & mask;
            while (ix[s] >= 0) s = (s + 1) & mask;
            ix[s] = (int32_t)n;
        }
    }
    return m;
}

/* A copy of `m` without the entry at `skip` (-1 for none), room for one more. */
static obj *map_copy(const obj *m, int64_t skip) {
    obj *r = map_alloc(m->desc, LIVE(m) + 1);
    for (EACH(m, i))
        if (i != skip) r = map_append(r, KEY(m, i), VAL(m, i));
    return r;
}

/* Moves the live entries of a map no one else holds to the front. */
static void compact(obj *m) {
    int64_t to = 0;
    for (EACH(m, i)) {
        KEY(m, to) = KEY(m, i);
        VAL(m, to) = VAL(m, i);
        to++;
    }
    USED(m) = to;
    free((void *)m->slots[5]);
    m->slots[5] = 0;
    drop_index(m);
}

/* Removes the entry at `at` from a map no one else holds. */
static void map_cut(obj *m, int64_t at) {
    const char *k = m->desc->kinds;
    if (!m->slots[5]) {
        unsigned char *d = calloc((size_t)m->slots[1], 1);
        if (!d) out_of_memory();
        m->slots[5] = (int64_t)d;
    }
    ((unsigned char *)m->slots[5])[at] = 1;
    LIVE(m)--;
    if (m->slots[2]) {
        int32_t *ix = (int32_t *)m->slots[2];
        uint64_t mask = (uint64_t)m->slots[3] - 1, s = key_hash(k[0], KEY(m, at)) & mask;
        while (ix[s] != at) s = (s + 1) & mask;
        ix[s] = -2;
    }
    writ_release(slot_obj(k[0], KEY(m, at)));
    writ_release(slot_obj(k[1], VAL(m, at)));
    if (USED(m) - LIVE(m) > LIVE(m) && USED(m) > 16) compact(m);
}

/* Maps (and sets) are equal when they hold the same entries, in any order. */
static int map_eq(const obj *a, const obj *b) {
    if (LIVE(a) != LIVE(b)) return 0;
    for (EACH(a, i)) {
        int64_t j = map_find(b, KEY(a, i));
        if (j < 0 || !value_eq(a->desc->kinds[1], VAL(a, i), VAL(b, j))) return 0;
    }
    return 1;
}

obj *writ_map_new(const writ_desc *desc) { return map_alloc(desc, 0); }

int64_t writ_map_len(const obj *m) { return LIVE(m); }

int64_t writ_map_contains(const obj *m, int64_t key) { return map_find(m, key) >= 0; }

/* `Some(value)` for the entry whose key equals `key`, or `None`. */
obj *writ_map_get(const obj *m, int64_t key, const writ_desc *some, obj *none) {
    int64_t i = map_find(m, key);
    if (i < 0) return none;
    writ_retain(slot_obj(m->desc->kinds[1], VAL(m, i)));
    return some_of(some, VAL(m, i));
}

/* A new map without `key`'s old entry and with (key, value) last, as the
 * interpreter inserts. */
obj *writ_map_insert(const obj *m, int64_t key, int64_t value) {
    return map_append(map_copy(m, map_find(m, key)), key, value);
}

/* `m = m.insert(..)`: in place when no one else holds the map. */
obj *writ_map_insert_owned(obj *m, int64_t key, int64_t value) {
    if (m->rc != 1) {
        obj *r = writ_map_insert(m, key, value);
        writ_release(m);
        return r;
    }
    int64_t at = map_find(m, key);
    if (at >= 0) {
        /* The new key may be the stored one: keep it alive across the cut. */
        writ_retain(slot_obj(m->desc->kinds[0], key));
        writ_retain(slot_obj(m->desc->kinds[1], value));
        map_cut(m, at);
        m = map_append(m, key, value);
        writ_release(slot_obj(m->desc->kinds[0], key));
        writ_release(slot_obj(m->desc->kinds[1], value));
        return m;
    }
    return map_append(m, key, value);
}

obj *writ_map_remove(const obj *m, int64_t key) {
    int64_t at = map_find(m, key);
    if (at < 0) {
        writ_retain((obj *)m);
        return (obj *)m;
    }
    return map_copy(m, at);
}

/* The keys (`which` 0) or values (1), as a list with descriptor `list`. */
obj *writ_map_column(const obj *m, int64_t which, const writ_desc *list) {
    obj *l = writ_list_new(list, LIVE(m));
    int64_t n = 0;
    for (EACH(m, i)) {
        int64_t v = which ? VAL(m, i) : KEY(m, i);
        writ_retain(slot_obj(m->desc->kinds[which], v));
        l->slots[2 + n++] = v;
    }
    l->slots[0] = n;
    return l;
}

/* `set.insert(item)`: unchanged when present, else item last. */
obj *writ_set_insert(const obj *s, int64_t item) {
    if (map_find(s, item) >= 0) {
        writ_retain((obj *)s);
        return (obj *)s;
    }
    return map_append(map_copy(s, -1), item, 0);
}

obj *writ_set_insert_owned(obj *s, int64_t item) {
    if (map_find(s, item) >= 0) return s;
    if (s->rc != 1) {
        obj *r = map_append(map_copy(s, -1), item, 0);
        writ_release(s);
        return r;
    }
    return map_append(s, item, 0);
}

obj *writ_set_of(const writ_desc *desc, const obj *list) {
    obj *s = map_alloc(desc, list->slots[0]);
    for (int64_t i = 0; i < list->slots[0]; i++)
        if (map_find(s, list->slots[2 + i]) < 0) s = map_append(s, list->slots[2 + i], 0);
    return s;
}

/* `union` (0), `intersection` (1) or `difference` (2) of two sets. */
obj *writ_set_combine(const obj *a, const obj *b, int64_t op) {
    obj *r = map_alloc(a->desc, LIVE(a));
    for (EACH(a, i)) {
        int in_b = map_find(b, KEY(a, i)) >= 0;
        if (op == 0 || (op == 1) == in_b) r = map_append(r, KEY(a, i), 0);
    }
    if (op == 0)
        for (EACH(b, i))
            if (map_find(a, KEY(b, i)) < 0) r = map_append(r, KEY(b, i), 0);
    return r;
}

int64_t writ_set_is_subset(const obj *a, const obj *b) {
    for (EACH(a, i))
        if (map_find(b, KEY(a, i)) < 0) return 0;
    return 1;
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
    writ_retain(slot_obj(item_kind(l), v));
    return v;
}

/* A new list with `item` added; the item is retained, not consumed. */
obj *writ_list_push(const obj *l, int64_t item) {
    int64_t n = l->slots[0];
    obj *m = writ_list_new(l->desc, n + 1 > 4 ? n + 1 : 4);
    for (int64_t i = 0; i < n; i++) {
        m->slots[2 + i] = l->slots[2 + i];
        writ_retain(slot_obj(item_kind(l), l->slots[2 + i]));
    }
    writ_retain(slot_obj(item_kind(l), item));
    m->slots[2 + n] = item;
    m->slots[0] = n + 1;
    return m;
}

/* Appends to a fresh list the caller owns; the list takes the item's reference. */
static obj *list_append(obj *l, int64_t item) {
    int64_t len = l->slots[0];
    if (len == l->slots[1]) {
        int64_t cap = len < 4 ? 4 : len * 2;
        l = realloc(l, sizeof(obj) + (size_t)(2 + cap) * sizeof(int64_t));
        if (!l) out_of_memory();
        l->slots[1] = cap;
    }
    l->slots[2 + len] = item;
    l->slots[0] = len + 1;
    return l;
}

static obj *push_text(obj *l, const char *b, int64_t n) { return list_append(l, (int64_t)new_string(b, (size_t)n)); }

/* `list.push(item)` where the caller gives up `list`: when no one else holds
 * it, it grows in place (amortised doubling) instead of being copied. */
obj *writ_list_push_owned(obj *l, int64_t item) {
    if (l->rc != 1) {
        obj *m = writ_list_push(l, item);
        writ_release(l);
        return m;
    }
    int64_t n = l->slots[0];
    if (n == l->slots[1]) {
        int64_t cap = n < 4 ? 4 : n * 2;
        l = realloc(l, sizeof(obj) + (size_t)(2 + cap) * sizeof(int64_t));
        if (!l) out_of_memory();
        l->slots[1] = cap;
    }
    writ_retain(slot_obj(item_kind(l), item));
    l->slots[2 + n] = item;
    l->slots[0] = n + 1;
    return l;
}

/* Field `index`, owned by the caller: moved out of a record no one else
 * holds (an `Update` refills the slot next), else retained. */
int64_t writ_take(obj *o, int64_t index) {
    int64_t bits = o->slots[index];
    if (o->rc == 1) {
        o->slots[index] = 0;
    } else {
        writ_retain(slot_obj(o->desc->kinds[index], bits));
    }
    return bits;
}

/* A record with field `index` set to `bits`; both are given up by the
 * caller. Changed in place when no one else holds the record. */
obj *writ_update(obj *o, int64_t index, int64_t bits) {
    const writ_desc *d = o->desc;
    if (o->rc == 1) {
        writ_release(slot_obj(d->kinds[index], o->slots[index]));
        o->slots[index] = bits;
        return o;
    }
    obj *c = writ_alloc(d, d->nfields);
    for (int64_t i = 0; i < d->nfields; i++) {
        c->slots[i] = o->slots[i];
        if (i != index) writ_retain(slot_obj(d->kinds[i], o->slots[i]));
    }
    c->slots[index] = bits;
    writ_release(o);
    return c;
}

/* `list.set(index, item)` (index a checked Int word), copied or, when the
 * caller gives up a list no one else holds (`owned`), in place. */
static obj *list_set(obj *l, int64_t index, int64_t item, int owned) {
    char k = item_kind(l);
    if (!owned || l->rc != 1) {
        obj *m = writ_list_new(l->desc, l->slots[0]);
        for (int64_t i = 0; i < l->slots[0]; i++) {
            m->slots[2 + i] = l->slots[2 + i];
            writ_retain(slot_obj(k, l->slots[2 + i]));
        }
        m->slots[0] = l->slots[0];
        if (owned) writ_release(l);
        l = m;
    }
    writ_retain(slot_obj(k, item));
    writ_release(slot_obj(k, l->slots[2 + (index >> 1)]));
    l->slots[2 + (index >> 1)] = item;
    return l;
}

obj *writ_list_set(obj *l, int64_t index, int64_t item) { return list_set(l, index, item, 0); }
obj *writ_list_set_owned(obj *l, int64_t index, int64_t item) { return list_set(l, index, item, 1); }

static obj *list_remove_last(obj *l, int owned) {
    char k = item_kind(l);
    int64_t n = l->slots[0] - 1;
    if (owned && l->rc == 1) {
        writ_release(slot_obj(k, l->slots[2 + n]));
        l->slots[0] = n;
        return l;
    }
    obj *m = writ_list_new(l->desc, n);
    for (int64_t i = 0; i < n; i++) {
        m->slots[2 + i] = l->slots[2 + i];
        writ_retain(slot_obj(k, l->slots[2 + i]));
    }
    m->slots[0] = n;
    if (owned) writ_release(l);
    return m;
}

obj *writ_list_remove_last(obj *l) { return list_remove_last(l, 0); }
obj *writ_list_remove_last_owned(obj *l) { return list_remove_last(l, 1); }

/* A `Data` document, briefly, for `Data.Error.found` (variants in the order
 * std.data declares them). */
obj *writ_data_describe(const obj *d) {
    buf b = {0};
    int64_t v = d->slots[0];
    switch (d->desc->tag) {
    case 0: put(&b, "null", 4); break;
    case 1: v ? put(&b, "true", 4) : put(&b, "false", 5); break;
    case 2: put_int(&b, v); break;
    case 3: { double x; memcpy(&x, &v, sizeof x); put_float(&b, x); break; }
    case 4: put(&b, "\"", 1); put(&b, bytes((const obj *)v), (size_t)blen((const obj *)v)); put(&b, "\"", 1); break;
    case 5: put(&b, "bytes", 5); break;
    case 6: put(&b, "a list", 6); break;
    case 7: put(&b, "an object", 9); break;
    default: put(&b, "a time", 6);
    }
    return finish(&b);
}

/* An Int word as the nearest Float. */
double writ_int_to_float(int64_t w) {
    if (!IS_BIG(w)) return (double)(w >> 1);
    buf b = {0};
    put_int(&b, w);
    put(&b, "", 1);
    double x = strtod(b.data, NULL);
    free(b.data);
    return x;
}

/* ------------------------------------------------------------ database */

/* `Db` tables: JSON text by JSON key, in key insertion order (a put keeps
 * an existing key's place). With WRIT_DB set, outside tests, each table is
 * also a log `<dir>/<name>.log` of changes (`P\tkey\tvalue` or `D\tkey`),
 * replayed on first use, as `writ run` does. */
static const writ_desc db_text_map = {KIND_MAP, 0, "Map", 3, 0, "hh", "", 0, -1};
__attribute__((unused)) static const writ_desc writ_list_of_text = {KIND_LIST, 0, "List", 4, 0, "h", "", 0, -1};
static obj **db_names;
static obj **db_maps;
static size_t db_tables;

static void db_put(obj **m, obj *key, obj *value) {
    int64_t at = map_find(*m, (int64_t)key);
    if (at >= 0) {
        writ_retain(value);
        writ_release((obj *)VAL(*m, at));
        VAL(*m, at) = (int64_t)value;
    } else {
        *m = map_append(*m, (int64_t)key, (int64_t)value);
    }
}

#ifndef WRIT_TESTS
/* The log file of a table, or NULL without WRIT_DB. */
static char *db_log(const obj *name) {
    const char *dir = getenv("WRIT_DB");
    if (!dir || !*dir) return NULL;
    size_t n = strlen(dir), k = (size_t)blen(name);
    char *path = malloc(n + k + 6);
    if (!path) out_of_memory();
    memcpy(path, dir, n);
    path[n] = '/';
    memcpy(path + n + 1, bytes(name), k);
    memcpy(path + n + 1 + k, ".log", 5);
    return path;
}

static obj *db_error(const char *what, const char *path) {
    buf m = {0};
    put(&m, what, strlen(what));
    put(&m, path, strlen(path));
    put(&m, ": ", 2);
    put(&m, strerror(errno), strlen(strerror(errno)));
    return finish(&m);
}
#endif

/* The table named `name`, replayed from its log on first use; NULL with
 * `*error` set when the log cannot be read. */
static obj *db_open(const obj *name, obj **error) {
    *error = NULL;
    for (size_t i = 0; i < db_tables; i++)
        if (!writ_str_cmp(db_names[i], name)) return db_maps[i];
    obj *m = writ_map_new(&db_text_map);
#ifndef WRIT_TESTS
    char *path = db_log(name);
    if (path) {
        FILE *f = fopen(path, "rb");
        if (!f && errno != ENOENT) {
            *error = db_error("cannot read ", path);
            free(path);
            writ_release(m);
            return NULL;
        }
        if (f) {
            buf all = {0};
            char chunk[65536];
            size_t n;
            while ((n = fread(chunk, 1, sizeof chunk, f)) > 0) put(&all, chunk, n);
            fclose(f);
            size_t i = 0, lines = 0;
            while (i < all.len) {
                lines++;
                size_t j = i;
                while (j < all.len && all.data[j] != '\n') j++;
                const char *line = all.data + i;
                size_t len = j - i, t1 = 0, t2 = 0;
                for (size_t k = 0; k < len; k++) {
                    if (line[k] != '\t') continue;
                    if (!t1) t1 = k;
                    else if (!t2) { t2 = k; break; }
                }
                if (len > 2 && line[0] == 'P' && t1 == 1 && t2 > t1) {
                    obj *key = new_string(line + 2, t2 - 2), *value = new_string(line + t2 + 1, len - t2 - 1);
                    db_put(&m, key, value);
                    writ_release(key);
                    writ_release(value);
                } else if (len > 2 && line[0] == 'D' && t1 == 1) {
                    obj *key = new_string(line + 2, len - 2);
                    int64_t at = map_find(m, (int64_t)key);
                    if (at >= 0) map_cut(m, at);
                    writ_release(key);
                }
                i = j + 1;
            }
            free(all.data);
            /* Rewrite a log mostly made of superseded changes. */
            int64_t alive = m->slots[4];
            if ((int64_t)lines > 2 * alive + 64) {
                size_t k = strlen(path);
                char *tmp = malloc(k + 5);
                if (!tmp) out_of_memory();
                memcpy(tmp, path, k);
                memcpy(tmp + k, ".tmp", 5);
                FILE *out = fopen(tmp, "wb");
                if (out) {
                    obj *keys = writ_map_column(m, 0, &writ_list_of_text);
                    obj *values = writ_map_column(m, 1, &writ_list_of_text);
                    for (int64_t e = 0; e < keys->slots[0]; e++) {
                        const obj *key = (const obj *)keys->slots[2 + e], *value = (const obj *)values->slots[2 + e];
                        fputs("P\t", out);
                        fwrite(bytes(key), 1, (size_t)blen(key), out);
                        fputc('\t', out);
                        fwrite(bytes(value), 1, (size_t)blen(value), out);
                        fputc('\n', out);
                    }
                    writ_release(keys);
                    writ_release(values);
                    if (fclose(out) == 0) rename(tmp, path);
                }
                free(tmp);
            }
        }
        free(path);
    }
#endif
    db_names = realloc(db_names, (db_tables + 1) * sizeof(obj *));
    db_maps = realloc(db_maps, (db_tables + 1) * sizeof(obj *));
    if (!db_names || !db_maps) out_of_memory();
    writ_retain((obj *)name);
    db_names[db_tables] = (obj *)name;
    db_maps[db_tables] = m;
    return db_maps[db_tables++];
}

static void db_keep(const obj *name, obj *m) {
    for (size_t i = 0; i < db_tables; i++)
        if (!writ_str_cmp(db_names[i], name)) db_maps[i] = m;
}

/* Appends a change to the table's log; the reason it failed, or NULL. */
static obj *db_append(const obj *name, const obj *key, const obj *value) {
#ifdef WRIT_TESTS
    (void)name, (void)key, (void)value;
    return NULL;
#else
    char *path = db_log(name);
    if (!path) return NULL;
    const char *dir = getenv("WRIT_DB");
    mkdir(dir, 0777);
    FILE *f = fopen(path, "ab");
    if (!f) {
        obj *e = db_error("cannot write ", path);
        free(path);
        return e;
    }
    fputc(value ? 'P' : 'D', f);
    fputc('\t', f);
    fwrite(bytes(key), 1, (size_t)blen(key), f);
    if (value) {
        fputc('\t', f);
        fwrite(bytes(value), 1, (size_t)blen(value), f);
    }
    fputc('\n', f);
    int bad = fclose(f) != 0;
    obj *e = bad ? db_error("cannot write ", path) : NULL;
    free(path);
    return e;
#endif
}

obj *writ_db_load(const obj *name, const obj *key, const writ_desc *found) {
    obj *error;
    obj *m = db_open(name, &error);
    obj *r = writ_alloc(found, 2);
    if (!m) {
        r->slots[0] = 2 << 1;
        r->slots[1] = (int64_t)error;
        return r;
    }
    int64_t at = map_find(m, (int64_t)key);
    if (at < 0) {
        r->slots[0] = 1 << 1;
        r->slots[1] = (int64_t)new_string("", 0);
    } else {
        obj *v = (obj *)VAL(m, at);
        writ_retain(v);
        r->slots[0] = 0;
        r->slots[1] = (int64_t)v;
    }
    return r;
}

obj *writ_db_all(const obj *name, const writ_desc *rows, const writ_desc *list) {
    obj *error;
    obj *m = db_open(name, &error);
    obj *r = writ_alloc(rows, 2);
    if (!m) {
        r->slots[0] = (int64_t)error;
        r->slots[1] = (int64_t)writ_list_new(list, 0);
        return r;
    }
    r->slots[0] = (int64_t)new_string("", 0);
    r->slots[1] = (int64_t)writ_map_column(m, 1, list);
    return r;
}

obj *writ_db_store(obj *name, obj *key, obj *value) {
    obj *error;
    obj *m = db_open(name, &error);
    if (!m) return error;
    obj *failed = db_append(name, key, value);
    if (failed) return failed;
    db_put(&m, key, value);
    db_keep(name, m);
    return new_string("", 0);
}

obj *writ_db_erase(obj *name, obj *key) {
    obj *error;
    obj *m = db_open(name, &error);
    if (!m) return error;
    obj *failed = db_append(name, key, NULL);
    if (failed) return failed;
    int64_t at = map_find(m, (int64_t)key);
    if (at >= 0) map_cut(m, at);
    return new_string("", 0);
}

/* ------------------------------------------------------------ SQLite */

/* `std.sql`: connections by path, opened by `writ_sql_connect`; a database
 * handle is its path. In tests every path is a fresh in-memory database.
 * Compiled with -DWRIT_SQLITE (and -lsqlite3) only for programs that use
 * `Sql`, so others need no SQLite at all. */
#ifdef WRIT_SQLITE
#include <sqlite3.h>

static obj **sql_paths;
static sqlite3 **sql_conns;
static size_t sql_count;

/* Prepared statements kept by their SQL text, so a program running the same
 * statements over and over (a server) parses each once. Evicted round robin. */
#define SQL_CACHE 64
typedef struct sql_cached {
    sqlite3 *db;
    char *text;
    int len;
    sqlite3_stmt *st;
} sql_cached;
static sql_cached sql_cache[SQL_CACHE];
static int sql_cache_next;

static sqlite3_stmt *sql_cache_get(sqlite3 *db, const char *text, int len) {
    for (int i = 0; i < SQL_CACHE; i++) {
        sql_cached *c = &sql_cache[i];
        if (c->st && c->db == db && c->len == len && memcmp(c->text, text, (size_t)len) == 0) return c->st;
    }
    return NULL;
}

static void sql_cache_put(sqlite3 *db, const char *text, int len, sqlite3_stmt *st) {
    sql_cached *c = &sql_cache[sql_cache_next];
    sql_cache_next = (sql_cache_next + 1) % SQL_CACHE;
    if (c->st) {
        sqlite3_finalize(c->st);
        free(c->text);
    }
    c->text = malloc((size_t)len);
    if (!c->text) out_of_memory();
    memcpy(c->text, text, (size_t)len);
    *c = (sql_cached){db, c->text, len, st};
}

/* Ends a run of a statement: cached ones are reset (which ends their read
 * transaction) and keep their compiled form; others are finalized. */
static void sql_done(sqlite3_stmt *st, int cached) {
    if (cached) {
        sqlite3_reset(st);
        sqlite3_clear_bindings(st);
    } else {
        sqlite3_finalize(st);
    }
}

static sqlite3 *sql_open_path(const obj *path);

/* The connection for a path; one forgotten after a fork (sql_after_fork) is opened again. */
static sqlite3 *sql_find(const obj *path) {
    for (size_t i = 0; i < sql_count; i++)
        if (!writ_str_cmp(sql_paths[i], path)) {
            if (!sql_conns[i]) sql_conns[i] = sql_open_path(path);
            return sql_conns[i];
        }
    return NULL;
}

static char *sql_c_string(const obj *s) {
    char *c = malloc((size_t)blen(s) + 1);
    if (!c) out_of_memory();
    memcpy(c, bytes(s), (size_t)blen(s));
    c[blen(s)] = 0;
    return c;
}

/* A new connection to the file at `path` (in tests, an in-memory database); NULL on failure. */
static sqlite3 *sql_open_path(const obj *path) {
#ifdef WRIT_TESTS
    (void)path;
    char *name = strdup(":memory:");
    if (!name) out_of_memory();
#else
    char *name = sql_c_string(path);
#endif
    sqlite3 *db = NULL;
    int rc = sqlite3_open_v2(name, &db, SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE | SQLITE_OPEN_NOMUTEX, NULL);
    free(name);
    if (rc != SQLITE_OK) {
        sqlite3_close(db);
        return NULL;
    }
    sqlite3_busy_timeout(db, 5000);
    return db;
}

/* After a fork, the copy must not use the parent's connections (SQLite forbids it): it forgets
 * them, without closing, and opens its own on first use. Prepared statements go with them. */
static void sql_after_fork(void) {
    for (size_t i = 0; i < sql_count; i++) sql_conns[i] = NULL;
    for (int i = 0; i < SQL_CACHE; i++) sql_cache[i] = (sql_cached){0};
}

obj *writ_sql_connect(const obj *path) {
    if (sql_find(path)) return new_string("", 0);
#ifdef WRIT_TESTS
    char *name = strdup(":memory:");
    if (!name) out_of_memory();
#else
    char *name = sql_c_string(path);
#endif
    sqlite3 *db = NULL;
    int rc = sqlite3_open_v2(name, &db, SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE | SQLITE_OPEN_NOMUTEX, NULL);
    free(name);
    if (rc != SQLITE_OK) {
        buf m = {0};
        const char *why = db ? sqlite3_errmsg(db) : sqlite3_errstr(rc);
        put(&m, "cannot open ", 12);
        put(&m, bytes(path), (size_t)blen(path));
        put(&m, ": ", 2);
        put(&m, why, strlen(why));
        sqlite3_close(db);
        return finish(&m);
    }
    sqlite3_busy_timeout(db, 5000);
    sql_paths = realloc(sql_paths, (sql_count + 1) * sizeof(obj *));
    sql_conns = realloc(sql_conns, (sql_count + 1) * sizeof(sqlite3 *));
    if (!sql_paths || !sql_conns) out_of_memory();
    writ_retain((obj *)path);
    sql_paths[sql_count] = (obj *)path;
    sql_conns[sql_count++] = db;
    return new_string("", 0);
}

/* The Int word for a 64-bit integer, big when it does not fit a word. */
static int64_t int_word(int64_t v) {
    if (v >= -((int64_t)1 << 62) && v < ((int64_t)1 << 62)) return (int64_t)((uint64_t)v << 1);
    uint64_t m = v < 0 ? 0 - (uint64_t)v : (uint64_t)v;
    uint32_t d[2] = {(uint32_t)m, (uint32_t)(m >> 32)};
    return pack(v < 0, d, 2);
}

/* An Int word known to fit in 64 bits (`std.sql` checks parameters). */
static int64_t word_i64(int64_t w) {
    if (!IS_BIG(w)) return w >> 1;
    __int128 x = 0;
    small_enough(w, &x);
    return (int64_t)x;
}

typedef struct sql_lists {
    obj *columns, *kinds, *ints, *floats, *texts, *blobs;
} sql_lists;

static void sql_empty(sql_lists *l, const writ_desc *const *d) {
    l->columns = writ_list_new(d[1], 0);
    l->kinds = writ_list_new(d[2], 0);
    l->ints = writ_list_new(d[2], 0);
    l->floats = writ_list_new(d[3], 0);
    l->texts = writ_list_new(d[1], 0);
    l->blobs = writ_list_new(d[4], 0);
}

static void sql_drop(sql_lists *l) {
    writ_release(l->columns), writ_release(l->kinds), writ_release(l->ints);
    writ_release(l->floats), writ_release(l->texts), writ_release(l->blobs);
}

/* A `std.sql::Raw`, owning the lists. */
static obj *sql_raw(const writ_desc *raw, int64_t code, obj *message, int64_t changes, int64_t last_id,
                    sql_lists *l, obj *rows) {
    obj *r = writ_alloc(raw, 11);
    r->slots[0] = int_word(code);
    r->slots[1] = (int64_t)message;
    r->slots[2] = int_word(changes);
    r->slots[3] = int_word(last_id);
    r->slots[4] = (int64_t)l->columns;
    r->slots[5] = (int64_t)l->kinds;
    r->slots[6] = (int64_t)l->ints;
    r->slots[7] = (int64_t)l->floats;
    r->slots[8] = (int64_t)l->texts;
    r->slots[9] = (int64_t)l->blobs;
    r->slots[10] = (int64_t)rows;
    return r;
}

/* The descriptors rows are built with (see sql_row_descs in clif.rs). */
enum { R_ROWS, R_ENTRIES, R_ENTRY, R_NULL, R_INT, R_FLOAT, R_TEXT, R_BYTES, R_TABLE };
static const writ_desc *const *sql_row_d;

static obj *sql_failed(const writ_desc *const *d, int64_t code, const char *message) {
    sql_lists l;
    sql_empty(&l, d);
    return sql_raw(d[0], code, new_string(message, strlen(message)), 0, 0, &l, writ_list_new(sql_row_d[R_ROWS], 0));
}

static obj *sql_error(const writ_desc *const *d, sqlite3 *db) {
    return sql_failed(d, sqlite3_extended_errcode(db), sqlite3_errmsg(db));
}

/* Binds the values of a `std.sql::Cells` record; SQLITE_OK or an error. */
static int sql_bind(sqlite3_stmt *st, const obj *cells) {
    const obj *kinds = (const obj *)cells->slots[0], *ints = (const obj *)cells->slots[1],
              *floats = (const obj *)cells->slots[2], *texts = (const obj *)cells->slots[3],
              *blobs = (const obj *)cells->slots[4];
    int64_t i = 0, f = 0, t = 0, b = 0;
    for (int64_t k = 0; k < kinds->slots[0]; k++) {
        int at = (int)k + 1, rc = SQLITE_OK;
        double x;
        const obj *o;
        switch (kinds->slots[2 + k] >> 1) {
        case 1: rc = sqlite3_bind_int64(st, at, word_i64(ints->slots[2 + i++])); break;
        case 2:
            memcpy(&x, &floats->slots[2 + f++], sizeof x);
            rc = sqlite3_bind_double(st, at, x);
            break;
        case 3:
            o = (const obj *)texts->slots[2 + t++];
            rc = sqlite3_bind_text(st, at, bytes(o), (int)blen(o), SQLITE_TRANSIENT);
            break;
        case 4:
            o = (const obj *)blobs->slots[2 + b++];
            rc = sqlite3_bind_blob(st, at, bytes(o), (int)blen(o), SQLITE_TRANSIENT);
            break;
        default: rc = sqlite3_bind_null(st, at);
        }
        if (rc != SQLITE_OK) return rc;
    }
    return SQLITE_OK;
}

/* A one-field Data variant. */
static obj *sql_cell(int which, int64_t bits) {
    obj *o = writ_alloc(sql_row_d[which], 1);
    o->slots[0] = bits;
    return o;
}

/* One row as a Data.Table of its columns by name. Text that is not UTF-8 is bytes. */
static obj *sql_row(sqlite3_stmt *st, obj *const *names) {
    int n = sqlite3_column_count(st);
    obj *entries = writ_list_new(sql_row_d[R_ENTRIES], n);
    for (int c = 0; c < n; c++) {
        obj *value;
        double x;
        int64_t bits;
        const char *p;
        int len;
        switch (sqlite3_column_type(st, c)) {
        case SQLITE_INTEGER: value = sql_cell(R_INT, int_word(sqlite3_column_int64(st, c))); break;
        case SQLITE_FLOAT:
            x = sqlite3_column_double(st, c);
            memcpy(&bits, &x, sizeof bits);
            value = sql_cell(R_FLOAT, bits);
            break;
        case SQLITE_TEXT:
            p = (const char *)sqlite3_column_text(st, c);
            len = sqlite3_column_bytes(st, c);
            value = valid_utf8((const unsigned char *)p, (size_t)len)
                        ? sql_cell(R_TEXT, (int64_t)new_string(p, (size_t)len))
                        : sql_cell(R_BYTES, (int64_t)new_bytes(p, (size_t)len));
            break;
        case SQLITE_BLOB:
            p = sqlite3_column_blob(st, c);
            len = sqlite3_column_bytes(st, c);
            value = sql_cell(R_BYTES, (int64_t)new_bytes(p ? p : "", (size_t)len));
            break;
        default: value = writ_alloc(sql_row_d[R_NULL], 0);
        }
        obj *e = writ_alloc(sql_row_d[R_ENTRY], 2);
        writ_retain(names[c]);
        e->slots[0] = (int64_t)names[c];
        e->slots[1] = (int64_t)value;
        entries = list_append(entries, (int64_t)e);
    }
    return sql_cell(R_TABLE, (int64_t)entries);
}

/* Runs every statement of a script in turn. A statement SQLite refuses as busy without waiting
 * (as when processes switch the journal mode at once) is retried for up to 5 s; the statements
 * before it are not run again. */
static int sql_script(sqlite3 *db, const char *text, int len) {
    const char *at = text, *end = text + len;
    while (at < end) {
        sqlite3_stmt *st = NULL;
        const char *tail = NULL;
        int rc = sqlite3_prepare_v2(db, at, (int)(end - at), &st, &tail);
        for (int waited = 0; (rc == SQLITE_BUSY || rc == SQLITE_LOCKED) && waited < 5000; waited += 10) {
            usleep(10000);
            rc = sqlite3_prepare_v2(db, at, (int)(end - at), &st, &tail);
        }
        if (rc != SQLITE_OK) return rc;
        if (!st) break;
        rc = sqlite3_step(st);
        for (int waited = 0; (rc == SQLITE_BUSY || rc == SQLITE_LOCKED) && waited < 5000; waited += 10) {
            sqlite3_reset(st);
            usleep(10000);
            rc = sqlite3_step(st);
        }
        while (rc == SQLITE_ROW) rc = sqlite3_step(st);
        sqlite3_finalize(st);
        if (rc != SQLITE_DONE) return rc;
        at = tail;
    }
    return SQLITE_OK;
}

static const char sql_several[] =
    "the SQL text holds several statements: execute and query run one, script runs several";

obj *writ_sql_run(const obj *path, const obj *sql, const obj *cells, int64_t mode_word, int64_t read_only,
                  const writ_desc *raw, const writ_desc *texts, const writ_desc *ints, const writ_desc *floats,
                  const writ_desc *blobs, const writ_desc *rows_d, const writ_desc *entries_d,
                  const writ_desc *entry_d, const writ_desc *null_d, const writ_desc *int_d,
                  const writ_desc *float_d, const writ_desc *text_d, const writ_desc *bytes_d,
                  const writ_desc *table_d) {
    const writ_desc *d[5] = {raw, texts, ints, floats, blobs};
    const writ_desc *row_d[9] = {rows_d, entries_d, entry_d, null_d, int_d, float_d, text_d, bytes_d, table_d};
    sql_row_d = row_d;
    int64_t mode = mode_word >> 1;
    sqlite3 *db = sql_find(path);
    if (!db) return sql_failed(d, 21, "the database is not open");
    if (mode == 2) {
        int rc = sql_script(db, bytes(sql), (int)blen(sql));
        if (rc != SQLITE_OK) return sql_error(d, db);
        sql_lists l;
        sql_empty(&l, d);
        return sql_raw(raw, 0, new_string("", 0), sqlite3_changes64(db), sqlite3_last_insert_rowid(db), &l,
                       writ_list_new(rows_d, 0));
    }
    const char *start = bytes(sql), *end = start + blen(sql), *tail = NULL;
    sqlite3_stmt *st = sql_cache_get(db, start, (int)blen(sql));
    int cached = st != NULL;
    if (!cached) {
        if (sqlite3_prepare_v3(db, start, (int)blen(sql), SQLITE_PREPARE_PERSISTENT, &st, &tail) != SQLITE_OK)
            return sql_error(d, db);
        if (!st) return sql_failed(d, 1, "the SQL text holds no statement");
        if (tail && tail < end) {
            sqlite3_stmt *more = NULL;
            if (sqlite3_prepare_v2(db, tail, (int)(end - tail), &more, NULL) != SQLITE_OK) {
                obj *e = sql_error(d, db);
                sqlite3_finalize(st);
                return e;
            }
            if (more) {
                sqlite3_finalize(more);
                sqlite3_finalize(st);
                return sql_failed(d, 1, sql_several);
            }
        }
        sql_cache_put(db, start, (int)blen(sql), st);
        cached = 1;
    }
    int writes = !sqlite3_stmt_readonly(st);
    if (read_only && writes) {
        sql_done(st, cached);
        return sql_failed(d, 8, "a read-only database cannot run a statement that writes");
    }
    int64_t given = ((const obj *)cells->slots[0])->slots[0], wanted = sqlite3_bind_parameter_count(st);
    if (given != wanted) {
        char m[96];
        snprintf(m, sizeof m, "the statement takes %lld parameters, %lld given", (long long)wanted,
                 (long long)given);
        sql_done(st, cached);
        return sql_failed(d, 25, m);
    }
    if (sql_bind(st, cells) != SQLITE_OK) {
        obj *e = sql_error(d, db);
        sql_done(st, cached);
        return e;
    }
    sql_lists l;
    sql_empty(&l, d);
    int width = sqlite3_column_count(st), rc;
    obj **names = calloc((size_t)width + 1, sizeof(obj *));
    if (!names) out_of_memory();
    for (int c = 0; c < width; c++) {
        const char *name = sqlite3_column_name(st, c);
        names[c] = new_string(name, strlen(name));
    }
    obj *rows = writ_list_new(rows_d, 0);
    while ((rc = sqlite3_step(st)) == SQLITE_ROW)
        if (mode == 1) rows = list_append(rows, (int64_t)sql_row(st, names));
    for (int c = 0; c < width; c++) writ_release(names[c]);
    free(names);
    if (rc != SQLITE_DONE) {
        sql_drop(&l);
        writ_release(rows);
        obj *e = sql_error(d, db);
        sql_done(st, cached);
        return e;
    }
    int64_t changes = writes ? sqlite3_changes64(db) : 0, last = sqlite3_last_insert_rowid(db);
    sql_done(st, cached);
    return sql_raw(raw, 0, new_string("", 0), changes, last, &l, rows);
}
#else
static _Noreturn void no_sqlite(void) {
    fputs("error: this program was built without SQLite\n", stderr);
    exit(101);
}

obj *writ_sql_connect(const obj *path) {
    (void)path;
    no_sqlite();
}

obj *writ_sql_run(const obj *path, const obj *sql, const obj *cells, int64_t mode_word, int64_t read_only,
                  const writ_desc *raw, const writ_desc *texts, const writ_desc *ints, const writ_desc *floats,
                  const writ_desc *blobs, const writ_desc *rows_d, const writ_desc *entries_d,
                  const writ_desc *entry_d, const writ_desc *null_d, const writ_desc *int_d,
                  const writ_desc *float_d, const writ_desc *text_d, const writ_desc *bytes_d,
                  const writ_desc *table_d) {
    (void)path, (void)sql, (void)cells, (void)mode_word, (void)read_only;
    (void)raw, (void)texts, (void)ints, (void)floats, (void)blobs;
    (void)rows_d, (void)entries_d, (void)entry_d, (void)null_d, (void)int_d;
    (void)float_d, (void)text_d, (void)bytes_d, (void)table_d;
    no_sqlite();
}
#endif

/* ------------------------------------------------------------ failures */

static buf msg;

void writ_msg_text(const char *s, int64_t n) { put(&msg, s, (size_t)n); }
void writ_msg_int(int64_t v) { put_int(&msg, v); }
void writ_msg_bool(int64_t v) { v ? put(&msg, "true", 4) : put(&msg, "false", 5); }
void writ_msg_float(double x) { put_float(&msg, x); }
void writ_msg_obj(const obj *o) { put_obj(&msg, o); }

/* The sites of the closure calls in progress, innermost last: a named
 * function used as a value blames its preconditions on the call applying it. */
typedef struct { const char *where; int64_t len, module, lo, hi; } site;
static site applied[2048];
static size_t applying;

void writ_apply_enter(const char *where, int64_t len, int64_t module, int64_t lo, int64_t hi) {
    if (applying < sizeof applied / sizeof applied[0])
        applied[applying] = (site){where, len, module, lo, hi};
    applying++;
}

void writ_apply_leave(void) { applying--; }

void writ_fail(const char *where, int64_t where_len, int64_t module, int64_t lo, int64_t hi);

void writ_fail_applied(void) {
    size_t top = applying - 1;
    if (applying == 0 || top >= sizeof applied / sizeof applied[0]) writ_fail("?", 1, 0, 0, 0);
    site s = applied[top];
    writ_fail(s.where, s.len, s.module, s.lo, s.hi);
}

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

__attribute__((unused)) static void write_str(FILE *f, const obj *s, int newline) {
    fwrite(bytes(s), 1, (size_t)blen(s), f);
    if (newline) fputc('\n', f);
}

/* Test fakes, as `writ test` has them (-DWRIT_TESTS): every test runs in a
 * process of its own, so their state starts fresh. They are freed before the
 * leak check. */
#ifdef WRIT_TESTS
static buf fake_out, fake_err;
static obj **fake_input;            /* lines fed and not read yet */
static size_t fake_input_len, fake_input_at;
static obj *fake_args;              /* a List<String>, or none yet */
static obj **fake_vars;             /* name, value, name, value... */
static size_t fake_vars_len;
static char **fake_paths;           /* sorted by bytes, as a BTreeMap */
static obj **fake_texts;
static size_t fake_files;

static void grow(void *items, size_t n, size_t size) {
    void **p = items;
    *p = realloc(*p, (n + 1) * size);
    if (!*p) out_of_memory();
}

static obj *fake_text(buf *b) { return new_string(b->data ? b->data : "", b->len); }
#endif

void writ_console_print(const obj *s) {
#ifdef WRIT_TESTS
    put(&fake_out, bytes(s), (size_t)blen(s));
    put(&fake_out, "\n", 1);
#else
    write_str(stdout, s, 1);
#endif
}

void writ_console_write(const obj *s) {
#ifdef WRIT_TESTS
    put(&fake_out, bytes(s), (size_t)blen(s));
#else
    write_str(stdout, s, 0);
    fflush(stdout);
#endif
}

void writ_console_error(const obj *s) {
#ifdef WRIT_TESTS
    put(&fake_err, bytes(s), (size_t)blen(s));
    put(&fake_err, "\n", 1);
#else
    fflush(stdout);
    write_str(stderr, s, 1);
#endif
}

/* `console.feed(text)`: its lines, as Rust's `str::lines` splits them. */
void writ_console_feed(const obj *text) {
#ifdef WRIT_TESTS
    const char *b = bytes(text);
    size_t n = (size_t)blen(text), i = 0;
    while (i < n) {
        size_t j = i;
        while (j < n && b[j] != '\n') j++;
        size_t end = j < n && j > i && b[j - 1] == '\r' ? j - 1 : j;
        grow(&fake_input, fake_input_len, sizeof(obj *));
        fake_input[fake_input_len++] = new_string(b + i, end - i);
        i = j + 1;
    }
#else
    (void)text;
#endif
}

/* `std.log`: under tests, the records as JSON lines; otherwise shown on
 * standard error by WRIT_LOG (`info,json`): level and format, info by
 * default, JSON unless standard error is a terminal. */
#ifdef WRIT_TESTS
static obj **fake_log;
static size_t fake_log_len;
#endif

void writ_log_emit(int64_t level_word, const obj *text, const obj *json) {
#ifdef WRIT_TESTS
    (void)level_word, (void)text;
    grow(&fake_log, fake_log_len, sizeof(obj *));
    writ_retain((obj *)json);
    fake_log[fake_log_len++] = (obj *)json;
#else
    int64_t level = level_word >> 1, shown = 1;
    int as_json = !isatty(2);
    const char *setting = getenv("WRIT_LOG");
    if (setting) {
        if (strstr(setting, "debug")) shown = 0;
        if (strstr(setting, "info")) shown = 1;
        if (strstr(setting, "warn")) shown = 2;
        if (strstr(setting, "error")) shown = 3;
        if (strstr(setting, "json")) as_json = 1;
        if (strstr(setting, "text")) as_json = 0;
    }
    if (level < shown) return;
    fflush(stdout);
    write_str(stderr, as_json ? json : text, 1);
#endif
}

obj *writ_log_entries(const writ_desc *list) {
#ifdef WRIT_TESTS
    obj *l = writ_list_new(list, (int64_t)fake_log_len);
    for (size_t i = 0; i < fake_log_len; i++) {
        writ_retain(fake_log[i]);
        l->slots[2 + l->slots[0]++] = (int64_t)fake_log[i];
    }
    return l;
#else
    return writ_list_new(list, 0);
#endif
}

obj *writ_console_output(void) {
#ifdef WRIT_TESTS
    return fake_text(&fake_out);
#else
    return new_string("", 0);
#endif
}

obj *writ_console_errors(void) {
#ifdef WRIT_TESTS
    return fake_text(&fake_err);
#else
    return new_string("", 0);
#endif
}

/* `Some(text)` with the descriptor given, or the static `None`. */
static obj *some_text(const writ_desc *some, obj *none, const char *b, size_t n) {
    if (!b) return none;
    return some_of(some, (int64_t)new_string(b, n));
}

obj *writ_console_read_line(const writ_desc *some, obj *none) {
#ifdef WRIT_TESTS
    if (fake_input_at == fake_input_len) return none;
    obj *fed = some_of(some, (int64_t)fake_input[fake_input_at]);
    fake_input[fake_input_at++] = NULL;
    return fed;
#endif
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
#ifdef WRIT_TESTS
    if (fake_args) {
        writ_retain(fake_args);
        return fake_args;
    }
    return writ_list_new(list, 0);
#endif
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
#ifdef WRIT_TESTS
    for (size_t i = 0; i < fake_vars_len; i += 2) {
        if (writ_str_cmp(fake_vars[i], name)) continue;
        writ_retain(fake_vars[i + 1]);
        return some_of(some, (int64_t)fake_vars[i + 1]);
    }
    return none;
#endif
    char *key = malloc((size_t)blen(name) + 1);
    if (!key) out_of_memory();
    memcpy(key, bytes(name), (size_t)blen(name));
    key[blen(name)] = 0;
    const char *value = getenv(key);
    free(key);
    return some_text(some, none, value, value ? strlen(value) : 0);
}

typedef struct { obj *name, *value; } env_pair;

static int by_name(const void *a, const void *b) {
    return (int)writ_str_cmp(((const env_pair *)a)->name, ((const env_pair *)b)->name);
}

/* `env.vars()`: the visible variables, sorted by name, as a map. */
obj *writ_env_vars(const obj *env, const writ_desc *map) {
    env_pair *pairs = NULL;
    size_t n = 0;
#ifdef WRIT_TESTS
    for (size_t i = 0; i < fake_vars_len; i += 2) {
        if (!visible(env, fake_vars[i])) continue;
        grow(&pairs, n, sizeof(env_pair));
        writ_retain(fake_vars[i]);
        writ_retain(fake_vars[i + 1]);
        pairs[n++] = (env_pair){fake_vars[i], fake_vars[i + 1]};
    }
#else
    extern char **environ;
    for (char **e = environ; e && *e; e++) {
        const char *eq = strchr(*e, '=');
        if (!eq) continue;
        obj *name = new_string(*e, (size_t)(eq - *e));
        if (!visible(env, name)) {
            writ_release(name);
            continue;
        }
        pairs = realloc(pairs, (n + 1) * sizeof(env_pair));
        if (!pairs) out_of_memory();
        pairs[n++] = (env_pair){name, new_string(eq + 1, strlen(eq + 1))};
    }
#endif
    if (n) qsort(pairs, n, sizeof(env_pair), by_name);
    obj *m = writ_map_new(map);
    for (size_t i = 0; i < n; i++) {
        m = writ_map_insert_owned(m, (int64_t)pairs[i].name, (int64_t)pairs[i].value);
        writ_release(pairs[i].name);
        writ_release(pairs[i].value);
    }
    free(pairs);
    return m;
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

/* `env.set(name, value)` and `env.set_args(args)`, for tests. */
void writ_env_set(obj *name, obj *value) {
#ifdef WRIT_TESTS
    writ_retain(value);
    for (size_t i = 0; i < fake_vars_len; i += 2) {
        if (writ_str_cmp(fake_vars[i], name)) continue;
        writ_release(fake_vars[i + 1]);
        fake_vars[i + 1] = value;
        return;
    }
    writ_retain(name);
    grow(&fake_vars, fake_vars_len + 1, sizeof(obj *));
    fake_vars[fake_vars_len++] = name;
    fake_vars[fake_vars_len++] = value;
#else
    (void)name, (void)value;
#endif
}

void writ_env_set_args(obj *args) {
#ifdef WRIT_TESTS
    writ_retain(args);
    writ_release(fake_args);
    fake_args = args;
#else
    (void)args;
#endif
}

#ifdef WRIT_TESTS
/* As `writ test`: 2024-01-01T00:00:00Z, one millisecond per reading. */
static int64_t fake_clock = 1704067200000;
#endif

int64_t writ_clock_now(void) {
#ifdef WRIT_TESTS
    return ++fake_clock;
#endif
    struct timespec t;
    clock_gettime(CLOCK_REALTIME, &t);
    return (int64_t)t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

void writ_clock_sleep(int64_t ms_word) {
    __int128 ms = 0;
    if (!small_enough(ms_word, &ms) || ms < 0) ms = ms < 0 ? 0 : (__int128)INT64_MAX;
#ifdef WRIT_TESTS
    fake_clock = ms > INT64_MAX - fake_clock ? INT64_MAX : fake_clock + (int64_t)ms;
#else
    struct timespec t = {(time_t)(ms / 1000), (long)(ms % 1000) * 1000000L};
    while (nanosleep(&t, &t) != 0 && errno == EINTR) {}
#endif
}

#ifdef WRIT_TESTS
static uint64_t rng_state = 0x5eedc10c; /* `writ test`'s seed */
#else
static uint64_t rng_state;
#endif

/* `low` and `high` are Int words, with low < high. */
static uint64_t rng_next(void) {
    rng_state ^= rng_state << 13;
    rng_state ^= rng_state >> 7;
    rng_state ^= rng_state << 17;
    return rng_state;
}

int64_t writ_random_int(int64_t low_word, int64_t high_word) {
    __int128 low, high;
    if (!small_enough(low_word, &low) || !small_enough(high_word, &high) || high <= low ||
        (low < 0 && high > (__int128)(((unsigned __int128)1 << 127) - 1) + low)) {
        fflush(stdout);
        fputs("error: `int` needs `low < high`, within 128 bits\n", stderr);
        exit(101);
    }
    if (!rng_state) {
        FILE *f = fopen("/dev/urandom", "rb");
        if (!f || fread(&rng_state, sizeof rng_state, 1, f) != 1)
            rng_state = (uint64_t)time(NULL) ^ (uint64_t)clock();
        if (f) fclose(f);
        rng_state |= 1;
    }
    unsigned __int128 range = (unsigned __int128)(high - low), drawn;
    if (range <= UINT64_MAX) {
        drawn = rng_next() % (uint64_t)range;
    } else {
        /* Two draws past 64 bits, as the interpreter's fake does. */
        unsigned __int128 hi_bits = rng_next();
        drawn = ((hi_bits << 64) | rng_next()) % range;
    }
    __int128 n = low + (__int128)drawn;
    uint32_t d[4];
    unsigned __int128 m = n < 0 ? (unsigned __int128)-n : (unsigned __int128)n;
    d[0] = (uint32_t)m, d[1] = (uint32_t)(m >> 32), d[2] = (uint32_t)(m >> 64), d[3] = (uint32_t)(m >> 96);
    return pack(n < 0, d, 4);
}

/* `code` is a small Int word (refined to 0..256). */
void writ_exit(int64_t code) {
    fflush(stdout);
    exit((int)(code >> 1));
}

void writ_main_error(int64_t kind, int64_t bits) {
    buf b = {0};
    put_value(&b, (char)kind, bits);
    fflush(stdout);
    fprintf(stderr, "error: %.*s\n", (int)b.len, b.data ? b.data : "");
    exit(1);
}

/* ------------------------------------------------------------ files */

/* An `Fs` or `Fs.Read` is its directory, relative to the working directory:
 * a string, or null for the working directory itself. Paths resolve inside
 * it as the interpreter resolves them: `..` cannot leave it, and a leading
 * `/` is ignored. */

/* The descriptors an `Fs` method builds its result with. */
typedef struct fs_types {
    const writ_desc *ok, *err, *not_found, *denied, *not_text, *io, *list;
} fs_types;

enum { NOT_TEXT = -1 };

/* `given` resolved inside `scope` (malloc'd), or NULL when it leaves it. */
static char *fs_resolve(const obj *scope, const obj *given) {
    size_t cap = (scope ? (size_t)blen(scope) : 0) + (size_t)blen(given) + 2;
    char *out = malloc(cap);
    if (!out) out_of_memory();
    size_t len = 0, floor;
    const obj *parts[2] = {scope, given};
    for (int pass = 0; pass < 2; pass++) {
        if (pass == 1) floor = len;
        const obj *p = parts[pass];
        if (!p) continue;
        const char *b = bytes(p);
        size_t n = (size_t)blen(p), i = 0;
        while (i <= n) {
            size_t j = i;
            while (j < n && b[j] != '/') j++;
            size_t k = j - i;
            if (k == 0 || (k == 1 && b[i] == '.')) {
            } else if (pass == 1 && k == 2 && b[i] == '.' && b[i + 1] == '.') {
                if (len == floor) { free(out); return NULL; }
                while (len > floor && out[len - 1] != '/') len--;
                if (len > floor) len--;
            } else {
                if (len) out[len++] = '/';
                memcpy(out + len, b + i, k);
                len += k;
            }
            i = j + 1;
        }
    }
    out[len] = 0;
    return out;
}

/* The path as the OS sees it: "." for the working directory. */
static const char *os_path(const char *p) { return *p ? p : "."; }

int64_t writ_fs_inside(const obj *scope, const obj *dir) {
    char *p = fs_resolve(scope, dir);
    free(p);
    return p != NULL;
}

obj *writ_fs_within(const obj *scope, const obj *dir) {
    char *p = fs_resolve(scope, dir);
    obj *s = new_string(p, strlen(p));
    free(p);
    return s;
}

static obj *fs_ok(const fs_types *t, int64_t payload) {
    obj *r = writ_alloc(t->ok, 1);
    r->slots[0] = payload;
    return r;
}

/* `Err(Fs.Error...)` for an errno value, as Rust's `io::ErrorKind` sorts it. */
static obj *fs_err(const fs_types *t, int code, const obj *given) {
    const writ_desc *d = t->io;
    if (code == ENOENT) d = t->not_found;
    else if (code == EACCES || code == EPERM) d = t->denied;
    else if (code == NOT_TEXT) d = t->not_text;
    obj *e = writ_alloc(d, 1);
    if (d == t->io) {
        buf m = {0};
        const char *what = strerror(code);
        put(&m, what, strlen(what));
        char s[32];
        put(&m, s, (size_t)snprintf(s, sizeof s, " (os error %d)", code));
        e->slots[0] = (int64_t)finish(&m);
    } else {
        writ_retain((obj *)given);
        e->slots[0] = (int64_t)given;
    }
    obj *r = writ_alloc(t->err, 1);
    r->slots[0] = (int64_t)e;
    return r;
}

#ifdef WRIT_TESTS
/* The fake file system: where `path` is, or would be inserted. */
static size_t fake_find(const char *path, int *found) {
    size_t lo = 0, hi = fake_files;
    while (lo < hi) {
        size_t mid = lo + (hi - lo) / 2;
        int c = strcmp(fake_paths[mid], path);
        if (c == 0) { *found = 1; return mid; }
        if (c < 0) lo = mid + 1; else hi = mid;
    }
    *found = 0;
    return lo;
}
#endif

obj *writ_fs_read_bytes(const obj *scope, const obj *given, const fs_types *t) {
    char *p = fs_resolve(scope, given);
    if (!p) return fs_err(t, EACCES, given);
#ifdef WRIT_TESTS
    int found;
    size_t at = fake_find(p, &found);
    free(p);
    if (!found) return fs_err(t, ENOENT, given);
    return fs_ok(t, (int64_t)new_bytes(bytes(fake_texts[at]), (size_t)blen(fake_texts[at])));
#endif
    int fd = open(os_path(p), O_RDONLY);
    free(p);
    if (fd < 0) return fs_err(t, errno, given);
    buf b = {0};
    char chunk[65536];
    ssize_t n;
    while ((n = read(fd, chunk, sizeof chunk)) > 0) put(&b, chunk, (size_t)n);
    int code = errno;
    close(fd);
    if (n < 0) { free(b.data); return fs_err(t, code, given); }
    obj *r = new_bytes(b.data ? b.data : "", b.len);
    free(b.data);
    return fs_ok(t, (int64_t)r);
}

obj *writ_fs_read(const obj *scope, const obj *given, const fs_types *t) {
    char *p = fs_resolve(scope, given);
    if (!p) return fs_err(t, EACCES, given);
#ifdef WRIT_TESTS
    int found;
    size_t at = fake_find(p, &found);
    free(p);
    if (!found) return fs_err(t, ENOENT, given);
    writ_retain(fake_texts[at]);
    return fs_ok(t, (int64_t)fake_texts[at]);
#endif
    int fd = open(os_path(p), O_RDONLY);
    free(p);
    if (fd < 0) return fs_err(t, errno, given);
    buf b = {0};
    char chunk[65536];
    ssize_t n;
    while ((n = read(fd, chunk, sizeof chunk)) > 0) put(&b, chunk, (size_t)n);
    int code = errno;
    close(fd);
    if (n < 0) { free(b.data); return fs_err(t, code, given); }
    if (!valid_utf8((const unsigned char *)b.data, b.len)) {
        free(b.data);
        return fs_err(t, NOT_TEXT, given);
    }
    return fs_ok(t, (int64_t)finish(&b));
}

/* Creates the directories above `path`, as `create_dir_all` does. */
static int make_parents(char *path) {
    for (char *c = path + 1; *c; c++) {
        if (*c != '/') continue;
        *c = 0;
        struct stat st;
        int code = mkdir(path, 0777) == 0 ? 0 : errno;
        if (code && stat(path, &st) == 0 && S_ISDIR(st.st_mode)) code = 0;
        *c = '/';
        if (code) return code;
    }
    return 0;
}

obj *writ_fs_write(const obj *scope, const obj *given, const obj *text, const fs_types *t) {
    char *p = fs_resolve(scope, given);
    if (!p) return fs_err(t, EACCES, given);
#ifdef WRIT_TESTS
    int found;
    size_t at = fake_find(p, &found);
    writ_retain((obj *)text);
    if (found) {
        free(p);
        writ_release(fake_texts[at]);
    } else {
        grow(&fake_paths, fake_files, sizeof(char *));
        grow(&fake_texts, fake_files, sizeof(obj *));
        memmove(&fake_paths[at + 1], &fake_paths[at], (fake_files - at) * sizeof(char *));
        memmove(&fake_texts[at + 1], &fake_texts[at], (fake_files - at) * sizeof(obj *));
        fake_paths[at] = p;
        fake_files++;
    }
    fake_texts[at] = (obj *)text;
    return fs_ok(t, 0);
#endif
    int code = make_parents(p);
    int fd = code ? -1 : open(os_path(p), O_WRONLY | O_CREAT | O_TRUNC, 0666);
    free(p);
    if (fd < 0) return fs_err(t, code ? code : errno, given);
    const char *b = bytes(text);
    size_t left = (size_t)blen(text);
    while (left > 0) {
        ssize_t n = write(fd, b, left);
        if (n < 0) { code = errno; close(fd); return fs_err(t, code, given); }
        b += n;
        left -= (size_t)n;
    }
    close(fd);
    return fs_ok(t, 0);
}

obj *writ_fs_remove(const obj *scope, const obj *given, const fs_types *t) {
    char *p = fs_resolve(scope, given);
    if (!p) return fs_err(t, EACCES, given);
#ifdef WRIT_TESTS
    int found;
    size_t at = fake_find(p, &found);
    free(p);
    if (!found) return fs_err(t, ENOENT, given);
    free(fake_paths[at]);
    writ_release(fake_texts[at]);
    fake_files--;
    memmove(&fake_paths[at], &fake_paths[at + 1], (fake_files - at) * sizeof(char *));
    memmove(&fake_texts[at], &fake_texts[at + 1], (fake_files - at) * sizeof(obj *));
    return fs_ok(t, 0);
#endif
    int failed = unlink(os_path(p));
    free(p);
    return failed ? fs_err(t, errno, given) : fs_ok(t, 0);
}

static int by_bytes(const void *a, const void *b) {
    return (int)writ_str_cmp(*(obj *const *)a, *(obj *const *)b);
}

obj *writ_fs_list(const obj *scope, const obj *given, const fs_types *t) {
    char *p = fs_resolve(scope, given);
    if (!p) return fs_err(t, EACCES, given);
#ifdef WRIT_TESTS
    /* The first part of each path under p, in path order, repeats dropped. */
    size_t plen = strlen(p);
    obj *names = writ_list_new(t->list, 0);
    obj *last = NULL;
    for (size_t i = 0; i < fake_files; i++) {
        const char *k = fake_paths[i];
        if (plen && (strncmp(k, p, plen) || k[plen] != '/')) continue;
        const char *rest = plen ? k + plen + 1 : k;
        size_t n = strcspn(rest, "/");
        if (last && (size_t)blen(last) == n && !memcmp(bytes(last), rest, n)) continue;
        last = new_string(rest, n);
        names = writ_list_push_owned(names, (int64_t)last);
        writ_release(last);
    }
    free(p);
    if (names->slots[0] == 0 && plen) {
        writ_release(names);
        return fs_err(t, ENOENT, given);
    }
    return fs_ok(t, (int64_t)names);
#endif
    DIR *d = opendir(os_path(p));
    free(p);
    if (!d) return fs_err(t, errno, given);
    obj *l = writ_list_new(t->list, 0);
    struct dirent *e;
    while ((e = readdir(d))) {
        if (!strcmp(e->d_name, ".") || !strcmp(e->d_name, "..")) continue;
        l = writ_list_push_owned(l, 0);
        l->slots[2 + l->slots[0] - 1] = (int64_t)new_string(e->d_name, strlen(e->d_name));
    }
    closedir(d);
    qsort(&l->slots[2], (size_t)l->slots[0], sizeof(int64_t), by_bytes);
    return fs_ok(t, (int64_t)l);
}

/* ------------------------------------------------------------ network */

/* `Net.get` and `Net.post`, as `writ run` does them (src/net.rs): plain
 * `http://`, one request per connection, one deadline for all of it. Tests
 * answer from stubs instead. */

/* The descriptors a `Net` result is built with. */
typedef struct net_types {
    const writ_desc *ok, *err, *response, *timeout, *unreachable, *invalid_url, *not_text;
} net_types;

static obj *net_error(const net_types *t, const writ_desc *d, obj *field) {
    obj *e = d == t->timeout || d == t->not_text ? (obj *)0 : writ_alloc(d, 1);
    if (e) e->slots[0] = (int64_t)field;
    obj *r = writ_alloc(t->err, 1);
    if (!e) {
        /* A unit variant: a static object is not available here, so build one. */
        e = writ_alloc(d, 0);
    }
    r->slots[0] = (int64_t)e;
    return r;
}

__attribute__((unused)) static obj *net_unreachable(const net_types *t, const char *message) {
    return net_error(t, t->unreachable, new_string(message, strlen(message)));
}

__attribute__((unused)) static obj *net_response(const net_types *t, int64_t status, obj *body) {
    obj *resp = writ_alloc(t->response, 2);
    resp->slots[0] = status << 1;
    resp->slots[1] = (int64_t)body;
    obj *r = writ_alloc(t->ok, 1);
    r->slots[0] = (int64_t)resp;
    return r;
}

#ifdef WRIT_TESTS
static obj **net_stubs; /* url, response, url, response... */
static size_t net_stubs_len;

void writ_net_stub(obj *url, obj *response) {
    for (size_t i = 0; i < net_stubs_len; i += 2) {
        if (writ_str_cmp(net_stubs[i], url)) continue;
        writ_retain(response);
        writ_release(net_stubs[i + 1]);
        net_stubs[i + 1] = response;
        return;
    }
    writ_retain(url);
    writ_retain(response);
    grow(&net_stubs, net_stubs_len + 1, sizeof(obj *));
    net_stubs[net_stubs_len++] = url;
    net_stubs[net_stubs_len++] = response;
}

obj *writ_net_request(const obj *url, const obj *body, int64_t timeout, const net_types *t) {
    (void)body, (void)timeout;
    for (size_t i = 0; i < net_stubs_len; i += 2) {
        if (writ_str_cmp(net_stubs[i], url)) continue;
        writ_retain(net_stubs[i + 1]);
        obj *r = writ_alloc(t->ok, 1);
        r->slots[0] = (int64_t)net_stubs[i + 1];
        return r;
    }
    buf m = {0};
    put(&m, "no response stubbed for ", 24);
    put(&m, bytes(url), (size_t)blen(url));
    return net_error(t, t->unreachable, finish(&m));
}
#else
void writ_net_stub(obj *url, obj *response) { (void)url, (void)response; }

static int64_t now_ms(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (int64_t)ts.tv_sec * 1000 + ts.tv_nsec / 1000000;
}

/* An OS error as Rust prints an `io::Error`. */
static obj *os_message(int code) {
    buf m = {0};
    const char *what = strerror(code);
    put(&m, what, strlen(what));
    char s[32];
    put(&m, s, (size_t)snprintf(s, sizeof s, " (os error %d)", code));
    return finish(&m);
}

typedef struct conn {
    int fd;
    int64_t deadline;
    char buf[8192];
    size_t len, at;
} conn;

/* Waits until fd is ready for `events` or the deadline passes: 1, 0 on
 * timeout, -1 on error (errno set). */
static int wait_for(int fd, short events, int64_t deadline) {
    int64_t left = deadline - now_ms();
    if (left <= 0) return 0;
    struct pollfd p = {fd, events, 0};
    int r;
    while ((r = poll(&p, 1, (int)left)) < 0 && errno == EINTR) {}
    return r;
}

/* The next byte, or -1 at the end, -2 on timeout, -3 on error. */
static int next_byte(conn *c) {
    if (c->at == c->len) {
        int w = wait_for(c->fd, POLLIN, c->deadline);
        if (w == 0) return -2;
        if (w < 0) return -3;
        ssize_t n = recv(c->fd, c->buf, sizeof c->buf, 0);
        if (n < 0) return -3;
        if (n == 0) return -1;
        c->len = (size_t)n;
        c->at = 0;
    }
    return (unsigned char)c->buf[c->at++];
}

/* A line without its "\r\n" into `line`: 0, or a next_byte error. */
static int read_line(conn *c, buf *line) {
    line->len = 0;
    for (;;) {
        int b = next_byte(c);
        if (b == -1) return line->len ? 0 : -1;
        if (b < 0) return b;
        if (b == '\n') break;
        char ch = (char)b;
        put(line, &ch, 1);
    }
    if (line->len && line->data[line->len - 1] == '\r') line->len--;
    return 0;
}

static int read_exact(conn *c, buf *out, size_t n) {
    for (size_t i = 0; i < n; i++) {
        int b = next_byte(c);
        if (b == -1) return -4;
        if (b < 0) return b;
        char ch = (char)b;
        put(out, &ch, 1);
    }
    return 0;
}

static obj *net_failure(const net_types *t, int code) {
    if (code == -2) return net_error(t, t->timeout, NULL);
    if (code == -4) return net_unreachable(t, "failed to fill whole buffer");
    return net_error(t, t->unreachable, os_message(errno));
}

obj *writ_net_request(const obj *url_obj, const obj *body, int64_t timeout, const net_types *t) {
    int64_t deadline = now_ms() + (timeout >> 1);
    char *url = malloc((size_t)blen(url_obj) + 1);
    if (!url) out_of_memory();
    memcpy(url, bytes(url_obj), (size_t)blen(url_obj));
    url[blen(url_obj)] = 0;
    obj *result = NULL;
    if (!strncmp(url, "https://", 8)) {
        result = net_unreachable(t, "https:// needs TLS, which `writ run` does not have yet");
    } else if (strncmp(url, "http://", 7)) {
        writ_retain((obj *)url_obj);
        result = net_error(t, t->invalid_url, (obj *)url_obj);
    }
    if (result) {
        free(url);
        return result;
    }
    /* authority, then the target up to a fragment */
    char *rest = url + 7;
    size_t alen = strcspn(rest, "/?");
    char *authority = strndup(rest, alen);
    char *target = strndup(rest + alen, strcspn(rest + alen, "#"));
    if (!*target || *target == '?') {
        free(target);
        target = strdup("/");
    }
    char host[256] = {0};
    long port = 80;
    int bad = 0;
    char *colon = NULL;
    if (authority[0] == '[') {
        char *end = strchr(authority, ']');
        if (!end) bad = 1;
        else {
            snprintf(host, sizeof host, "%.*s", (int)(end - authority - 1), authority + 1);
            if (end[1] == ':') colon = end + 1;
            else if (end[1]) bad = 1;
        }
    } else {
        colon = strrchr(authority, ':');
        snprintf(host, sizeof host, "%.*s", (int)(colon ? colon - authority : (long)strlen(authority)), authority);
    }
    if (colon) {
        char *end;
        port = strtol(colon + 1, &end, 10);
        if (!colon[1] || *end || port < 0 || port > 65535) bad = 1;
    }
    if (!*host || strpbrk(host, "@ ")) bad = 1;
    if (bad) {
        free(url), free(authority), free(target);
        writ_retain((obj *)url_obj);
        return net_error(t, t->invalid_url, (obj *)url_obj);
    }
    char port_text[8];
    snprintf(port_text, sizeof port_text, "%ld", port);
    struct addrinfo hints = {0}, *addrs = NULL;
    hints.ai_socktype = SOCK_STREAM;
    int g = getaddrinfo(host, port_text, &hints, &addrs);
    if (g) {
        buf m = {0};
        const char *pre = "failed to lookup address information: ";
        put(&m, pre, strlen(pre));
        put(&m, gai_strerror(g), strlen(gai_strerror(g)));
        free(url), free(authority), free(target);
        return net_error(t, t->unreachable, finish(&m));
    }
    int fd = -1, code = 0;
    for (struct addrinfo *a = addrs; a && fd < 0; a = a->ai_next) {
        if (now_ms() >= deadline) { code = -2; break; }
        fd = socket(a->ai_family, a->ai_socktype, a->ai_protocol);
        if (fd < 0) { code = errno; continue; }
        fcntl(fd, F_SETFL, fcntl(fd, F_GETFL) | O_NONBLOCK);
        if (connect(fd, a->ai_addr, a->ai_addrlen) == 0) break;
        if (errno == EINPROGRESS) {
            int w = wait_for(fd, POLLOUT, deadline);
            int err = 0;
            socklen_t len = sizeof err;
            if (w > 0 && getsockopt(fd, SOL_SOCKET, SO_ERROR, &err, &len) == 0 && !err) break;
            code = w == 0 ? -2 : (err ? err : errno);
        } else {
            code = errno;
        }
        close(fd);
        fd = -1;
    }
    freeaddrinfo(addrs);
    if (fd < 0) {
        free(url), free(authority), free(target);
        if (code == -2) return net_error(t, t->timeout, NULL);
        return net_error(t, t->unreachable, os_message(code ? code : ECONNREFUSED));
    }
    buf req = {0};
    char line[512];
    put(&req, line, (size_t)snprintf(line, sizeof line, "%s %s HTTP/1.1\r\nHost: %s\r\n",
                                     body ? "POST" : "GET", target, authority));
    const char *fixed = "User-Agent: writ\r\nAccept: */*\r\nConnection: close\r\n";
    put(&req, fixed, strlen(fixed));
    if (body) {
        put(&req, line, (size_t)snprintf(line, sizeof line,
                                         "Content-Type: text/plain; charset=utf-8\r\nContent-Length: %lld\r\n",
                                         (long long)blen(body)));
    }
    put(&req, "\r\n", 2);
    if (body) put(&req, bytes(body), (size_t)blen(body));
    free(url), free(authority), free(target);
    size_t sent = 0;
    while (sent < req.len) {
        int w = wait_for(fd, POLLOUT, deadline);
        if (w <= 0) {
            free(req.data);
            close(fd);
            return w == 0 ? net_error(t, t->timeout, NULL) : net_error(t, t->unreachable, os_message(errno));
        }
        ssize_t n = send(fd, req.data + sent, req.len - sent, 0);
        if (n < 0) {
            int e = errno;
            free(req.data);
            close(fd);
            return net_error(t, t->unreachable, os_message(e));
        }
        sent += (size_t)n;
    }
    free(req.data);
    conn *c = malloc(sizeof *c);
    if (!c) out_of_memory();
    c->fd = fd, c->deadline = deadline, c->len = 0, c->at = 0;
    buf text = {0}, payload = {0};
    int r = read_line(c, &text);
    long status = 0;
    if (r == 0) {
        put(&text, "", 1);
        char *sp = strchr(text.data, ' ');
        status = sp ? strtol(sp + 1, NULL, 10) : 0;
        if (status < 100 || status >= 600) {
            buf m = {0};
            put(&m, "not an HTTP response: ", 22);
            put(&m, text.data, strlen(text.data));
            free(text.data), free(c), close(fd);
            return net_error(t, t->unreachable, finish(&m));
        }
    }
    long length = -1;
    int chunked = 0;
    while (r == 0) {
        r = read_line(c, &text);
        if (r == -1) { r = 0; break; }
        if (r || text.len == 0) break;
        put(&text, "", 1);
        char *colon2 = strchr(text.data, ':');
        if (!colon2) continue;
        *colon2 = 0;
        char *value = colon2 + 1;
        while (*value == ' ' || *value == '\t') value++;
        if (!strcasecmp(text.data, "content-length")) length = strtol(value, NULL, 10);
        if (!strcasecmp(text.data, "transfer-encoding") && !strncasecmp(value, "chunked", 7)) chunked = 1;
    }
    if (r == 0 && chunked) {
        for (;;) {
            if ((r = read_line(c, &text))) break;
            put(&text, "", 1);
            char *end;
            long size = strtol(text.data, &end, 16);
            if (end == text.data) {
                free(text.data), free(payload.data), free(c), close(fd);
                return net_unreachable(t, "a broken chunked body");
            }
            if (size == 0) break;
            if ((r = read_exact(c, &payload, (size_t)size))) break;
            if ((r = read_line(c, &text))) break;
        }
    } else if (r == 0 && length >= 0) {
        r = read_exact(c, &payload, (size_t)length);
    } else if (r == 0) {
        int b;
        while ((b = next_byte(c)) >= 0) {
            char ch = (char)b;
            put(&payload, &ch, 1);
        }
        r = b == -1 ? 0 : b;
    }
    free(text.data);
    free(c);
    close(fd);
    if (r) {
        free(payload.data);
        return net_failure(t, r);
    }
    obj *body_bytes = new_bytes(payload.data ? payload.data : "", payload.len);
    free(payload.data);
    return net_response(t, status, body_bytes);
}
#endif

/* ------------------------------------------------------------ sockets */

/* `std.net` DNS lookups and TCP client streams (D281), as the interpreter
 * has them (src/sockets.rs). Each primitive returns a `std.net::Raw`: code
 * 0 done, 1 timed out, 2 failed with a message, 3 closed; a connection
 * number; bytes. Addresses are encoded as a length byte (4 or 16) and the
 * address. Tests talk to scripted peers and stubbed names instead. Kept
 * apart from the HTTP client and the listening server. */

static obj *sock_raw(const writ_desc *raw, int64_t code, int64_t id, const char *b, size_t n, const char *message) {
    obj *r = writ_alloc(raw, 4);
    r->slots[0] = code << 1;
    r->slots[1] = id << 1;
    r->slots[2] = (int64_t)new_bytes(b ? b : "", n);
    r->slots[3] = (int64_t)new_string(message ? message : "", message ? strlen(message) : 0);
    return r;
}

static obj *sock_code(const writ_desc *raw, int64_t code) { return sock_raw(raw, code, 0, NULL, 0, NULL); }

/* A small Int word as a C integer; a big one (never a valid port, id or
 * time here) as the largest. */
static int64_t sock_int(int64_t w) { return IS_BIG(w) ? INT64_MAX : w >> 1; }

static char *sock_c_string(const obj *s) {
    char *c = malloc((size_t)blen(s) + 1);
    if (!c) out_of_memory();
    memcpy(c, bytes(s), (size_t)blen(s));
    c[blen(s)] = 0;
    return c;
}

#ifdef WRIT_TESTS
typedef struct sock_peer {
    char *host;          /* NULL once connected to */
    int64_t port;
    buf incoming, sent;
    size_t at;
    int open;
} sock_peer;

static sock_peer *sock_peers; /* scripted, in order; a connection's number is its index + 1 */
static size_t sock_peers_len;
static char **sock_names;     /* host, encoded addresses, host... (as buf data) */
static buf *sock_found;
static size_t sock_names_len;

static sock_peer *sock_find(int64_t id_word) {
    int64_t id = sock_int(id_word);
    if (id < 1 || (size_t)id > sock_peers_len || sock_peers[id - 1].host) return NULL;
    return &sock_peers[id - 1];
}

void writ_net_script(const obj *host, int64_t port, const obj *incoming) {
    grow(&sock_peers, sock_peers_len, sizeof(sock_peer));
    sock_peer *p = &sock_peers[sock_peers_len++];
    memset(p, 0, sizeof *p);
    p->host = sock_c_string(host);
    p->port = sock_int(port);
    put(&p->incoming, bytes(incoming), (size_t)blen(incoming));
}

void writ_net_stub_lookup(const obj *host, const obj *found) {
    char *h = sock_c_string(host);
    for (size_t i = 0; i < sock_names_len; i++) {
        if (strcmp(sock_names[i], h)) continue;
        free(h);
        sock_found[i].len = 0;
        put(&sock_found[i], bytes(found), (size_t)blen(found));
        return;
    }
    grow(&sock_names, sock_names_len, sizeof(char *));
    grow(&sock_found, sock_names_len, sizeof(buf));
    sock_names[sock_names_len] = h;
    memset(&sock_found[sock_names_len], 0, sizeof(buf));
    put(&sock_found[sock_names_len++], bytes(found), (size_t)blen(found));
}

obj *writ_net_lookup(const obj *host, const writ_desc *raw) {
    char *h = sock_c_string(host);
    for (size_t i = 0; i < sock_names_len; i++) {
        if (strcmp(sock_names[i], h)) continue;
        free(h);
        return sock_raw(raw, 0, 0, sock_found[i].data, sock_found[i].len, NULL);
    }
    buf m = {0};
    put(&m, "no address stubbed for ", 23);
    put(&m, h, strlen(h));
    put(&m, "", 1);
    obj *r = sock_raw(raw, 2, 0, NULL, 0, m.data);
    free(m.data), free(h);
    return r;
}

obj *writ_net_open(const obj *host, int64_t port, int64_t timeout, const writ_desc *raw) {
    (void)timeout;
    char *h = sock_c_string(host);
    for (size_t i = 0; i < sock_peers_len; i++) {
        if (!sock_peers[i].host || strcmp(sock_peers[i].host, h) || sock_peers[i].port != sock_int(port)) continue;
        free(sock_peers[i].host);
        sock_peers[i].host = NULL;
        sock_peers[i].open = 1;
        free(h);
        return sock_raw(raw, 0, (int64_t)i + 1, NULL, 0, NULL);
    }
    char m[512];
    snprintf(m, sizeof m, "no peer scripted for %s port %lld", h, (long long)sock_int(port));
    free(h);
    return sock_raw(raw, 2, 0, NULL, 0, m);
}

obj *writ_net_transmit(int64_t id, const obj *b, int64_t timeout, const writ_desc *raw) {
    (void)timeout;
    sock_peer *p = sock_find(id);
    if (!p || !p->open) return sock_code(raw, 3);
    put(&p->sent, bytes(b), (size_t)blen(b));
    return sock_code(raw, 0);
}

obj *writ_net_take(int64_t id, int64_t max_word, int64_t timeout, const writ_desc *raw) {
    (void)timeout;
    sock_peer *p = sock_find(id);
    if (!p || !p->open || p->at == p->incoming.len) return sock_code(raw, 3);
    size_t max = (size_t)sock_int(max_word), left = p->incoming.len - p->at;
    if (max > 1 << 20) max = 1 << 20;
    size_t n = max < left ? max : left;
    obj *r = sock_raw(raw, 0, sock_int(id), p->incoming.data + p->at, n, NULL);
    p->at += n;
    return r;
}

void writ_net_shut(int64_t id) {
    sock_peer *p = sock_find(id);
    if (p) p->open = 0;
}

obj *writ_net_sent(int64_t id, const writ_desc *raw) {
    sock_peer *p = sock_find(id);
    return sock_raw(raw, 0, sock_int(id), p ? p->sent.data : NULL, p ? p->sent.len : 0, NULL);
}
#else
void writ_net_script(const obj *host, int64_t port, const obj *incoming) { (void)host, (void)port, (void)incoming; }
void writ_net_stub_lookup(const obj *host, const obj *found) { (void)host, (void)found; }

static int *sock_fds; /* by connection number - 1; -1 once closed */
static size_t sock_fds_len;

static int sock_fd(int64_t id_word) {
    int64_t id = sock_int(id_word);
    if (id < 1 || (size_t)id > sock_fds_len) return -1;
    return sock_fds[id - 1];
}

/* A getaddrinfo failure as Rust words it. */
static obj *sock_lookup_failed(const writ_desc *raw, int g) {
    char m[512];
    snprintf(m, sizeof m, "failed to lookup address information: %s", gai_strerror(g));
    return sock_raw(raw, 2, 0, NULL, 0, m);
}

static obj *sock_os_failed(const writ_desc *raw, int code) {
    obj *m = os_message(code);
    char *c = sock_c_string(m);
    writ_release(m);
    obj *r = sock_raw(raw, 2, 0, NULL, 0, c);
    free(c);
    return r;
}

obj *writ_net_lookup(const obj *host, const writ_desc *raw) {
    char *h = sock_c_string(host);
    struct addrinfo hints = {0}, *addrs = NULL;
    hints.ai_socktype = SOCK_STREAM;
    int g = getaddrinfo(h, NULL, &hints, &addrs);
    free(h);
    if (g) return sock_lookup_failed(raw, g);
    buf out = {0};
    for (struct addrinfo *a = addrs; a; a = a->ai_next) {
        unsigned char entry[17];
        size_t n;
        if (a->ai_family == AF_INET) {
            entry[0] = 4;
            memcpy(entry + 1, &((struct sockaddr_in *)a->ai_addr)->sin_addr, 4);
        } else if (a->ai_family == AF_INET6) {
            entry[0] = 16;
            memcpy(entry + 1, &((struct sockaddr_in6 *)a->ai_addr)->sin6_addr, 16);
        } else {
            continue;
        }
        n = (size_t)entry[0] + 1;
        int seen = 0;
        for (size_t at = 0; at < out.len && !seen; at += (size_t)(unsigned char)out.data[at] + 1) {
            seen = !memcmp(out.data + at, entry, n) && (size_t)(unsigned char)out.data[at] + 1 == n;
        }
        if (!seen) put(&out, (const char *)entry, n);
    }
    freeaddrinfo(addrs);
    obj *r = sock_raw(raw, 0, 0, out.data, out.len, NULL);
    free(out.data);
    return r;
}

obj *writ_net_open(const obj *host, int64_t port_word, int64_t timeout, const writ_desc *raw) {
    int64_t ms = sock_int(timeout);
    int64_t deadline = ms > INT64_MAX / 2 ? INT64_MAX / 2 : now_ms() + ms;
    char *h = sock_c_string(host);
    char port[24];
    snprintf(port, sizeof port, "%lld", (long long)sock_int(port_word));
    struct addrinfo hints = {0}, *addrs = NULL;
    hints.ai_socktype = SOCK_STREAM;
    int g = getaddrinfo(h, port, &hints, &addrs);
    if (g) {
        free(h);
        return sock_lookup_failed(raw, g);
    }
    int fd = -1, code = 0;
    for (struct addrinfo *a = addrs; a && fd < 0; a = a->ai_next) {
        if (now_ms() >= deadline) { code = -2; break; }
        fd = socket(a->ai_family, a->ai_socktype, a->ai_protocol);
        if (fd < 0) { code = errno; continue; }
        fcntl(fd, F_SETFL, fcntl(fd, F_GETFL) | O_NONBLOCK);
        if (connect(fd, a->ai_addr, a->ai_addrlen) == 0) break;
        if (errno == EINPROGRESS) {
            int w = wait_for(fd, POLLOUT, deadline);
            int err = 0;
            socklen_t len = sizeof err;
            if (w > 0 && getsockopt(fd, SOL_SOCKET, SO_ERROR, &err, &len) == 0 && !err) break;
            code = w == 0 ? -2 : (err ? err : errno);
        } else {
            code = errno;
        }
        close(fd);
        fd = -1;
    }
    freeaddrinfo(addrs);
    if (fd < 0) {
        obj *r;
        if (code == -2) r = sock_code(raw, 1);
        else if (code) r = sock_os_failed(raw, code);
        else {
            char m[512];
            snprintf(m, sizeof m, "no addresses found for %s", h);
            r = sock_raw(raw, 2, 0, NULL, 0, m);
        }
        free(h);
        return r;
    }
    free(h);
    int one = 1;
    setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &one, sizeof one);
#ifdef SO_NOSIGPIPE
    setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &one, sizeof one);
#endif
    sock_fds = realloc(sock_fds, (sock_fds_len + 1) * sizeof(int));
    if (!sock_fds) out_of_memory();
    sock_fds[sock_fds_len++] = fd;
    return sock_raw(raw, 0, (int64_t)sock_fds_len, NULL, 0, NULL);
}

obj *writ_net_transmit(int64_t id, const obj *b, int64_t timeout, const writ_desc *raw) {
    int fd = sock_fd(id);
    if (fd < 0) return sock_code(raw, 3);
    int64_t ms = sock_int(timeout);
    int64_t deadline = ms > INT64_MAX / 2 ? INT64_MAX / 2 : now_ms() + ms;
    size_t sent = 0, n = (size_t)blen(b);
    while (sent < n) {
        int w = wait_for(fd, POLLOUT, deadline);
        if (w == 0) return sock_code(raw, 1);
        if (w < 0) return sock_os_failed(raw, errno);
#ifdef MSG_NOSIGNAL
        ssize_t k = send(fd, bytes(b) + sent, n - sent, MSG_NOSIGNAL);
#else
        ssize_t k = send(fd, bytes(b) + sent, n - sent, 0);
#endif
        if (k < 0) {
            if (errno == EAGAIN || errno == EINTR) continue;
            return sock_os_failed(raw, errno);
        }
        sent += (size_t)k;
    }
    return sock_code(raw, 0);
}

obj *writ_net_take(int64_t id, int64_t max_word, int64_t timeout, const writ_desc *raw) {
    int fd = sock_fd(id);
    if (fd < 0) return sock_code(raw, 3);
    int64_t ms = sock_int(timeout);
    int64_t deadline = ms > INT64_MAX / 2 ? INT64_MAX / 2 : now_ms() + ms;
    size_t max = (size_t)sock_int(max_word);
    if (max > 1 << 20) max = 1 << 20;
    if (max < 1) max = 1;
    char *data = malloc(max);
    if (!data) out_of_memory();
    for (;;) {
        int w = wait_for(fd, POLLIN, deadline);
        if (w == 0) { free(data); return sock_code(raw, 1); }
        if (w < 0) { free(data); return sock_os_failed(raw, errno); }
        ssize_t k = recv(fd, data, max, 0);
        if (k < 0 && (errno == EAGAIN || errno == EINTR)) continue;
        obj *r = k < 0 ? sock_os_failed(raw, errno)
               : k == 0 ? sock_code(raw, 3)
               : sock_raw(raw, 0, sock_int(id), data, (size_t)k, NULL);
        free(data);
        return r;
    }
}

void writ_net_shut(int64_t id) {
    int fd = sock_fd(id);
    if (fd < 0) return;
    close(fd);
    sock_fds[sock_int(id) - 1] = -1;
}

obj *writ_net_sent(int64_t id, const writ_desc *raw) { return sock_raw(raw, 0, sock_int(id), NULL, 0, NULL); }
#endif

/* ------------------------------------------------------------ processes */

/* `std.process`: programs run with fork and exec, or under tests the
 * outputs stubbed per program name. The result is a `Raw` record: kind
 * (0 ran, 1 not found, 2 timed out, 3 failed), status, stdout, stderr,
 * message. */
#ifdef WRIT_TESTS
static obj **process_names, **process_outputs;
static size_t process_stubs;
#endif

void writ_process_stub(obj *program, obj *output) {
#ifdef WRIT_TESTS
    for (size_t i = 0; i < process_stubs; i++) {
        if (writ_str_cmp(process_names[i], program)) continue;
        writ_retain(output);
        writ_release(process_outputs[i]);
        process_outputs[i] = output;
        return;
    }
    grow(&process_names, process_stubs, sizeof(obj *));
    grow(&process_outputs, process_stubs, sizeof(obj *));
    writ_retain(program);
    writ_retain(output);
    process_names[process_stubs] = program;
    process_outputs[process_stubs++] = output;
#else
    (void)program, (void)output;
#endif
}

static obj *process_raw(const writ_desc *raw, int64_t kind, int64_t status, obj *out, obj *err, obj *message) {
    obj *r = writ_alloc(raw, 5);
    r->slots[0] = kind << 1;
    r->slots[1] = status << 1;
    r->slots[2] = (int64_t)out;
    r->slots[3] = (int64_t)err;
    r->slots[4] = (int64_t)message;
    return r;
}

#ifndef WRIT_TESTS
static char *c_string(const obj *s) {
    char *c = malloc((size_t)blen(s) + 1);
    if (!c) out_of_memory();
    memcpy(c, bytes(s), (size_t)blen(s));
    c[blen(s)] = 0;
    return c;
}

static obj *process_failed(const writ_desc *raw, int code) {
    const char *why = strerror(code);
    return process_raw(raw, 3, 0, new_bytes("", 0), new_bytes("", 0), new_string(why, strlen(why)));
}
#endif

obj *writ_process_spawn(const obj *cap, const obj *program, const obj *args, const obj *env, const obj *dir,
                        const obj *in, int64_t timeout_word, const writ_desc *raw) {
    if (!visible(cap, program)) return process_raw(raw, 4, 0, new_bytes("", 0), new_bytes("", 0), new_string("", 0));
#ifdef WRIT_TESTS
    (void)args, (void)env, (void)dir, (void)in, (void)timeout_word;
    for (size_t i = 0; i < process_stubs; i++) {
        if (writ_str_cmp(process_names[i], program)) continue;
        obj *o = process_outputs[i];
        writ_retain((obj *)o->slots[1]);
        writ_retain((obj *)o->slots[2]);
        return process_raw(raw, 0, o->slots[0] >> 1, (obj *)o->slots[1], (obj *)o->slots[2], new_string("", 0));
    }
    return process_raw(raw, 1, 0, new_bytes("", 0), new_bytes("", 0), new_string("", 0));
#else
    int64_t n = args->slots[0];
    char **argv = calloc((size_t)n + 2, sizeof(char *));
    if (!argv) out_of_memory();
    argv[0] = c_string(program);
    for (int64_t i = 0; i < n; i++) argv[i + 1] = c_string((const obj *)args->slots[2 + i]);
    int to_child[2], from_out[2], from_err[2], failed[2];
    if (pipe(to_child) || pipe(from_out) || pipe(from_err) || pipe(failed)) {
        int code = errno;
        for (int64_t i = 0; i <= n; i++) free(argv[i]);
        free(argv);
        return process_failed(raw, code);
    }
    fcntl(failed[1], F_SETFD, FD_CLOEXEC);
    fflush(stdout);
    pid_t pid = fork();
    if (pid == 0) {
        dup2(to_child[0], 0);
        dup2(from_out[1], 1);
        dup2(from_err[1], 2);
        close(to_child[1]), close(from_out[0]), close(from_err[0]), close(failed[0]);
        for (int64_t i = 0; i < env->slots[0]; i++) putenv(c_string((const obj *)env->slots[2 + i]));
        if (blen(dir) > 0 && chdir(c_string(dir)) != 0) {
            int code = errno;
            (void)!write(failed[1], &code, sizeof code);
            _exit(127);
        }
        execvp(argv[0], argv);
        int code = errno;
        (void)!write(failed[1], &code, sizeof code);
        _exit(127);
    }
    int fork_error = errno;
    close(to_child[0]), close(from_out[1]), close(from_err[1]), close(failed[1]);
    for (int64_t i = 0; i <= n; i++) free(argv[i]);
    free(argv);
    if (pid < 0) {
        close(to_child[1]), close(from_out[0]), close(from_err[0]), close(failed[0]);
        return process_failed(raw, fork_error);
    }
    int code = 0;
    ssize_t got = read(failed[0], &code, sizeof code);
    close(failed[0]);
    if (got == (ssize_t)sizeof code) {
        close(to_child[1]), close(from_out[0]), close(from_err[0]);
        waitpid(pid, NULL, 0);
        if (code == ENOENT) return process_raw(raw, 1, 0, new_bytes("", 0), new_bytes("", 0), new_string("", 0));
        return process_failed(raw, code);
    }
    fcntl(to_child[1], F_SETFL, O_NONBLOCK);
    buf out = {0}, err = {0};
    size_t written = 0, total = (size_t)blen(in);
    if (total == 0) close(to_child[1]), to_child[1] = -1;
    int64_t deadline = now_ms() + (timeout_word >> 1);
    int open_out = 1, open_err = 1, timed_out = 0;
    char chunk[65536];
    while (open_out || open_err) {
        struct pollfd fds[3] = {{open_out ? from_out[0] : -1, POLLIN, 0},
                                {open_err ? from_err[0] : -1, POLLIN, 0},
                                {to_child[1], POLLOUT, 0}};
        int64_t left = deadline - now_ms();
        if (left <= 0) {
            timed_out = 1;
            break;
        }
        if (poll(fds, 3, (int)(left > 1000 ? 1000 : left)) < 0 && errno != EINTR) break;
        if (fds[2].fd >= 0 && (fds[2].revents & (POLLOUT | POLLERR | POLLHUP))) {
            ssize_t k = write(to_child[1], bytes(in) + written, total - written);
            if (k > 0) written += (size_t)k;
            if (k < 0 || written == total) close(to_child[1]), to_child[1] = -1;
        }
        for (int s = 0; s < 2; s++) {
            if (fds[s].fd < 0 || !(fds[s].revents & (POLLIN | POLLHUP | POLLERR))) continue;
            ssize_t k = read(fds[s].fd, chunk, sizeof chunk);
            if (k > 0) put(s == 0 ? &out : &err, chunk, (size_t)k);
            else if (s == 0) open_out = 0;
            else open_err = 0;
        }
    }
    if (to_child[1] >= 0) close(to_child[1]);
    close(from_out[0]), close(from_err[0]);
    int status = 0;
    if (timed_out) kill(pid, SIGKILL);
    waitpid(pid, &status, 0);
    obj *o = new_bytes(out.data ? out.data : "", out.len), *e = new_bytes(err.data ? err.data : "", err.len);
    free(out.data), free(err.data);
    if (timed_out) return process_raw(raw, 2, 0, o, e, new_string("", 0));
    int64_t exit_code = WIFEXITED(status) ? WEXITSTATUS(status) : 128 + WTERMSIG(status);
    return process_raw(raw, 0, exit_code, o, e, new_string("", 0));
#endif
}

/* ------------------------------------------------------------ listening */

/* `Net.Listen`: under tests, injected requests and recorded replies;
 * otherwise one listening socket per port and the open connections. */
#ifdef WRIT_TESTS
static obj **listen_queue, **listen_replies;
static size_t listen_queued, listen_taken, listen_replied;
#else
static int listen_ports[64], listen_fds[64], listen_open;

/* Open connections, read without blocking: `accept` hands the program the next complete request
 * from any of them, so a slow or idle client never holds up the others (an event loop over poll). */
#define MAX_CONNS 4096
typedef struct served {
    int fd, port; /* fd is -1 for a free slot */
    buf in;       /* bytes read and not yet handed over */
    size_t taken; /* bytes of `in` that belong to the request being answered */
    obj *peer;
    time_t last;  /* last activity, for the idle timeout */
    int busy;     /* handed to the program, awaiting its reply */
    int closing;  /* the request asked to close the connection */
} served;
static served conns[MAX_CONNS];
static int conns_top; /* slots below this may be in use */
#endif

/* The Content-Length a request head declares, 0 if none. */
__attribute__((unused)) static size_t content_length(const char *head, size_t n) {
    const char *key = "content-length:";
    size_t k = strlen(key);
    for (size_t i = 0; i + k <= n; i++) {
        if ((i == 0 || head[i - 1] == '\n') && strncasecmp(head + i, key, k) == 0) {
            size_t j = i + k, v = 0;
            while (j < n && head[j] == ' ') j++;
            while (j < n && head[j] >= '0' && head[j] <= '9') v = v * 10 + (size_t)(head[j++] - '0');
            return v;
        }
    }
    return 0;
}

/* host:port as Rust's SocketAddr prints it: IPv4-mapped addresses as IPv4. */
__attribute__((unused)) static obj *peer_text(const struct sockaddr_in6 *a) {
    char host[INET6_ADDRSTRLEN], text[INET6_ADDRSTRLEN + 16];
    int n;
    if (IN6_IS_ADDR_V4MAPPED(&a->sin6_addr)) {
        inet_ntop(AF_INET, &a->sin6_addr.s6_addr[12], host, sizeof host);
        n = snprintf(text, sizeof text, "%s:%u", host, ntohs(a->sin6_port));
    } else {
        inet_ntop(AF_INET6, &a->sin6_addr, host, sizeof host);
        n = snprintf(text, sizeof text, "[%s]:%u", host, ntohs(a->sin6_port));
    }
    return new_string(text, (size_t)n);
}

static obj *accepted(int64_t id, obj *bytes, obj *peer, const writ_desc *ok, const writ_desc *some,
                     const writ_desc *incoming) {
    obj *inc = writ_alloc(incoming, 3);
    inc->slots[0] = id << 1;
    inc->slots[1] = (int64_t)bytes;
    inc->slots[2] = (int64_t)peer;
    obj *s = some_of(some, (int64_t)inc);
    obj *r = writ_alloc(ok, 1);
    r->slots[0] = (int64_t)s;
    return r;
}

#ifndef WRIT_TESTS
static void drop(served *c) {
    close(c->fd);
    c->fd = -1;
    free(c->in.data);
    c->in = (buf){0};
    writ_release(c->peer);
    c->peer = NULL;
    c->busy = 0;
}

/* The listening socket for a port, opened (non-blocking) on first use; -1 on failure. */
static int listener(int port) {
    for (int i = 0; i < listen_open; i++)
        if (listen_ports[i] == port) return listen_fds[i];
    signal(SIGPIPE, SIG_IGN);
    int fd = socket(AF_INET6, SOCK_STREAM, 0), on = 1, off = 0;
    if (fd < 0) return -1;
    setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &on, sizeof on);
    setsockopt(fd, IPPROTO_IPV6, IPV6_V6ONLY, &off, sizeof off);
    struct sockaddr_in6 a;
    memset(&a, 0, sizeof a);
    a.sin6_family = AF_INET6;
    a.sin6_port = htons((uint16_t)port);
    a.sin6_addr = in6addr_any;
    if (bind(fd, (struct sockaddr *)&a, sizeof a) != 0 || listen(fd, 1024) != 0 || listen_open == 64) {
        close(fd);
        return -1;
    }
    fcntl(fd, F_SETFL, fcntl(fd, F_GETFL) | O_NONBLOCK);
    listen_ports[listen_open] = port;
    listen_fds[listen_open++] = fd;
    return fd;
}

/* The size of the complete request at the start of a connection's input: 0 if more is needed, -1
 * if it can never be served (headers over 64 KiB, a body over 16 MiB). */
static int64_t request_size(const served *c) {
    const char *d = c->in.data;
    size_t n = c->in.len;
    for (size_t i = 0; i + 4 <= n; i++) {
        if (memcmp(d + i, "\r\n\r\n", 4) != 0) continue;
        size_t length = content_length(d, i);
        if (length > ((size_t)16 << 20)) return -1;
        return n >= i + 4 + length ? (int64_t)(i + 4 + length) : 0;
    }
    return n > (64 << 10) ? -1 : 0;
}

/* Whether an HTTP message's head says to close the connection: a `Connection: close` header,
 * or HTTP/1.0 without `Connection: keep-alive`. */
static int wants_close(const char *msg, size_t n) {
    size_t head = n;
    for (size_t i = 0; i + 4 <= n; i++)
        if (memcmp(msg + i, "\r\n\r\n", 4) == 0) { head = i; break; }
    int keep = 0, close_it = 0;
    for (size_t i = 0; i < head; i++) {
        if (msg[i] != '\n' || head - i < 12 || strncasecmp(msg + i + 1, "connection:", 11) != 0) continue;
        size_t j = i + 12;
        while (j < head && msg[j] == ' ') j++;
        if (head - j >= 5 && strncasecmp(msg + j, "close", 5) == 0) close_it = 1;
        if (head - j >= 10 && strncasecmp(msg + j, "keep-alive", 10) == 0) keep = 1;
    }
    int old = 0;
    for (size_t i = 0; i + 8 <= head && i < 256 && msg[i] != '\r'; i++)
        if (memcmp(msg + i, "HTTP/1.0", 8) == 0) old = 1;
    return close_it || (old && !keep);
}

/* Waits for activity on `port`: accepts new connections, reads what has arrived, and closes
 * connections that are idle for 30 s or that the client closed. */
static pid_t workers_parent;

static void wait_for_input(int fd, int port) {
    if (workers_parent && getpid() != workers_parent && getppid() != workers_parent) _exit(0);
    static struct pollfd fds[MAX_CONNS + 1];
    static int slot_of[MAX_CONNS + 1];
    int n = 0;
    fds[n++] = (struct pollfd){fd, POLLIN, 0};
    time_t now = time(NULL);
    for (int i = 0; i < conns_top; i++) {
        served *c = &conns[i];
        if (c->fd < 0 || c->busy || c->port != port) continue;
        if (now - c->last > 30) {
            drop(c);
            continue;
        }
        slot_of[n] = i;
        fds[n++] = (struct pollfd){c->fd, POLLIN, 0};
    }
    if (poll(fds, (nfds_t)n, 1000) <= 0) return;
    for (int k = 1; k < n; k++) {
        if (!fds[k].revents) continue;
        served *c = &conns[slot_of[k]];
        char chunk[16384];
        for (;;) {
            ssize_t got = recv(c->fd, chunk, sizeof chunk, 0);
            if (got > 0) {
                put(&c->in, chunk, (size_t)got);
                c->last = now;
                if ((size_t)got < sizeof chunk) break;
            } else {
                if (got == 0 || (errno != EAGAIN && errno != EWOULDBLOCK && errno != EINTR)) drop(c);
                break;
            }
        }
    }
    if (!fds[0].revents) return;
    for (;;) {
        struct sockaddr_in6 from;
        socklen_t from_len = sizeof from;
        int s = accept(fd, (struct sockaddr *)&from, &from_len);
        if (s < 0) return;
        int slot = 0;
        while (slot < MAX_CONNS && conns[slot].fd >= 0 && slot < conns_top) slot++;
        if (slot == MAX_CONNS) {
            close(s);
            continue;
        }
        if (slot == conns_top) conns_top++;
        int on = 1;
        setsockopt(s, IPPROTO_TCP, TCP_NODELAY, &on, sizeof on);
#ifdef SO_NOSIGPIPE
        setsockopt(s, SOL_SOCKET, SO_NOSIGPIPE, &on, sizeof on);
#endif
        fcntl(s, F_SETFL, fcntl(s, F_GETFL) | O_NONBLOCK);
        conns[slot] = (served){.fd = s, .port = port, .peer = peer_text(&from), .last = now};
    }
}
#endif

obj *writ_listen_accept(int64_t port_word, const writ_desc *ok, const writ_desc *err,
                        const writ_desc *some, obj *none, const writ_desc *incoming) {
#ifdef WRIT_TESTS
    (void)port_word, (void)err;
    if (listen_taken < listen_queued) {
        obj *b = listen_queue[listen_taken++];
        return accepted(0, b, new_string("127.0.0.1:0", 11), ok, some, incoming);
    }
    obj *r = writ_alloc(ok, 1);
    r->slots[0] = (int64_t)none;
    return r;
#else
    int port = (int)(port_word >> 1), fd = listener(port);
    if (fd < 0) {
        buf m = {0};
        char text[96];
        int n = snprintf(text, sizeof text, "cannot listen on port %d: %s", port, strerror(errno));
        put(&m, text, (size_t)n);
        obj *r = writ_alloc(err, 1);
        r->slots[0] = (int64_t)finish(&m);
        return r;
    }
    (void)none;
    for (;;) {
        for (int i = 0; i < conns_top; i++) {
            served *c = &conns[i];
            if (c->fd < 0 || c->busy || c->port != port) continue;
            int64_t size = request_size(c);
            if (size < 0) {
                drop(c);
            } else if (size > 0) {
                c->busy = 1;
                c->taken = (size_t)size;
                c->closing = wants_close(c->in.data, (size_t)size);
                writ_retain(c->peer);
                return accepted(i, new_bytes(c->in.data, (size_t)size), c->peer, ok, some, incoming);
            }
        }
        wait_for_input(fd, port);
    }
#endif
}

void writ_listen_reply(int64_t id_word, const obj *out) {
#ifdef WRIT_TESTS
    (void)id_word;
    grow(&listen_replies, listen_replied, sizeof(obj *));
    writ_retain((obj *)out);
    listen_replies[listen_replied++] = (obj *)out;
#else
    int64_t id = id_word >> 1;
    if (id < 0 || id >= conns_top || conns[id].fd < 0 || !conns[id].busy) return;
    served *c = &conns[id];
    const char *b = bytes(out);
    size_t n = (size_t)blen(out), sent = 0;
    while (sent < n) {
        ssize_t k = send(c->fd, b + sent, n - sent, 0);
        if (k > 0) {
            sent += (size_t)k;
        } else if (k < 0 && (errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR)) {
            struct pollfd w = {c->fd, POLLOUT, 0};
            if (poll(&w, 1, 30000) <= 0) break;
        } else {
            break;
        }
    }
    if (sent < n || c->closing || wants_close(b, n)) {
        drop(c);
        return;
    }
    memmove(c->in.data, c->in.data + c->taken, c->in.len - c->taken);
    c->in.len -= c->taken;
    c->taken = 0;
    c->busy = 0;
    c->last = time(NULL);
#endif
}

void writ_listen_inject(int64_t port_word, const obj *request) {
#ifdef WRIT_TESTS
    (void)port_word;
    grow(&listen_queue, listen_queued, sizeof(obj *));
    writ_retain((obj *)request);
    listen_queue[listen_queued++] = (obj *)request;
#else
    (void)port_word, (void)request;
#endif
}

obj *writ_listen_replies(const writ_desc *list) {
#ifdef WRIT_TESTS
    obj *l = writ_list_new(list, (int64_t)listen_replied);
    for (size_t i = 0; i < listen_replied; i++) {
        writ_retain(listen_replies[i]);
        l->slots[2 + l->slots[0]++] = (int64_t)listen_replies[i];
    }
    return l;
#else
    return writ_list_new(list, 0);
#endif
}

/* ------------------------------------------------------------ entry */

void writ_entry(int64_t n);

#ifdef WRIT_TESTS
static void free_fakes(void) {
    for (size_t i = fake_input_at; i < fake_input_len; i++) writ_release(fake_input[i]);
    for (size_t i = 0; i < fake_vars_len; i++) writ_release(fake_vars[i]);
    for (size_t i = 0; i < fake_files; i++) {
        free(fake_paths[i]);
        writ_release(fake_texts[i]);
    }
    writ_release(fake_args);
    for (size_t i = 0; i < fake_log_len; i++) writ_release(fake_log[i]);
    for (size_t i = 0; i < process_stubs; i++) writ_release(process_names[i]), writ_release(process_outputs[i]);
    for (size_t i = listen_taken; i < listen_queued; i++) writ_release(listen_queue[i]);
    for (size_t i = 0; i < listen_replied; i++) writ_release(listen_replies[i]);
    for (size_t i = 0; i < net_stubs_len; i++) writ_release(net_stubs[i]);
    for (size_t i = 0; i < db_tables; i++) {
        writ_release(db_names[i]);
        writ_release(db_maps[i]);
    }
#ifdef WRIT_SQLITE
    for (int i = 0; i < SQL_CACHE; i++) {
        if (sql_cache[i].st) sqlite3_finalize(sql_cache[i].st);
        free(sql_cache[i].text);
        sql_cache[i] = (sql_cached){0};
    }
    for (size_t i = 0; i < sql_count; i++) {
        writ_release(sql_paths[i]);
        sqlite3_close(sql_conns[i]);
    }
#endif
}
#endif

/* ------------------------------------------------------------ tasks and workers */

/* `std.tasks` and `listen.workers`: work spreads over cores as processes, never threads, so
 * values (reference counted without atomics) are never shared. Tests run work in place. */

static void after_fork_child(void) {
#ifdef WRIT_SQLITE
    sql_after_fork();
#endif
}

/* CPUs this process may use: online CPUs, fewer under a cgroup v2 CPU quota (containers). */
__attribute__((unused)) static int64_t cpu_count(void) {
    long n = sysconf(_SC_NPROCESSORS_ONLN);
    if (n < 1) n = 1;
    FILE *f = fopen("/sys/fs/cgroup/cpu.max", "r");
    if (f) {
        char quota[32] = {0};
        long period = 0;
        if (fscanf(f, "%31s %ld", quota, &period) == 2 && strcmp(quota, "max") != 0 && period > 0) {
            long q = strtol(quota, NULL, 10), limit = (q + period - 1) / period;
            if (limit >= 1 && limit < n) n = limit;
        }
        fclose(f);
    }
    return n;
}

int64_t writ_tasks_cores(void) {
#ifdef WRIT_TESTS
    return 1 << 1;
#else
    return cpu_count() << 1;
#endif
}

int64_t writ_tasks_forking(void) {
#ifdef WRIT_TESTS
    return 0;
#else
    return 1;
#endif
}

typedef struct task {
    pid_t pid;
    int fd, status;
} task;
static task *tasks;
static int64_t tasks_len;
static int task_out = -1;

int64_t writ_tasks_fork(void) {
    int p[2];
    if (pipe(p) != 0) {
        perror("error: cannot start a task");
        exit(101);
    }
    fflush(NULL);
    pid_t pid = fork();
    if (pid < 0) {
        perror("error: cannot start a task");
        exit(101);
    }
    if (pid == 0) {
        close(p[0]);
        task_out = p[1];
        after_fork_child();
        return 0;
    }
    close(p[1]);
    tasks = realloc(tasks, (size_t)(tasks_len + 1) * sizeof(task));
    if (!tasks) out_of_memory();
    tasks[tasks_len] = (task){pid, p[0], -1};
    return ++tasks_len << 1;
}

void writ_tasks_deliver(const obj *text) {
    const char *b = bytes(text);
    size_t n = (size_t)blen(text), sent = 0;
    while (sent < n) {
        ssize_t k = write(task_out, b + sent, n - sent);
        if (k <= 0) break;
        sent += (size_t)k;
    }
    fflush(NULL);
    _exit(sent == n ? 0 : 101);
}

obj *writ_tasks_collect(int64_t handle_word) {
    int64_t h = (handle_word >> 1) - 1;
    if (h < 0 || h >= tasks_len) return new_string("", 0);
    task *t = &tasks[h];
    buf out = {0};
    char chunk[16384];
    ssize_t k;
    while (t->fd >= 0 && ((k = read(t->fd, chunk, sizeof chunk)) > 0 || (k < 0 && errno == EINTR)))
        if (k > 0) put(&out, chunk, (size_t)k);
    if (t->fd >= 0) close(t->fd);
    t->fd = -1;
    int status = 0;
    while (t->status < 0 && waitpid(t->pid, &status, 0) < 0 && errno == EINTR) {}
    if (t->status < 0)
        t->status = WIFEXITED(status) ? WEXITSTATUS(status) : WIFSIGNALED(status) ? 128 + WTERMSIG(status) : 1;
    if (!out.data) return new_string("", 0);
    return finish(&out);
}

int64_t writ_tasks_status(int64_t handle_word) {
    int64_t h = (handle_word >> 1) - 1;
    if (h < 0 || h >= tasks_len) return 1 << 1;
    return (int64_t)(tasks[h].status < 0 ? 1 : tasks[h].status) << 1;
}

#ifndef WRIT_TESTS
static pid_t *workers;
static int workers_len;

static void stop_workers(int sig) {
    for (int i = 0; i < workers_len; i++) kill(workers[i], SIGTERM);
    _exit(128 + sig);
}
#endif

/* `listen.workers(port, count)`: binds port, then forks count - 1 copies that all serve it. */
int64_t writ_listen_spread(const obj *cap, int64_t port_word, int64_t count_word) {
    (void)cap;
#ifdef WRIT_TESTS
    (void)port_word, (void)count_word;
    return 0;
#else
    if (listener((int)(port_word >> 1)) < 0) return -1 * 2;
    int64_t count = count_word >> 1;
    if (count <= 0) count = cpu_count();
    workers_parent = getpid();
    fflush(NULL);
    for (int64_t i = 1; i < count; i++) {
        pid_t pid = fork();
        if (pid == 0) {
#ifdef __linux__
            prctl(PR_SET_PDEATHSIG, SIGTERM);
#endif
            workers_len = 0;
            after_fork_child();
            return i << 1;
        }
        if (pid > 0) {
            workers = realloc(workers, (size_t)(workers_len + 1) * sizeof(pid_t));
            if (!workers) out_of_memory();
            workers[workers_len++] = pid;
        }
    }
    if (workers_len > 0) {
        signal(SIGTERM, stop_workers);
        signal(SIGINT, stop_workers);
    }
    return 0;
#endif
}

int main(int argc, char **argv) {
    g_argc = argc;
    g_argv = argv;
#ifdef WRIT_TESTS
    if (argc < 2) return 2;
    writ_entry(strtoll(argv[1], NULL, 10));
    free_fakes();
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
