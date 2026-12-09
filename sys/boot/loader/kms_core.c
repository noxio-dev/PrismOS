/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Copyright (c) 2026 noxio-dev */
/*
 * Boot-time KMS, the pure half: resolution syntax, mode ranking, EDID
 * decoding, quirk parsing.  No firmware access, no allocation, no I/O: the
 * loader links it and tests/kms_host.c compiles it unchanged on the host.
 */
#include <stdio.h>
#include <string.h>
#include "kms.h"

/* ---- small helpers -------------------------------------------------------- */

static int lc(int c) { return (c >= 'A' && c <= 'Z') ? c + 32 : c; }

/* case-insensitive equality of s[0..n) with the NUL-terminated lowercase kw */
static int ieqn(const char *s, size_t n, const char *kw)
{
    size_t i = 0;
    for (; i < n; i++) {
        if (!kw[i] || lc((unsigned char)s[i]) != kw[i]) return 0;
    }
    return kw[i] == 0;
}

static int is_space(int c) { return c == ' ' || c == '\t' || c == '\r' || c == '\n'; }

/* ---- resolution syntax ------------------------------------------------------ */

int kms_parse_size(const char *s, uint32_t *w, uint32_t *h)
{
    uint32_t a = 0, b = 0;
    int digits = 0;
    for (; *s >= '0' && *s <= '9'; s++, digits++) {
        a = a * 10 + (uint32_t)(*s - '0');
        if (a > 65535) return 0;
    }
    if (!digits || (*s != 'x' && *s != 'X')) return 0;
    s++;
    for (digits = 0; *s >= '0' && *s <= '9'; s++, digits++) {
        b = b * 10 + (uint32_t)(*s - '0');
        if (b > 65535) return 0;
    }
    if (!digits || *s || !a || !b) return 0;
    *w = a;
    *h = b;
    return 1;
}

int kms_parse_resolution(const char *s, struct kms_policy *p)
{
    char buf[40];
    size_t len = 0;

    p->kind = KMS_AUTO;
    p->width = p->height = 0;
    if (!s) return -1;
    while (is_space((unsigned char)*s)) s++;
    for (; s[len] && len < sizeof buf - 1; len++) buf[len] = s[len];
    if (s[len]) return -1;                         /* too long to be a resolution */
    while (len && is_space((unsigned char)buf[len - 1])) len--;
    buf[len] = 0;
    if (!len) return -1;

    /* "WxH@32": only 32 bpp is ever handed to the kernel, so only 32 is accepted */
    char *at = NULL;
    for (size_t i = 0; i < len; i++) if (buf[i] == '@') { at = &buf[i]; break; }
    if (at) {
        if (strcmp(at + 1, "32")) return -1;
        *at = 0;
        len = (size_t)(at - buf);
    }

    if (ieqn(buf, len, "auto"))   { p->kind = KMS_AUTO;   return 0; }
    if (ieqn(buf, len, "keep"))   { p->kind = KMS_KEEP;   return 0; }
    if (ieqn(buf, len, "native")) { p->kind = KMS_NATIVE; return 0; }
    if (ieqn(buf, len, "max"))    { p->kind = KMS_MAX;    return 0; }
    if (ieqn(buf, len, "min"))    { p->kind = KMS_MIN;    return 0; }
    /* "off" and the spellings the pre-KMS vbe_mode accepted */
    if (ieqn(buf, len, "off") || ieqn(buf, len, "no") || ieqn(buf, len, "0") ||
        ieqn(buf, len, "text") || ieqn(buf, len, "none") || ieqn(buf, len, "false")) {
        p->kind = KMS_OFF;
        return 0;
    }
    uint32_t w, h;
    if (kms_parse_size(buf, &w, &h)) {
        p->kind = KMS_EXACT;
        p->width = w;
        p->height = h;
        return 0;
    }
    return -1;
}

const char *kms_kind_name(enum kms_kind k)
{
    switch (k) {
    case KMS_AUTO:   return "auto";
    case KMS_KEEP:   return "keep";
    case KMS_NATIVE: return "native";
    case KMS_MAX:    return "max";
    case KMS_MIN:    return "min";
    case KMS_EXACT:  return "exact";
    case KMS_OFF:    return "off";
    }
    return "?";
}

void kms_policy_str(const struct kms_policy *p, char *buf, size_t n)
{
    uint32_t cw = p->max_w ? p->max_w : KMS_DEF_MAX_W, ch = p->max_h ? p->max_h : KMS_DEF_MAX_H;
    switch (p->kind) {
    case KMS_AUTO:  snprintf(buf, n, "auto (cap %ux%u)", (unsigned)cw, (unsigned)ch); break;
    case KMS_EXACT: snprintf(buf, n, "%ux%u", (unsigned)p->width, (unsigned)p->height); break;
    default:        snprintf(buf, n, "%s", kms_kind_name(p->kind)); break;
    }
}

/* ---- ranking ------------------------------------------------------------------ */

int kms_mode_usable(const struct prism_display_mode *m)
{
    if (m->bpp != 32 || m->width < KMS_MIN_W || m->height < KMS_MIN_H) return 0;
    return m->pitch == 0 || m->pitch >= m->width * 4;
}

static uint64_t area(const struct prism_display_mode *m) { return (uint64_t)m->width * m->height; }

struct rank_ctx {
    const struct prism_display_mode *modes;
    enum kms_kind kind;
    uint32_t cap_w, cap_h;
};

static int within_cap(const struct rank_ctx *c, int i)
{
    return c->modes[i].width <= c->cap_w && c->modes[i].height <= c->cap_h;
}

/* strict "a goes before b" for the active ordering (equal keys: false, so the
 * insertion sort below is stable and ties keep the firmware's order) */
static int before(const struct rank_ctx *c, int a, int b)
{
    uint64_t aa = area(&c->modes[a]), ab = area(&c->modes[b]);
    if (c->kind == KMS_MAX) return aa > ab;
    if (c->kind == KMS_MIN) return aa < ab;
    /* auto and friends: what fits under the cap, biggest first, then what does
     * not fit, smallest first */
    int ga = within_cap(c, a) ? 0 : 1, gb = within_cap(c, b) ? 0 : 1;
    if (ga != gb) return ga < gb;
    return ga == 0 ? aa > ab : aa < ab;
}

int kms_rank(const struct prism_display_mode *modes, int n, const struct kms_policy *p,
             int current, int native, int *order, int max)
{
    struct rank_ctx c = { modes, p->kind, p->max_w ? p->max_w : KMS_DEF_MAX_W,
                          p->max_h ? p->max_h : KMS_DEF_MAX_H };
    int idx[KMS_MAX_MODES];
    int out = 0, first = -1, m = 0;

    if (!modes || n <= 0 || max <= 0 || p->kind == KMS_OFF) return 0;
    if (n > KMS_MAX_MODES) n = KMS_MAX_MODES;

    switch (p->kind) {
    case KMS_KEEP:   first = current; break;
    case KMS_NATIVE: first = native; break;
    case KMS_EXACT:
        /* the last match wins, as the pre-KMS loader did when a mode is listed twice */
        for (int i = 0; i < n; i++)
            if (kms_mode_usable(&modes[i]) && modes[i].width == p->width && modes[i].height == p->height)
                first = i;
        break;
    default: break;
    }
    if (first >= n || (first >= 0 && !kms_mode_usable(&modes[first]))) first = -1;
    if (first >= 0) order[out++] = first;

    for (int i = 0; i < n; i++)
        if (i != first && kms_mode_usable(&modes[i])) idx[m++] = i;
    for (int i = 1; i < m; i++) {
        int e = idx[i], j = i - 1;
        while (j >= 0 && before(&c, e, idx[j])) { idx[j + 1] = idx[j]; j--; }
        idx[j + 1] = e;
    }
    for (int i = 0; i < m && out < max; i++) order[out++] = idx[i];
    return out;
}

/* ---- EDID --------------------------------------------------------------------- */

static int block_ok(const uint8_t *b)
{
    uint8_t s = 0;
    for (int i = 0; i < 128; i++) s = (uint8_t)(s + b[i]);
    return s == 0;
}

int kms_edid_parse(const uint8_t *e, size_t len, struct kms_edid *o)
{
    static const uint8_t hdr[8] = { 0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00 };

    memset(o, 0, sizeof *o);
    if (!e || len < 128 || memcmp(e, hdr, 8) || !block_ok(e)) return -1;
    o->valid = 1;
    o->version = e[18];
    o->revision = e[19];

    /* manufacturer: three 5-bit letters, big endian, 1 = 'A' */
    unsigned id = ((unsigned)e[8] << 8) | e[9];
    for (int i = 0; i < 3; i++) {
        unsigned c = (id >> (10 - 5 * i)) & 31u;
        o->mfg[i] = (c >= 1 && c <= 26) ? (char)('A' + c - 1) : '?';
    }
    o->product = (uint16_t)(e[10] | (e[11] << 8));
    if (e[21] && e[22]) {                          /* cm; one of them 0 means "aspect ratio" */
        o->width_mm = e[21] * 10u;
        o->height_mm = e[22] * 10u;
    }

    /* extension blocks: keep the leading ones whose checksum holds */
    size_t want = 1u + e[126];
    if (want > KMS_EDID_MAX / 128) want = KMS_EDID_MAX / 128;
    o->blocks = 1;
    for (size_t b = 1; b < want && (b + 1) * 128 <= len; b++) {
        if (!block_ok(e + 128 * b)) break;
        o->blocks++;
    }

    /* four 18-byte descriptors from offset 54 */
    for (int i = 0; i < 4; i++) {
        const uint8_t *d = e + 54 + 18 * i;
        if (d[0] | d[1]) {                         /* detailed timing: the first is the preferred mode */
            if (i != 0) continue;
            uint32_t w = d[2] | ((uint32_t)(d[4] & 0xF0u) << 4);
            uint32_t h = d[5] | ((uint32_t)(d[7] & 0xF0u) << 4);
            if (w >= 64 && h >= 64) { o->pref_w = w; o->pref_h = h; }
            if (!o->width_mm) {
                o->width_mm = d[12] | ((uint32_t)(d[14] & 0xF0u) << 4);
                o->height_mm = d[13] | ((uint32_t)(d[14] & 0x0Fu) << 8);
            }
        } else if (d[2] == 0 && d[3] == 0xFC && !o->name[0]) {   /* monitor name */
            int k = 0;
            for (int j = 5; j < 18 && k < (int)sizeof o->name - 1; j++) {
                if (d[j] == 0x0A) break;
                o->name[k++] = (d[j] >= 32 && d[j] < 127) ? (char)d[j] : '?';
            }
            while (k > 0 && o->name[k - 1] == ' ') k--;
            o->name[k] = 0;
        }
    }
    return 0;
}

int kms_edid_find_native(const struct prism_display_mode *modes, int n, const struct kms_edid *e)
{
    if (!e || !e->valid || !e->pref_w || !e->pref_h) return -1;
    for (int i = 0; i < n; i++)
        if (kms_mode_usable(&modes[i]) && modes[i].width == e->pref_w && modes[i].height == e->pref_h)
            return i;
    return -1;
}

/* ---- quirks ------------------------------------------------------------------- */

static int is_sep(int c) { return c == ',' || c == ';' || is_space(c); }

unsigned kms_parse_quirks(const char *list)
{
    unsigned q = 0;
    if (!list) return 0;
    while (*list) {
        while (*list && is_sep((unsigned char)*list)) list++;
        const char *e = list;
        while (*e && !is_sep((unsigned char)*e)) e++;
        size_t n = (size_t)(e - list);
        if (ieqn(list, n, "reconnect")) q |= KMS_Q_RECONNECT;
        else if (ieqn(list, n, "clear")) q |= KMS_Q_CLEAR;
        list = e;
    }
    return q;
}
