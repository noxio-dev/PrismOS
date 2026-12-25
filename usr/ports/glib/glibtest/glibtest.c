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

static int checks, passed;

static void check_ok(int cond, const char *what)
{
	checks++;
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
static void test_mainloop(void)
{
	GMainLoop *loop = g_main_loop_new(NULL, FALSE);
	gboolean fired = FALSE;

	g_timeout_add(10, timeout_cb, &fired);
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

int main(void)
{
	test_glib();
	test_mainloop();
	test_gobject();
	test_gio();
	test_gmodule();

	g_print("glibtest: %d/%d checks passed (GLib %u.%u.%u)\n",
	        passed, checks, glib_major_version, glib_minor_version,
	        glib_micro_version);
	return passed == checks ? 0 : 1;
}
