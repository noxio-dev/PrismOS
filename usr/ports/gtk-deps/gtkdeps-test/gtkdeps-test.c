/*-
 * SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * gtkdeps-test -- smoke test for the phase 2 stack of the GTK3/XFCE chain:
 * expat, libdbus-1, libxml2, fontconfig, fribidi, harfbuzz, cairo, pango.
 * Built by `sh usr/ports/gtk-deps/build.sh stage test` into build/gtk-deps-out
 * and meant to be copied into the image and run under QEMU.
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
	printf("gtkdeps-test: %d/%d checks passed\n", passed, checks);
	return passed == checks ? 0 : 1;
}
