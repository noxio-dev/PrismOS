/*-
 * SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * glibtest -- smoke test for the GLib/GObject/GIO/GModule port.
 * Built by `sh usr/ports/glib/build.sh stage test` into build/glib-out and
 * meant to be copied into the image and run under QEMU.
 */
#include <glib.h>
#include <glib/gstdio.h>
#include <gmodule.h>
#include <gio/gio.h>
#include <gobject/gobject.h>
#include <string.h>
#include <gio/gunixsocketaddress.h>
#include <unistd.h>

static int checks, passed, verbose;

static void check_ok(int cond, const char *what)
{
	checks++;
	if (verbose)
		g_printerr("glibtest: %s %s\n", cond ? "ok" : "--", what);
	if (cond)
		passed++;
	else
		g_printerr("glibtest: FAIL %s\n", what);
}

/* GLib core: strings, GHashTable, UTF-8 and I/O */
static void test_glib(void)
{
	gsize len = 0;
	gchar *s = g_strdup("héllo");
	gchar *up = g_utf8_strup(s, -1);
	GHashTable *h = g_hash_table_new(g_str_hash, g_str_equal);
	gpointer v;

	check_ok(up && strcmp(up, "HÉLLO") == 0, "g_utf8_strup");
	check_ok(g_utf8_validate(up, -1, NULL), "g_utf8_validate");
	g_free(up);
	g_free(s);

	g_hash_table_insert(h, (gpointer)"one", GINT_TO_POINTER(1));
	g_hash_table_insert(h, (gpointer)"two", GINT_TO_POINTER(2));
	v = g_hash_table_lookup(h, "two");
	check_ok(v && GPOINTER_TO_INT(v) == 2, "g_hash_table");
	check_ok(g_hash_table_size(h) == 2, "g_hash_table_size");
	g_hash_table_destroy(h);

	{
		gchar *base = g_build_filename("/tmp", "glibtest-XXXXXX", NULL);
		gchar *dir = g_mkdtemp(base);
		gchar *file;

		check_ok(dir != NULL, "g_mkdtemp");
		if (dir) {
			gchar *data = g_strdup("prismos\n");
			file = g_build_filename(dir, "probe.txt", NULL);
			check_ok(g_file_set_contents(file, data, -1, NULL),
			         "g_file_set_contents");
			g_free(data);
			data = NULL;
			check_ok(g_file_get_contents(file, &data, &len, NULL),
			         "g_file_get_contents");
			check_ok(data && len == 8 && memcmp(data, "prismos\n", 8) == 0,
			         "file contents");
			g_free(data);
			g_remove(file);
			g_free(file);
			g_rmdir(dir);
		}
		g_free(base);
	}
}

static gboolean timeout_cb(gpointer data)
{
	*(gboolean *)data = TRUE;
	return G_SOURCE_REMOVE;
}

/* GLib main loop */
static gboolean quit_cb(gpointer loop)
{
	g_main_loop_quit(loop);
	return G_SOURCE_REMOVE;
}

static void test_mainloop(void)
{
	GMainLoop *loop = g_main_loop_new(NULL, FALSE);
	gboolean fired = FALSE;

	g_timeout_add(10, timeout_cb, &fired);
	g_timeout_add(50, quit_cb, loop);
	g_main_loop_run(loop);
	check_ok(fired, "g_main_loop + g_timeout_add");
	g_main_loop_unref(loop);
}

/* GObject: a tiny class with a property */
typedef struct { GObject parent; gchar *name; } TestObj;
typedef struct { GObjectClass parent_class; } TestObjClass;

G_DEFINE_TYPE(TestObj, test_obj, G_TYPE_OBJECT)

enum { PROP_0, PROP_NAME };

static void test_obj_set_property(GObject *obj, guint id,
                                  const GValue *value, GParamSpec *pspec)
{
	TestObj *self = (TestObj *)obj;

	(void)pspec;
	switch (id) {
	case PROP_NAME:
		g_free(self->name);
		self->name = g_value_dup_string(value);
		break;
	default:
		G_OBJECT_WARN_INVALID_PROPERTY_ID(obj, id, pspec);
	}
}

static void test_obj_get_property(GObject *obj, guint id,
                                  GValue *value, GParamSpec *pspec)
{
	TestObj *self = (TestObj *)obj;

	(void)pspec;
	switch (id) {
	case PROP_NAME:
		g_value_set_string(value, self->name);
		break;
	default:
		G_OBJECT_WARN_INVALID_PROPERTY_ID(obj, id, pspec);
	}
}

static void test_obj_finalize(GObject *obj)
{
	TestObj *self = (TestObj *)obj;

	g_free(self->name);
	G_OBJECT_CLASS(test_obj_parent_class)->finalize(obj);
}

static void test_obj_class_init(TestObjClass *klass)
{
	GObjectClass *gobject_class = G_OBJECT_CLASS(klass);

	gobject_class->set_property = test_obj_set_property;
	gobject_class->get_property = test_obj_get_property;
	gobject_class->finalize = test_obj_finalize;
	g_object_class_install_property(gobject_class, PROP_NAME,
		g_param_spec_string("name", "Name", "Test name", NULL,
		                    G_PARAM_READWRITE | G_PARAM_STATIC_STRINGS));
	g_signal_new("ping", G_TYPE_FROM_CLASS(klass), G_SIGNAL_RUN_LAST, 0,
	             NULL, NULL, NULL, G_TYPE_NONE, 0);
}

static void test_obj_init(TestObj *self)
{
	self->name = NULL;
}

static gboolean signal_hit;
static void on_ping(GObject *obj, gpointer data)
{
	(void)obj;
	*(gboolean *)data = TRUE;
}

static void test_gobject(void)
{
	TestObj *obj = g_object_new(test_obj_get_type(), "name", "prismos", NULL);
	gchar *name = NULL;

	g_object_get(obj, "name", &name, NULL);
	check_ok(name && strcmp(name, "prismos") == 0, "GObject property");
	g_free(name);
	check_ok(G_TYPE_FROM_INSTANCE(obj) == test_obj_get_type(), "GType");
	g_signal_connect(obj, "ping", G_CALLBACK(on_ping), &signal_hit);
	signal_hit = FALSE;
	g_signal_emit_by_name(obj, "ping");
	check_ok(signal_hit, "GSignal");
	g_object_unref(obj);
}

/* GIO: GFile over a path and a memory stream */
static void test_gio(void)
{
	GFile *file = g_file_new_for_path("/usr/bin");
	gchar *path = g_file_get_path(file);
	GMemoryOutputStream *mos = (GMemoryOutputStream *)g_memory_output_stream_new_resizable();
	GOutputStream *out = G_OUTPUT_STREAM(mos);
	gchar *data = NULL;
	gsize size = 0;
	GError *err = NULL;
	gboolean ok;

	check_ok(path && strcmp(path, "/usr/bin") == 0, "GFile path");
	g_free(path);
	g_object_unref(file);

	ok = g_output_stream_write_all(out, "gio", 3, NULL, NULL, &err);
	check_ok(ok && err == NULL, "GMemoryOutputStream write");
	/* the data can only be stolen from a closed stream */
	check_ok(g_output_stream_close(out, NULL, NULL), "GMemoryOutputStream close");
	data = g_memory_output_stream_steal_data(mos);
	size = g_memory_output_stream_get_data_size(mos);
	check_ok(data && size == 3 && memcmp(data, "gio", 3) == 0,
	         "GMemoryOutputStream data");
	g_free(data);
	if (err)
		g_error_free(err);
	g_object_unref(mos);
}

/* GModule: resolve a symbol of this very executable */
static void test_gmodule(void)
{
	GModule *self = g_module_open(NULL, G_MODULE_BIND_LAZY);
	gpointer sym = NULL;

	check_ok(self != NULL, "g_module_open(NULL)");
	if (self) {
		check_ok(g_module_symbol(self, "g_strdup", &sym),
		         "g_module_symbol(g_strdup)");
		g_module_close(self);
	}
}

/* Threads: a pool of workers, a queue, and a wakeup of the main loop */
static gpointer thread_main(gpointer loop)
{
	g_usleep(20000);
	g_idle_add(quit_cb, loop);
	return GINT_TO_POINTER(42);
}

static void pool_main(gpointer data, gpointer sum)
{
	g_atomic_int_add((gint *)sum, GPOINTER_TO_INT(data));
}

static gboolean expired;
static gboolean expire_cb(gpointer loop)
{
	expired = TRUE;
	g_main_loop_quit(loop);
	return G_SOURCE_REMOVE;
}

/* run the loop until something quits it, at most ms */
static gboolean run_loop(GMainLoop *loop, guint ms)
{
	guint id = g_timeout_add(ms, expire_cb, loop);

	expired = FALSE;
	g_main_loop_run(loop);
	if (!expired)
		g_source_remove(id);
	return !expired;
}

static void test_threads(void)
{
	GMainLoop *loop = g_main_loop_new(NULL, FALSE);
	GThread *t = g_thread_new("worker", thread_main, loop);
	gint sum = 0, i;
	GThreadPool *pool;

	check_ok(run_loop(loop, 3000), "main loop woken by a thread");
	check_ok(GPOINTER_TO_INT(g_thread_join(t)) == 42, "g_thread_join");
	g_main_loop_unref(loop);

	pool = g_thread_pool_new(pool_main, &sum, 4, FALSE, NULL);
	for (i = 1; i <= 100; i++)
		g_thread_pool_push(pool, GINT_TO_POINTER(i), NULL);
	g_thread_pool_free(pool, FALSE, TRUE);
	check_ok(sum == 5050, "GThreadPool");
}

/* Child processes, with and without a main loop */
static void child_cb(GPid pid, gint status, gpointer loop)
{
	check_ok(g_spawn_check_wait_status(status, NULL), "child exit status");
	g_spawn_close_pid(pid);
	g_main_loop_quit(loop);
}

static void test_spawn(void)
{
	gchar *argv[] = { "sh", "-c", "echo out; echo err >&2", NULL };
	gchar *quiet[] = { "true", NULL };
	gchar *out = NULL, *err = NULL;
	gint status = -1;
	GPid pid;
	GMainLoop *loop = g_main_loop_new(NULL, FALSE);

	check_ok(g_spawn_sync(NULL, argv, NULL, G_SPAWN_SEARCH_PATH, NULL, NULL,
	                      &out, &err, &status, NULL) && status == 0,
	         "g_spawn_sync");
	check_ok(g_strcmp0(out, "out\n") == 0 && g_strcmp0(err, "err\n") == 0,
	         "g_spawn_sync output");
	g_free(out);
	g_free(err);
	if (g_spawn_async(NULL, quiet, NULL,
	                  G_SPAWN_SEARCH_PATH | G_SPAWN_DO_NOT_REAP_CHILD,
	                  NULL, NULL, &pid, NULL)) {
		g_child_watch_add(pid, child_cb, loop);
		check_ok(run_loop(loop, 3000), "g_child_watch_add");
	} else
		check_ok(FALSE, "g_spawn_async");
	g_main_loop_unref(loop);
}

/* Text: charset conversion and PCRE2 behind GRegex */
static void test_text(void)
{
	gchar *l1 = g_convert("\303\251", -1, "ISO-8859-1", "UTF-8", NULL, NULL, NULL);
	gchar *re = g_regex_match_simple("^pr.sm\\w+$", "prismos", 0, 0) ? "y" : "n";
	GDateTime *now = g_date_time_new_now_local();

	check_ok(l1 && strcmp(l1, "\351") == 0, "g_convert");
	check_ok(*re == 'y', "GRegex");
	check_ok(now && g_date_time_get_year(now) >= 2024, "GDateTime");
	check_ok(g_get_charset(NULL), "the locale is UTF-8");
	g_free(l1);
	if (now)
		g_date_time_unref(now);
}

/* What GDBus is made of: GTask workers, unix sockets, credentials */
static void read_cb(GObject *src, GAsyncResult *res, gpointer loop)
{
	gchar *data = NULL;
	gsize len = 0;

	check_ok(g_file_load_contents_finish(G_FILE(src), res, &data, &len, NULL, NULL)
	         && len > 0, "g_file_load_contents_async");
	g_free(data);
	g_main_loop_quit(loop);
}

static void test_async(void)
{
	GMainLoop *loop = g_main_loop_new(NULL, FALSE);
	GFile *file = g_file_new_for_path("/etc/passwd");
	GSocketAddress *addr = g_unix_socket_address_new("/tmp/glibtest.sock");
	GSocketListener *l = g_socket_listener_new();
	GSocketClient *c = g_socket_client_new();
	GSocketConnection *a = NULL, *b = NULL;
	GError *err = NULL;
	gchar buf[4] = "";

	g_file_load_contents_async(file, NULL, read_cb, loop);
	check_ok(run_loop(loop, 3000), "async read completes");
	g_object_unref(file);
	g_main_loop_unref(loop);

	g_unlink("/tmp/glibtest.sock");
	if (g_socket_listener_add_address(l, addr, G_SOCKET_TYPE_STREAM,
	                                  G_SOCKET_PROTOCOL_DEFAULT, NULL, NULL, &err))
		a = g_socket_client_connect(c, G_SOCKET_CONNECTABLE(addr), NULL, &err);
	if (a)
		b = g_socket_listener_accept(l, NULL, NULL, &err);
	check_ok(a && b, err ? err->message : "unix socket");
	if (a && b) {
		GCredentials *cred = g_socket_get_credentials(
			g_socket_connection_get_socket(b), NULL);

		check_ok(g_output_stream_write_all(
			g_io_stream_get_output_stream(G_IO_STREAM(a)), "bus", 3, NULL, NULL, NULL)
			&& g_input_stream_read(g_io_stream_get_input_stream(G_IO_STREAM(b)),
			                       buf, 3, NULL, NULL) == 3
			&& memcmp(buf, "bus", 3) == 0, "unix socket data");
		check_ok(cred && g_credentials_get_unix_pid(cred, NULL) == getpid(),
		         "peer credentials");
		g_clear_object(&cred);
	}
	g_clear_error(&err);
	g_clear_object(&a);
	g_clear_object(&b);
	g_object_unref(c);
	g_object_unref(l);
	g_object_unref(addr);
	g_unlink("/tmp/glibtest.sock");
}

/* A file monitor sees a change; without inotify GLib polls every 5 s */
static void changed_cb(GFileMonitor *m, GFile *f, GFile *o, GFileMonitorEvent e,
                       gpointer loop)
{
	(void)m; (void)f; (void)o; (void)e;
	g_main_loop_quit(loop);
}

static gboolean touch_cb(gpointer path)
{
	g_file_set_contents(path, "changed", -1, NULL);
	return G_SOURCE_REMOVE;
}

static void test_monitor(void)
{
	GMainLoop *loop = g_main_loop_new(NULL, FALSE);
	GFile *file = g_file_new_for_path("/tmp/glibtest.mon");
	GFileMonitor *m;

	g_file_set_contents("/tmp/glibtest.mon", "x", 1, NULL);
	m = g_file_monitor_file(file, G_FILE_MONITOR_NONE, NULL, NULL);
	check_ok(m != NULL, "g_file_monitor_file");
	if (m) {
		g_signal_connect(m, "changed", G_CALLBACK(changed_cb), loop);
		g_timeout_add(1000, touch_cb, (gpointer)"/tmp/glibtest.mon");
		check_ok(run_loop(loop, 15000), "file monitor event");
		g_object_unref(m);
	}
	g_unlink("/tmp/glibtest.mon");
	g_object_unref(file);
	g_main_loop_unref(loop);
}

static const struct {
	const char *name;
	void (*run)(void);
} parts[] = {
	{ "glib", test_glib },		{ "mainloop", test_mainloop },
	{ "gobject", test_gobject },	{ "gio", test_gio },
	{ "gmodule", test_gmodule },	{ "threads", test_threads },
	{ "spawn", test_spawn },	{ "text", test_text },
	{ "async", test_async },	{ "monitor", test_monitor },
};

/* glibtest [part...]: every part by default; naming parts lists each check */
int main(int argc, char **argv)
{
	gsize i;
	int a;

	verbose = argc > 1;
	for (i = 0; i < G_N_ELEMENTS(parts); i++) {
		gboolean want = argc < 2;

		for (a = 1; a < argc; a++)
			want |= strcmp(argv[a], parts[i].name) == 0;
		if (want)
			parts[i].run();
	}

	g_print("glibtest: %d/%d checks passed (GLib %u.%u.%u)\n",
	        passed, checks, glib_major_version, glib_minor_version,
	        glib_micro_version);
	return passed == checks ? 0 : 1;
}
