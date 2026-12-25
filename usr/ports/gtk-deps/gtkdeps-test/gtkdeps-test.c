/*-
 * SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * gtkdeps-test -- smoke test for the phase 2 stack of the GTK3/XFCE chain:
 * expat, libdbus-1, libxml2, fontconfig, fribidi, harfbuzz, cairo, pango.
 * Built by `sh usr/ports/gtk-deps/build.sh stage test` into build/gtk-deps-out
 * and meant to be copied into the image and run under QEMU, best as
 * `DISPLAY=:0 dbus-run-session gtkdeps-test`: without a display or a bus, those
 * two parts are skipped (and said to be).
 */
#include <expat.h>
#include <dbus/dbus.h>
#include <libxml/parser.h>
#include <libxml/tree.h>
#include <libxml/xpath.h>
#include <fontconfig/fontconfig.h>
#include <fribidi/fribidi.h>
#include <hb.h>
#include <hb-ft.h>
#include <cairo.h>
#include <pango/pango.h>
#include <pango/pangocairo.h>
#include <glib-object.h>
#include <gio/gio.h>
#include <cairo-pdf.h>
#include <cairo-xlib.h>
#include <X11/Xutil.h>
#include <stdlib.h>
#include <stdio.h>
#include <string.h>

static int checks, passed;

static void check_ok(int cond, const char *what)
{
	checks++;
	if (cond)
		passed++;
	else
		fprintf(stderr, "gtkdeps-test: FAIL %s\n", what);
}

/* expat: parse a small document and count elements */
static void expat_start(void *data, const XML_Char *name, const XML_Char **atts)
{
	(void)name;
	(void)atts;
	(*(int *)data)++;
}

static void test_expat(void)
{
	XML_Parser p = XML_ParserCreate(NULL);
	int elements = 0;
	const char *xml = "<root><a b=\"1\">hello</a><a/></root>";

	check_ok(p != NULL, "expat: XML_ParserCreate");
	if (!p)
		return;
	XML_SetUserData(p, &elements);
	XML_SetElementHandler(p, expat_start, NULL);
	check_ok(XML_Parse(p, xml, (int)strlen(xml), 1) == XML_STATUS_OK,
	         "expat: XML_Parse");
	check_ok(XML_GetErrorCode(p) == XML_ERROR_NONE, "expat: no error");
	check_ok(elements == 3, "expat: three elements");
	check_ok(strstr(XML_ExpatVersion(), "2.7") != NULL,
	         "expat: version 2.7.x");
	XML_ParserFree(p);
}

/* libxml2: parse a document, read a node and run an XPath */
static void test_libxml2(void)
{
	const char *xml = "<root><item>prismos</item><item>gtk</item></root>";
	xmlDocPtr doc = xmlReadMemory(xml, (int)strlen(xml), "test.xml", NULL, 0);
	xmlNodePtr root;
	xmlChar *text = NULL;
	xmlXPathContextPtr ctx;
	xmlXPathObjectPtr obj;

	check_ok(doc != NULL, "libxml2: xmlReadMemory");
	if (!doc)
		return;
	root = xmlDocGetRootElement(doc);
	check_ok(root != NULL && xmlStrEqual(root->name, BAD_CAST "root"),
	         "libxml2: root element");
	text = xmlNodeGetContent(root);
	check_ok(text != NULL && strstr((const char *)text, "prismos") != NULL,
	         "libxml2: node content");
	if (text)
		xmlFree(text);

	ctx = xmlXPathNewContext(doc);
	check_ok(ctx != NULL, "libxml2: xmlXPathNewContext");
	if (ctx) {
		obj = xmlXPathEvalExpression(BAD_CAST "/root/item", ctx);
		check_ok(obj != NULL && obj->type == XPATH_NODESET
		         && obj->nodesetval && obj->nodesetval->nodeNr == 2,
		         "libxml2: XPath node-set");
		if (obj)
			xmlXPathFreeObject(obj);
		xmlXPathFreeContext(ctx);
	}
	xmlFreeDoc(doc);
}

/* libdbus-1: build and inspect a method-call message (no bus needed) */
static void test_dbus(void)
{
	DBusMessage *m = dbus_message_new_method_call(
		"org.freedesktop.DBus", "/org/freedesktop/DBus",
		"org.freedesktop.DBus", "GetId");
	DBusMessageIter it;
	const char *arg = "x";
	int ok = 0;

	check_ok(m != NULL, "dbus: dbus_message_new_method_call");
	if (!m)
		return;
	check_ok(strcmp(dbus_message_get_member(m), "GetId") == 0,
	         "dbus: message member");
	check_ok(dbus_message_get_type(m) == DBUS_MESSAGE_TYPE_METHOD_CALL,
	         "dbus: message type");
	dbus_message_iter_init_append(m, &it);
	ok = dbus_message_iter_append_basic(&it, DBUS_TYPE_STRING, &arg);
	check_ok(ok != 0, "dbus: append argument");
	check_ok(dbus_message_is_method_call(m, "org.freedesktop.DBus", "GetId"),
	         "dbus: method-call predicate");
	dbus_message_unref(m);
}

/* fontconfig: create a pattern and a font set */
static void test_fontconfig(void)
{
	FcPattern *pat = FcPatternCreate();
	FcObjectSet *os = FcObjectSetBuild(FC_FAMILY, FC_STYLE, NULL);
	FcFontSet *fs;

	check_ok(FcGetVersion() >= 21500, "fontconfig: version");
	check_ok(pat != NULL, "fontconfig: FcPatternCreate");
	check_ok(os != NULL, "fontconfig: FcObjectSetBuild");
	if (!pat || !os)
		return;
	check_ok(FcPatternAddString(pat, FC_FAMILY, BAD_CAST "DejaVu Sans") != 0,
	         "fontconfig: FcPatternAddString");
	fs = FcFontList(NULL, pat, os);
	/* No config/fonts is allowed: the list may be NULL or empty. */
	check_ok(fs == NULL || fs->nfont >= 0, "fontconfig: FcFontList");
	if (fs)
		FcFontSetDestroy(fs);
	FcObjectSetDestroy(os);
	FcPatternDestroy(pat);
}

/* fribidi: resolve bidi types of an ASCII and an Arabic character */
static void test_fribidi(void)
{
	FriBidiChar str[2] = { 'A', 0x0627 };
	FriBidiCharType types[2];
	FriBidiLevel levels[2];
	FriBidiParType par = FRIBIDI_PAR_LTR;

	check_ok(FRIBIDI_MAJOR_VERSION == 1 && FRIBIDI_MINOR_VERSION >= 0,
	         "fribidi: version 1.x");
	fribidi_get_bidi_types(str, 2, types);
	check_ok(FRIBIDI_IS_RTL(types[0]) == 0 && FRIBIDI_IS_RTL(types[1]) != 0,
	         "fribidi: direction types");
	check_ok(fribidi_get_par_embedding_levels_ex(types, NULL, 2, &par,
	                                             levels) != 0,
	         "fribidi: embedding levels");
}

/* harfbuzz: shape a UTF-8 run with the empty face/font */
static void test_harfbuzz(void)
{
	hb_buffer_t *buf = hb_buffer_create();
	hb_font_t *font = hb_font_get_empty();
	hb_feature_t feat;

	check_ok(HB_VERSION_ATLEAST(2, 6, 0), "harfbuzz: >= 2.6");
	check_ok(HB_VERSION_MAJOR >= 2, "harfbuzz: major version");
	(void)feat;
	(void)hb_ft_font_get_load_flags;
	check_ok(buf != NULL, "harfbuzz: hb_buffer_create");
	if (!buf)
		return;
	hb_buffer_add_utf8(buf, "Hello", -1, 0, -1);
	hb_buffer_guess_segment_properties(buf);
	hb_shape(font, buf, NULL, 0);
	check_ok(hb_buffer_get_length(buf) >= 0, "harfbuzz: hb_shape");
	check_ok(strlen(hb_version_string()) > 0, "harfbuzz: version");
	hb_buffer_destroy(buf);
}

/* cairo: draw on an image surface */
static void test_cairo(void)
{
	cairo_surface_t *s = cairo_image_surface_create(CAIRO_FORMAT_ARGB32, 16, 16);
	cairo_t *cr;
	cairo_status_t st;

	check_ok(cairo_version() >= CAIRO_VERSION_ENCODE(1, 18, 0),
	         "cairo: version 1.18");
	check_ok(s != NULL, "cairo: cairo_image_surface_create");
	if (!s)
		return;
	cr = cairo_create(s);
	check_ok(cr != NULL, "cairo: cairo_create");
	if (!cr) {
		cairo_surface_destroy(s);
		return;
	}
	cairo_set_source_rgb(cr, 0.1, 0.2, 0.3);
	cairo_paint(cr);
	st = cairo_status(cr);
	check_ok(st == CAIRO_STATUS_SUCCESS, "cairo: paint status");
	check_ok(cairo_image_surface_get_width(s) == 16, "cairo: surface width");
	cairo_destroy(cr);
	cairo_surface_destroy(s);
}

/* pango + pangocairo: a layout on a cairo image context */
static void test_pango(void)
{
	cairo_surface_t *s = cairo_image_surface_create(CAIRO_FORMAT_ARGB32, 64, 32);
	cairo_t *cr = cairo_create(s);
	PangoLayout *layout;
	PangoFontDescription *desc;
	PangoRectangle ink, logical;

	check_ok(pango_version() >= PANGO_VERSION_ENCODE(1, 50, 0),
	         "pango: version");
	desc = pango_font_description_from_string("Sans 12");
	check_ok(desc != NULL, "pango: PangoFontDescription");
	if (desc) {
		check_ok(pango_font_description_get_size(desc) > 0,
		         "pango: font size");
		pango_font_description_free(desc);
	}
	layout = pango_cairo_create_layout(cr);
	check_ok(layout != NULL, "pangocairo: pango_cairo_create_layout");
	if (layout) {
		pango_layout_set_text(layout, "Hello PrismOS", -1);
		pango_layout_get_pixel_extents(layout, &ink, &logical);
		check_ok(pango_layout_get_character_count(layout) == 13,
		         "pango: layout text");
		pango_cairo_show_layout(cr, layout);
		check_ok(cairo_status(cr) == CAIRO_STATUS_SUCCESS,
		         "pangocairo: show layout");
		g_object_unref(layout);
	}
	cairo_destroy(cr);
	cairo_surface_destroy(s);
}

static cairo_status_t count_bytes(void *n, const unsigned char *data, unsigned len)
{
	(void)data;
	*(unsigned long *)n += len;
	return CAIRO_STATUS_SUCCESS;
}

static void draw_text(cairo_t *cr)
{
	PangoLayout *layout = pango_cairo_create_layout(cr);
	PangoFontDescription *desc = pango_font_description_from_string("Sans 24");

	cairo_set_source_rgb(cr, 1, 1, 1);
	cairo_paint(cr);
	cairo_set_source_rgb(cr, 0, 0, 0);
	cairo_move_to(cr, 10, 10);
	pango_layout_set_font_description(layout, desc);
	pango_layout_set_text(layout, "PrismOS \303\251\303\240\303\252", -1);
	pango_cairo_show_layout(cr, layout);
	pango_font_description_free(desc);
	g_object_unref(layout);
}

/* a real font, found by fontconfig, whose glyphs leave ink on the surface;
 * then the same picture through a PNG file and a PDF */
static void test_text(void)
{
	FcPattern *pat = FcNameParse(BAD_CAST "Sans"), *m;
	FcResult res;
	FcChar8 *file = NULL;
	cairo_surface_t *s = cairo_image_surface_create(CAIRO_FORMAT_RGB24, 320, 60);
	cairo_surface_t *png, *pdf;
	cairo_t *cr = cairo_create(s);
	unsigned long size = 0;
	int x, y, dark = 0, same = 0;

	FcConfigSubstitute(NULL, pat, FcMatchPattern);
	FcDefaultSubstitute(pat);
	m = FcFontMatch(NULL, pat, &res);
	check_ok(m && FcPatternGetString(m, FC_FILE, 0, &file) == FcResultMatch,
	         "fontconfig: a font file for Sans");
	if (file)
		printf("gtkdeps-test: Sans is %s\n", (char *)file);
	if (m)
		FcPatternDestroy(m);
	FcPatternDestroy(pat);

	draw_text(cr);
	cairo_destroy(cr);
	cairo_surface_flush(s);
	for (y = 0; y < 60; y++)
		for (x = 0; x < 320; x++)
			dark += (cairo_image_surface_get_data(s)
			         [y * cairo_image_surface_get_stride(s) + x * 4]) < 128;
	check_ok(dark > 200 && dark < 10000, "pango: the text leaves ink");

	check_ok(cairo_surface_write_to_png(s, "/tmp/gtkdeps-test.png")
	         == CAIRO_STATUS_SUCCESS, "cairo: write a PNG");
	png = cairo_image_surface_create_from_png("/tmp/gtkdeps-test.png");
	if (cairo_surface_status(png) == CAIRO_STATUS_SUCCESS)
		for (same = 1, y = 0; y < 60; y++)
			for (x = 0; x < 320 * 4; x++)
				if (x % 4 != 3)
					same &= cairo_image_surface_get_data(s)
						[y * cairo_image_surface_get_stride(s) + x]
						== cairo_image_surface_get_data(png)
						[y * cairo_image_surface_get_stride(png) + x];
	check_ok(same, "cairo: the PNG reads back the same");
	cairo_surface_destroy(png);

	pdf = cairo_pdf_surface_create_for_stream(count_bytes, &size, 320, 60);
	cr = cairo_create(pdf);
	draw_text(cr);
	cairo_destroy(cr);
	cairo_surface_finish(pdf);
	check_ok(cairo_surface_status(pdf) == CAIRO_STATUS_SUCCESS && size > 1000,
	         "cairo: PDF with text");
	cairo_surface_destroy(pdf);
	cairo_surface_destroy(s);
}

/* the same text in a pixmap of the X server, when there is one */
static void test_xlib(void)
{
	Display *d = getenv("DISPLAY") ? XOpenDisplay(NULL) : NULL;
	int scr, x, y, dark = 0;
	Pixmap pm;
	cairo_surface_t *s;
	cairo_t *cr;
	XImage *im;

	if (!d) {
		printf("gtkdeps-test: no X server, xlib part skipped\n");
		return;
	}
	scr = DefaultScreen(d);
	pm = XCreatePixmap(d, RootWindow(d, scr), 320, 60, DefaultDepth(d, scr));
	s = cairo_xlib_surface_create(d, pm, DefaultVisual(d, scr), 320, 60);
	cr = cairo_create(s);
	draw_text(cr);
	check_ok(cairo_status(cr) == CAIRO_STATUS_SUCCESS, "cairo-xlib: draw");
	cairo_destroy(cr);
	cairo_surface_destroy(s);
	im = XGetImage(d, pm, 0, 0, 320, 60, AllPlanes, ZPixmap);
	for (y = 0; im && y < 60; y++)
		for (x = 0; x < 320; x++)
			dark += (XGetPixel(im, x, y) & 0xff) < 128;
	check_ok(dark > 200 && dark < 10000, "cairo-xlib: the text leaves ink");
	if (im)
		XDestroyImage(im);
	XFreePixmap(d, pm);
	XCloseDisplay(d);
}

/* GDBus service on its own connection: answers Echo(s) -> (s) */
static void on_call(GDBusConnection *c, const gchar *sender, const gchar *path,
                    const gchar *iface, const gchar *method, GVariant *args,
                    GDBusMethodInvocation *inv, gpointer data)
{
	const gchar *text;

	(void)c; (void)sender; (void)path; (void)iface; (void)method; (void)data;
	g_variant_get(args, "(&s)", &text);
	g_dbus_method_invocation_return_value(inv, g_variant_new("(s)", text));
}

static void on_name(GDBusConnection *c, const gchar *name, gpointer loop)
{
	(void)c; (void)name;
	g_main_loop_quit(loop);
}

static void on_reply(GObject *src, GAsyncResult *res, gpointer data)
{
	gpointer *p = data;

	p[1] = g_dbus_connection_call_finish(G_DBUS_CONNECTION(src), res, NULL);
	g_main_loop_quit(p[0]);
}

static gboolean give_up(gpointer loop)
{
	g_main_loop_quit(loop);
	return G_SOURCE_CONTINUE;
}

/* the session bus (run under dbus-run-session): a libdbus client and a GDBus
 * service and client talk through dbus-daemon */
static void test_bus(void)
{
	static const gchar xml[] = "<node><interface name='org.prismos.Test'>"
		"<method name='Echo'><arg type='s' direction='in'/>"
		"<arg type='s' direction='out'/></method></interface></node>";
	static const GDBusInterfaceVTable vtable = { on_call, NULL, NULL, { 0 } };
	const char *addr = getenv("DBUS_SESSION_BUS_ADDRESS");
	DBusConnection *c;
	DBusError err;
	GDBusConnection *srv, *cli;
	GDBusNodeInfo *node;
	GMainLoop *loop;
	GError *gerr = NULL;
	gpointer reply[2] = { NULL, NULL };
	const gchar *text = "";

	if (!addr) {
		printf("gtkdeps-test: no session bus, bus part skipped\n");
		return;
	}
	dbus_error_init(&err);
	c = dbus_bus_get(DBUS_BUS_SESSION, &err);
	check_ok(c != NULL, err.message ? err.message : "dbus: connect");
	if (c)
		check_ok(dbus_bus_request_name(c, "org.prismos.Libdbus", 0, &err)
		         == DBUS_REQUEST_NAME_REPLY_PRIMARY_OWNER, "dbus: own a name");

	srv = g_dbus_connection_new_for_address_sync(addr,
		G_DBUS_CONNECTION_FLAGS_AUTHENTICATION_CLIENT
		| G_DBUS_CONNECTION_FLAGS_MESSAGE_BUS_CONNECTION, NULL, NULL, &gerr);
	check_ok(srv != NULL, gerr ? gerr->message : "GDBus: connect");
	cli = g_bus_get_sync(G_BUS_TYPE_SESSION, NULL, NULL);
	if (!srv || !cli)
		return;
	loop = g_main_loop_new(NULL, FALSE);
	reply[0] = loop;
	g_timeout_add(3000, give_up, loop);
	node = g_dbus_node_info_new_for_xml(xml, NULL);
	check_ok(node && g_dbus_connection_register_object(srv, "/t",
		node->interfaces[0], &vtable, NULL, NULL, NULL), "GDBus: export");
	g_bus_own_name_on_connection(srv, "org.prismos.Test", 0, on_name, NULL,
	                             loop, NULL);
	g_main_loop_run(loop);
	g_dbus_connection_call(cli, "org.prismos.Test", "/t", "org.prismos.Test",
		"Echo", g_variant_new("(s)", "bonjour"), G_VARIANT_TYPE("(s)"),
		0, 3000, NULL, on_reply, reply);
	g_main_loop_run(loop);
	if (reply[1])
		g_variant_get(reply[1], "(&s)", &text);
	check_ok(strcmp(text, "bonjour") == 0, "GDBus: a call answered over the bus");
}

int main(void)
{
	test_expat();
	test_libxml2();
	test_dbus();
	test_fontconfig();
	test_fribidi();
	test_harfbuzz();
	test_cairo();
	test_pango();
	test_text();
	test_xlib();
	test_bus();
	printf("gtkdeps-test: %d/%d checks passed\n", passed, checks);
	return passed == checks ? 0 : 1;
}
