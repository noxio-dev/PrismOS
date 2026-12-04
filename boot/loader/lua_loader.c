/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Copyright (c) 2026 noxio-dev */
/*
 * Lua integration: opens a restricted set of standard libraries, exposes
 * the "loader" module (console, environment, filesystem, kernel loading,
 * boot) and runs /boot/lua/loader.lua, which drives the whole boot.
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "lua.h"
#include "lauxlib.h"
#include "lualib.h"
#include "platform.h"
#include "input.h"
#include "fs.h"
#include "kms.h"
#include "picker.h"

#define LOADER_VERSION "PrismOS loader"
#define LOADER_SCRIPT  "/boot/lua/loader.lua"

/* ---- console ------------------------------------------------------- */

static int l_write(lua_State *L)
{
    size_t n;
    const char *s = luaL_checklstring(L, 1, &n);
    console_write(s, n);
    return 0;
}

static int l_size(lua_State *L)
{
    int rows, cols;
    console_size(&rows, &cols);
    lua_pushinteger(L, rows);
    lua_pushinteger(L, cols);
    return 2;
}

static int l_getkey(lua_State *L)
{
    char buf[8];
    int k = console_getkey((int)luaL_optinteger(L, 1, -1));
    if (k < 0) lua_pushnil(L);
    else lua_pushstring(L, key_name(k, buf));
    return 1;
}

static int l_time(lua_State *L) { lua_pushinteger(L, (lua_Integer)plat_ms()); return 1; }
static int l_delay(lua_State *L) { plat_sleep((unsigned)luaL_checkinteger(L, 1)); return 0; }
static int l_reboot(lua_State *L) { (void)L; plat_reboot(); }
static int l_shutdown(lua_State *L) { (void)L; plat_shutdown(); }

/* ---- input (input.c) ------------------------------------------------- */

static void set_int(lua_State *L, const char *k, lua_Integer v) { lua_pushinteger(L, v); lua_setfield(L, -2, k); }
static void set_str(lua_State *L, const char *k, const char *v) { lua_pushstring(L, v); lua_setfield(L, -2, k); }

static const char *input_btn_name(int b)
{
    return b == INPUT_BTN_L ? "left" : b == INPUT_BTN_R ? "right" : "middle";
}

static void push_mods(lua_State *L, int mods)
{
    char buf[24];
    int n = 0;
    if (mods & INPUT_MOD_CTRL)  n += snprintf(buf + n, sizeof buf - n, n ? "-ctrl" : "ctrl");
    if (mods & INPUT_MOD_ALT)   n += snprintf(buf + n, sizeof buf - n, n ? "-alt" : "alt");
    if (mods & INPUT_MOD_SHIFT) n += snprintf(buf + n, sizeof buf - n, n ? "-shift" : "shift");
    if (n <= 0) buf[0] = 0;
    lua_pushstring(L, buf);
}

static void push_buttons(lua_State *L, int buttons)
{
    lua_pushboolean(L, buttons & INPUT_BTN_L); lua_setfield(L, -2, "left");
    lua_pushboolean(L, buttons & INPUT_BTN_R); lua_setfield(L, -2, "right");
    lua_pushboolean(L, buttons & INPUT_BTN_M); lua_setfield(L, -2, "middle");
}

/* loader.event([timeout_ms]) -> nil on timeout, else
 *   { type = "key",   name = "enter",            mods = "ctrl" }   mods is ""
 *     when none, "ctrl-alt" style otherwise; name is what
 *     loader.getkey() returns
 *   { type = "move",   x = 12, y = 4, left/right/middle = bool }
 *   { type = "down",   button = "left", x = 12, y = 4 }   ("up" too)
 *   { type = "wheel",  delta = 1, x = 12, y = 4 }    +1 up, -1 down
 * x / y are console cells, 0-based, origin top-left. */
static int l_event(lua_State *L)
{
    struct input_event ev;
    char buf[8];
    if (!input_getevent(&ev, (int)luaL_optinteger(L, 1, -1))) {
        lua_pushnil(L);
        return 1;
    }
    lua_newtable(L);
    switch (ev.type) {
    case INPUT_KEY:
        set_str(L, "type", "key");
        set_str(L, "name", key_name(ev.key, buf));
        push_mods(L, ev.mods);
        lua_setfield(L, -2, "mods");
        break;
    case INPUT_MOVE:
        set_str(L, "type", "move");
        set_int(L, "x", ev.x);
        set_int(L, "y", ev.y);
        push_buttons(L, ev.buttons);
        break;
    case INPUT_DOWN:
    case INPUT_UP:
        set_str(L, "type", ev.type == INPUT_DOWN ? "down" : "up");
        set_str(L, "button", input_btn_name(ev.button));
        set_int(L, "x", ev.x);
        set_int(L, "y", ev.y);
        break;
    case INPUT_WHEEL:
        set_str(L, "type", "wheel");
        set_int(L, "delta", ev.wheel);
        set_int(L, "x", ev.x);
        set_int(L, "y", ev.y);
        break;
    default:
        set_str(L, "type", "?");
    }
    return 1;
}

/* loader.mouse() -> nil when there is no pointer, else the instantaneous
 * { x = 12, y = 4, left = false, right = false, middle = false } */
static int l_mouse(lua_State *L)
{
    int x, y;
    if (!input_pointer_present()) { lua_pushnil(L); return 1; }
    input_pointer_pos(&x, &y);
    lua_newtable(L);
    set_int(L, "x", x);
    set_int(L, "y", y);
    push_buttons(L, input_pointer_buttons());
    return 1;
}

/* the keyboard modifiers right now: { shift = false, ctrl = false, alt = false } */
static int l_mods(lua_State *L)
{
    int m = input_key_mods();
    lua_newtable(L);
    lua_pushboolean(L, m & INPUT_MOD_SHIFT); lua_setfield(L, -2, "shift");
    lua_pushboolean(L, m & INPUT_MOD_CTRL);  lua_setfield(L, -2, "ctrl");
    lua_pushboolean(L, m & INPUT_MOD_ALT);   lua_setfield(L, -2, "alt");
    return 1;
}

/* ---- environment ---------------------------------------------------- */

static int l_getenv(lua_State *L)
{
    const char *v = env_get(luaL_checkstring(L, 1));
    if (v) lua_pushstring(L, v); else lua_pushnil(L);
    return 1;
}

static int l_setenv(lua_State *L)
{
    const char *n = luaL_checkstring(L, 1), *v = luaL_checkstring(L, 2);
    int ow = lua_isnone(L, 3) ? 1 : lua_toboolean(L, 3);
    lua_pushboolean(L, env_set(n, v, ow) == 0);
    return 1;
}

static int l_unsetenv(lua_State *L) { env_unset(luaL_checkstring(L, 1)); return 0; }

static void environ_cb(const char *n, const char *v, void *arg)
{
    lua_State *L = arg;
    lua_pushstring(L, v);
    lua_setfield(L, -2, n);
}

static int l_environ(lua_State *L)
{
    lua_newtable(L);
    env_each(environ_cb, L);
    return 1;
}

/* ---- filesystem ------------------------------------------------------ */

static int fail(lua_State *L, int err)
{
    lua_pushnil(L);
    lua_pushstring(L, strerror(-err));
    return 2;
}

static int l_readfile(lua_State *L)
{
    char *b; size_t n;
    int r = fs_readall(luaL_checkstring(L, 1), &b, &n);
    if (r < 0) return fail(L, r);
    lua_pushlstring(L, b, n);
    free(b);
    return 1;
}

static int l_stat(lua_State *L)
{
    int isdir; uint64_t size;
    int r = fs_stat(luaL_checkstring(L, 1), &isdir, &size);
    if (r < 0) return fail(L, r);
    lua_newtable(L);
    lua_pushboolean(L, isdir); lua_setfield(L, -2, "dir");
    lua_pushinteger(L, (lua_Integer)size); lua_setfield(L, -2, "size");
    return 1;
}

static int l_exists(lua_State *L)
{
    int isdir; uint64_t size;
    lua_pushboolean(L, fs_stat(luaL_checkstring(L, 1), &isdir, &size) >= 0);
    return 1;
}

static int dir_cb(const char *name, int isdir, uint64_t size, void *arg)
{
    lua_State *L = arg;
    lua_Integer i = (lua_Integer)lua_rawlen(L, -1) + 1;
    lua_newtable(L);
    lua_pushstring(L, name); lua_setfield(L, -2, "name");
    lua_pushboolean(L, isdir); lua_setfield(L, -2, "dir");
    lua_pushinteger(L, (lua_Integer)size); lua_setfield(L, -2, "size");
    lua_rawseti(L, -2, i);
    return 0;
}

static int l_readdir(lua_State *L)
{
    const char *path = luaL_checkstring(L, 1);
    lua_newtable(L);
    int r = fs_readdir(path, dir_cb, L);
    if (r < 0) { lua_pop(L, 1); return fail(L, r); }
    return 1;
}

/* ---- kernel ---------------------------------------------------------- */

static int l_load_kernel(lua_State *L)
{
    const char *err;
    if (kernel_load(luaL_checkstring(L, 1), &err) < 0) {
        lua_pushnil(L); lua_pushstring(L, err);
        return 2;
    }
    lua_pushboolean(L, 1);
    return 1;
}

static int l_load_module(lua_State *L)
{
    const char *err, *path = luaL_checkstring(L, 1);
    const char *type = luaL_optstring(L, 2, "raw");
    const char *name = luaL_optstring(L, 3, path);
    if (module_load(path, type, name, &err) < 0) {
        lua_pushnil(L); lua_pushstring(L, err);
        return 2;
    }
    lua_pushboolean(L, 1);
    return 1;
}

static int l_kernel(lua_State *L)
{
    const struct loaded_kernel *k = kernel_info();
    if (!k->valid) { lua_pushnil(L); return 1; }
    lua_newtable(L);
    lua_pushstring(L, k->path); lua_setfield(L, -2, "path");
    lua_pushinteger(L, (lua_Integer)k->phys); lua_setfield(L, -2, "phys");
    lua_pushinteger(L, (lua_Integer)k->virt); lua_setfield(L, -2, "virt");
    lua_pushinteger(L, (lua_Integer)k->size); lua_setfield(L, -2, "size");
    lua_pushinteger(L, (lua_Integer)k->entry); lua_setfield(L, -2, "entry");
    return 1;
}

static int l_boot(lua_State *L)
{
    const char *err;
    boot_kernel(luaL_optstring(L, 1, ""), &err);      /* returns only on error */
    lua_pushnil(L);
    lua_pushstring(L, err);
    return 2;
}

static int l_memmap(lua_State *L)
{
    static const char *const names[] = { "?", "usable", "reserved", "acpi-reclaim", "acpi-nvs", "bad", "loader", "kernel" };
    struct prism_mmap_entry *m = malloc(256 * sizeof *m);
    if (!m) return luaL_error(L, "out of memory");
    int n = plat_memmap(m, 256);
    lua_createtable(L, n, 0);
    for (int i = 0; i < n; i++) {
        lua_newtable(L);
        lua_pushinteger(L, (lua_Integer)m[i].base); lua_setfield(L, -2, "base");
        lua_pushinteger(L, (lua_Integer)m[i].length); lua_setfield(L, -2, "length");
        lua_pushstring(L, m[i].type < 8 ? names[m[i].type] : "?"); lua_setfield(L, -2, "type");
        lua_rawseti(L, -2, i + 1);
    }
    free(m);
    return 1;
}

/* ---- boot-time KMS: loader.kms([refresh]) and loader.kms_plan([spec]) ------------- */

static void set_bool(lua_State *L, const char *k, int v) { lua_pushboolean(L, v); lua_setfield(L, -2, k); }
/* nil when there is no display; else { driver, policy, kind, current, native, modes = {...}, edid = {...} }
 * (indices are Lua's: 1-based; `current` / `native` are absent when unknown) */
static int l_kms(lua_State *L)
{
    struct kms_view v;
    char pol[64];

    if (kms_view_get(&v, lua_toboolean(L, 1)) < 0) { lua_pushnil(L); return 1; }
    const struct kms_probe *pr = v.pr;
    lua_newtable(L);
    set_str(L, "driver", pr->driver == PRISM_DISP_DRIVER_GOP ? "gop" : "vbe");
    kms_policy_str(&v.policy, pol, sizeof pol);
    set_str(L, "policy", pol);
    set_str(L, "kind", kms_kind_name(v.policy.kind));
    if (pr->current >= 0) set_int(L, "current", pr->current + 1);
    if (v.native >= 0) set_int(L, "native", v.native + 1);

    lua_createtable(L, pr->n, 0);
    for (int i = 0; i < pr->n; i++) {
        const struct prism_display_mode *m = &pr->modes[i];
        lua_newtable(L);
        set_int(L, "id", m->id);
        set_int(L, "width", m->width);
        set_int(L, "height", m->height);
        set_int(L, "pitch", m->pitch);
        set_bool(L, "current", i == pr->current);
        set_bool(L, "native", i == v.native);
        set_bool(L, "usable", kms_mode_usable(m));
        lua_rawseti(L, -2, i + 1);
    }
    lua_setfield(L, -2, "modes");

    if (v.edid.valid) {
        lua_newtable(L);
        set_str(L, "mfg", v.edid.mfg);
        set_str(L, "name", v.edid.name);
        set_int(L, "product", v.edid.product);
        set_int(L, "version", v.edid.version);
        set_int(L, "revision", v.edid.revision);
        set_int(L, "blocks", v.edid.blocks);
        set_int(L, "pref_w", v.edid.pref_w);
        set_int(L, "pref_h", v.edid.pref_h);
        set_int(L, "width_mm", v.edid.width_mm);
        set_int(L, "height_mm", v.edid.height_mm);
        set_bool(L, "override", v.edid_override);
        lua_setfield(L, -2, "edid");
    }
    return 1;
}

/* loader.kms_plan([spec]) -> { {index, width, height}, ... } best first, or nil, "message" */
static int l_kms_plan(lua_State *L)
{
    struct kms_view v;
    struct kms_policy used;
    int order[KMS_MAX_MODES];
    const char *spec = lua_isnoneornil(L, 1) ? NULL : luaL_checkstring(L, 1);

    if (kms_view_get(&v, 0) < 0) { lua_pushnil(L); lua_pushstring(L, "no display"); return 2; }
    int n = kms_plan(&v, spec, order, KMS_MAX_MODES, &used);
    if (n < 0) { lua_pushnil(L); lua_pushfstring(L, "'%s' is not a resolution", spec); return 2; }
    lua_createtable(L, n, 0);
    for (int i = 0; i < n; i++) {
        lua_newtable(L);
        set_int(L, "index", order[i] + 1);
        set_int(L, "width", v.pr->modes[order[i]].width);
        set_int(L, "height", v.pr->modes[order[i]].height);
        lua_rawseti(L, -2, i + 1);
    }
    char pol[64];
    kms_policy_str(&used, pol, sizeof pol);
    lua_pushstring(L, pol);
    return 2;
}

/* loader.gfx_screen(items, opts) -> index | nil, reason
 *
 * Show the graphical boot picker.  items is a list of { label = "...",
 * icon = "disk" | "terminal" | "restart" | "power" }; opts is an optional
 * table { default = 1-based index, timeout = seconds (autoboot countdown),
 * title = "..." }.
 *
 * Returns the 1-based index of the item chosen, or nil and "esc" (the user
 * asked for the text menu) or "skip" (no graphics: no display, off, or a mode
 * that would not set).  The caller decides whether to ask for it at all
 * (loader.lua: loader_gfx). */
static int l_gfx_screen(lua_State *L)
{
    struct picker_item items[PICKER_MAX_ITEMS];
    char labels[PICKER_MAX_ITEMS][48];
    char title[64] = "Welcome to PrismOS";
    int n = 0, def = 0, timeout = -1;

    luaL_checktype(L, 1, LUA_TTABLE);
    int len = (int)luaL_len(L, 1);
    for (int i = 1; i <= len && n < PICKER_MAX_ITEMS; i++) {
        lua_rawgeti(L, 1, i);
        if (lua_istable(L, -1)) {
            lua_getfield(L, -1, "label");
            const char *s = lua_tostring(L, -1);
            snprintf(labels[n], sizeof labels[n], "%s", s ? s : "?");
            lua_pop(L, 1);
            lua_getfield(L, -1, "icon");
            const char *ic = lua_tostring(L, -1);
            int icon = PICK_ICON_DISK;
            if (ic) {
                if (!strcmp(ic, "terminal")) icon = PICK_ICON_TERMINAL;
                else if (!strcmp(ic, "restart")) icon = PICK_ICON_RESTART;
                else if (!strcmp(ic, "power")) icon = PICK_ICON_POWER;
            }
            lua_pop(L, 1);
            items[n].label = labels[n];
            items[n].icon = icon;
            n++;
        }
        lua_pop(L, 1);
    }
    if (lua_istable(L, 2)) {
        lua_getfield(L, 2, "default");
        if (lua_isinteger(L, -1)) def = (int)lua_tointeger(L, -1) - 1;
        lua_pop(L, 1);
        lua_getfield(L, 2, "timeout");
        if (lua_isinteger(L, -1)) timeout = (int)lua_tointeger(L, -1);
        lua_pop(L, 1);
        lua_getfield(L, 2, "title");
        if (lua_isstring(L, -1)) snprintf(title, sizeof title, "%s", lua_tostring(L, -1));
        lua_pop(L, 1);
    }

    int r = gfx_screen_run(items, n, def, timeout, title);
    if (r >= 0) { lua_pushinteger(L, r + 1); return 1; }
    lua_pushnil(L);
    lua_pushstring(L, r == -1 ? "esc" : "skip");
    return 2;
}

static const luaL_Reg loader_funcs[] = {
    { "write", l_write }, { "size", l_size }, { "getkey", l_getkey },
    { "event", l_event }, { "mouse", l_mouse }, { "mods", l_mods },
    { "time", l_time }, { "delay", l_delay },{ "reboot", l_reboot },
    { "shutdown", l_shutdown }, { "getenv", l_getenv }, { "setenv", l_setenv },
    { "unsetenv", l_unsetenv },{ "environ", l_environ },
    { "readfile", l_readfile }, { "stat", l_stat }, { "exists", l_exists },
    { "readdir", l_readdir },{ "load_kernel", l_load_kernel }, { "load_module", l_load_module },
    { "kernel", l_kernel }, { "boot", l_boot }, { "memmap", l_memmap },
    { "kms", l_kms }, { "kms_plan", l_kms_plan },
    { "gfx_screen", l_gfx_screen },
    { NULL, NULL }
};

/* ---- minimal 'require' ------------------------------------------------ */

static const char prelude[] =
    "package = { loaded = {}, path = '/boot/lua/?.lua' }\n"
    "function require(name)\n"
    "  local m = package.loaded[name]\n"
    "  if m ~= nil then return m end\n"
    "  local path = package.path:gsub('%?', (name:gsub('%.', '/')))\n"
    "  local src, err = loader.readfile(path)\n"
    "  if not src then error(\"module '\" .. name .. \"' not found (\" .. path .. \": \" .. tostring(err) .. \")\", 2) end\n"
    "  local fn, e = load(src, '@' .. path)\n"
    "  if not fn then error(e, 0) end\n"
    "  local r = fn(name)\n"
    "  if r == nil then r = true end\n"
    "  package.loaded[name] = r\n"
    "  return r\n"
    "end\n";

static int msgh(lua_State *L)
{
    const char *m = lua_tostring(L, 1);
    luaL_traceback(L, L, m ? m : "(error object)", 1);
    return 1;
}

static void *l_alloc(void *ud, void *ptr, size_t osize, size_t nsize)
{
    (void)ud; (void)osize;
    if (!nsize) { free(ptr); return NULL; }
    return realloc(ptr, nsize);
}

int loader_run(void)
{
    static const luaL_Reg libs[] = {
        { "_G", luaopen_base }, { LUA_TABLIBNAME, luaopen_table },
        { LUA_STRLIBNAME, luaopen_string }, { LUA_MATHLIBNAME, luaopen_math },
        { LUA_UTF8LIBNAME, luaopen_utf8 }, { LUA_COLIBNAME, luaopen_coroutine },
        { NULL, NULL }
    };
    char *src; size_t len;
    int r;

    lua_State *L = lua_newstate(l_alloc, NULL);
    if (!L) { printf("lua: out of memory\n"); return -1; }
    for (const luaL_Reg *l = libs; l->func; l++) {
        luaL_requiref(L, l->name, l->func, 1);
        lua_pop(L, 1);
    }
    luaL_newlib(L, loader_funcs);
    lua_pushstring(L, plat_name()); lua_setfield(L, -2, "platform");
    lua_pushstring(L, LOADER_VERSION); lua_setfield(L, -2, "version");
    lua_pushstring(L, LUA_RELEASE); lua_setfield(L, -2, "lua_version");
    lua_setglobal(L, "loader");

    if (luaL_dostring(L, prelude)) {
        printf("lua: %s\n", lua_tostring(L, -1));
        return -1;
    }
    r = fs_readall(LOADER_SCRIPT, &src, &len);
    if (r < 0) {
        printf("cannot read %s: %s\n", LOADER_SCRIPT, strerror(-r));
        return -1;
    }
    lua_pushcfunction(L, msgh);
    if (luaL_loadbuffer(L, src, len, "@" LOADER_SCRIPT) != LUA_OK || lua_pcall(L, 0, 0, -2) != LUA_OK) {
        printf("\n%s\n", lua_tostring(L, -1));
        free(src);
        return -1;
    }
    free(src);
    lua_close(L);
    return 0;
}
