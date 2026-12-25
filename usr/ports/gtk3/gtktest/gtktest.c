/*-
 * SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * gtktest -- smoke test for the GTK3 port.  Built by
 * `sh usr/ports/gtk3/build.sh stage test` into build/gtk3-out, to be copied
 * into the image and run on the X server: `DISPLAY=:0 gtktest`.
 *
 * It opens a window, waits until it is drawn, clicks its button and types
 * in its entry with XTest events, and looks at the pixels.  `gtktest stay` leaves
 * the window open.
 */
#include <gtk/gtk.h>
#include <gdk/gdkx.h>
#include <X11/extensions/XTest.h>
#include <X11/keysym.h>
#include <string.h>

static int checks, passed, clicks;

static void check_ok(gboolean cond, const char *what)
{
	checks++;
	if (cond)
		passed++;
	else
		g_printerr("gtktest: FAIL %s\n", what);
}

static void on_click(GtkButton *b, gpointer label)
{
	(void)b;
	clicks++;
	gtk_label_set_text(GTK_LABEL(label), "Cliqué : ça marche, déjà prêt");
}

static gboolean on_draw(GtkWidget *w, cairo_t *cr, gpointer drawn)
{
	(void)w;
	(void)cr;
	*(gboolean *)drawn = TRUE;
	return FALSE;
}

static gboolean stop(gpointer data)
{
	*(gboolean *)data = TRUE;
	return G_SOURCE_REMOVE;
}

/* run the main loop until *flag is set (if any), at most ms */
static void spin(const gboolean *flag, guint ms)
{
	gboolean late = FALSE;
	guint id = g_timeout_add(ms, stop, &late);

	while (!late && !(flag && *flag))
		gtk_main_iteration();
	if (!late)
		g_source_remove(id);
}

/* how many different colours the window shows: text is antialiased, a window
 * that was not drawn has one or two */
static guint colours(GtkWidget *win)
{
	GdkWindow *gw = gtk_widget_get_window(win);
	int w = gdk_window_get_width(gw), h = gdk_window_get_height(gw), x, y;
	GdkPixbuf *p = gdk_pixbuf_get_from_window(gw, 0, 0, w, h);
	GHashTable *seen = g_hash_table_new(NULL, NULL);
	guint n;

	for (y = 0; p && y < h; y++)
		for (x = 0; x < w; x++) {
			const guchar *c = gdk_pixbuf_read_pixels(p)
				+ y * gdk_pixbuf_get_rowstride(p)
				+ x * gdk_pixbuf_get_n_channels(p);

			g_hash_table_add(seen, GINT_TO_POINTER(
				c[0] << 16 | c[1] << 8 | c[2]));
		}
	n = g_hash_table_size(seen);
	g_hash_table_destroy(seen);
	if (p) {
		check_ok(gdk_pixbuf_save(p, "/tmp/gtktest.png", "png", NULL, NULL),
		         "gdk-pixbuf writes a PNG");
		g_object_unref(p);
	}
	return n;
}

static void click(GtkWidget *win, GtkWidget *w)
{
	Display *d = GDK_WINDOW_XDISPLAY(gtk_widget_get_window(win));
	int x, y;

	gtk_widget_translate_coordinates(w, win,
		gtk_widget_get_allocated_width(w) / 2,
		gtk_widget_get_allocated_height(w) / 2, &x, &y);
	XWarpPointer(d, None, GDK_WINDOW_XID(gtk_widget_get_window(win)),
	             0, 0, 0, 0, x, y);
	XFlush(d);
	spin(NULL, 200);
	XTestFakeButtonEvent(d, 1, True, 0);
	XTestFakeButtonEvent(d, 1, False, 20);
	XFlush(d);
}

static void key(KeySym sym)
{
	Display *d = GDK_DISPLAY_XDISPLAY(gdk_display_get_default());
	KeyCode k = XKeysymToKeycode(d, sym);

	XTestFakeKeyEvent(d, k, True, 0);
	XTestFakeKeyEvent(d, k, False, 20);
	XFlush(d);
}

int main(int argc, char **argv)
{
	GtkWidget *win, *box, *label, *button, *entry, *icon;
	gboolean drawn = FALSE;
	GdkPixbuf *p;
	guint n;

	if (!gtk_init_check(&argc, &argv)) {
		g_printerr("gtktest: no display (set DISPLAY)\n");
		return 2;
	}
	check_ok(GDK_IS_X11_DISPLAY(gdk_display_get_default()), "the X11 backend");

	win = gtk_window_new(GTK_WINDOW_TOPLEVEL);
	gtk_window_set_title(GTK_WINDOW(win), "GTK 3 sur PrismOS");
	gtk_container_set_border_width(GTK_CONTAINER(win), 12);
	box = gtk_box_new(GTK_ORIENTATION_VERTICAL, 8);
	label = gtk_label_new("Bonjour, à bientôt, forêt, où");
	button = gtk_button_new_with_label("Cliquer");
	entry = gtk_entry_new();
	icon = gtk_image_new_from_icon_name("dialog-information", GTK_ICON_SIZE_DIALOG);
	gtk_container_add(GTK_CONTAINER(win), box);
	gtk_box_pack_start(GTK_BOX(box), icon, FALSE, FALSE, 0);
	gtk_box_pack_start(GTK_BOX(box), label, FALSE, FALSE, 0);
	gtk_box_pack_start(GTK_BOX(box), button, FALSE, FALSE, 0);
	gtk_box_pack_start(GTK_BOX(box), entry, FALSE, FALSE, 0);
	g_signal_connect(button, "clicked", G_CALLBACK(on_click), label);
	g_signal_connect_after(win, "draw", G_CALLBACK(on_draw), &drawn);
	g_signal_connect(win, "destroy", G_CALLBACK(gtk_main_quit), NULL);
	gtk_widget_show_all(box);
	/* without a position of the user's choice twm waits for a click to place
	 * the window, and holds the X server meanwhile */
	G_GNUC_BEGIN_IGNORE_DEPRECATIONS
	gtk_window_parse_geometry(GTK_WINDOW(win), "360x200+1100+200");
	G_GNUC_END_IGNORE_DEPRECATIONS
	gtk_widget_show_all(win);
	spin(&drawn, 8000);
	check_ok(drawn, "the window is drawn");
	spin(NULL, 300);

	/* the theme's icon, from the files compiled into GTK or an icon theme */
	p = gtk_icon_theme_load_icon(gtk_icon_theme_get_default(),
	                             "image-missing", 16, 0, NULL);
	check_ok(p != NULL, "an icon of the theme");
	g_clear_object(&p);

	/* the server's own pointer and keyboard, through XTest */
	click(win, button);
	spin(NULL, 300);
	check_ok(clicks == 1, "the button got one click");
	click(win, entry);
	spin(NULL, 300);
	key(XK_o);
	key(XK_k);
	spin(NULL, 300);
	check_ok(strcmp(gtk_entry_get_text(GTK_ENTRY(entry)), "ok") == 0,
	         "the entry got the keys");
	spin(NULL, 300);
	n = colours(win);
	g_print("gtktest: %u colours in the window\n", n);
	check_ok(n > 30, "text and widgets are visible");

	g_print("gtktest: %d/%d checks passed (GTK %u.%u.%u)\n", passed, checks,
	        gtk_get_major_version(), gtk_get_minor_version(),
	        gtk_get_micro_version());
	if (argc > 1)
		gtk_main();
	return passed == checks ? 0 : 1;
}
