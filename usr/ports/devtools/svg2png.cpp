// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// svg2png -- the two programs that draw XFCE's pictures, on LunaSVG, with only
// the options usr/ports/xfce uses:
//   rsvg-convert [-w W] [-h H] -o PNG SVG
//   gtk-encode-symbolic-svg -o DIR SVG WxH      writes DIR/NAME.symbolic.png
#include <algorithm>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <unistd.h>

#include <lunasvg.h>

using lunasvg::Bitmap;
using lunasvg::Document;

static std::string prog;

[[noreturn]] static void die(const std::string &what)
{
	std::fprintf(stderr, "%s: %s\n", prog.c_str(), what.c_str());
	std::exit(1);
}

static std::unique_ptr<Document> load(const std::string &path)
{
	auto doc = Document::loadFromFile(path);
	if (!doc || doc->width() <= 0 || doc->height() <= 0)
		die(path + ": not a picture");
	return doc;
}

// GTK recolours a symbolic icon from this file: the alpha is the icon's, and
// red, green, blue say how much of a pixel has the "success", "warning" and
// "error" colour (the rest has the text's).  As GTK's own program does, draw it
// three times, each time with one of them in red and all else in green.
// Bitmap has its colours multiplied by the alpha, on both sides.
static Bitmap symbolic(const std::string &path, int w, int h)
{
	static const char *const classes[3] = { ".success", ".warning", ".error" };
	Bitmap out(w, h);

	out.clear(0);
	for (int plane = 0; plane < 3; plane++) {
		auto doc = load(path);
		std::string css = "rect,circle,path { fill: #00ff00 !important; }\n";
		for (int c = 0; c < 3; c++)
			css += std::string(classes[c]) + " { fill: " + (c == plane ? "#ff0000" : "#00ff00") + " !important; }\n";
		doc->applyStyleSheet(css);

		float scale = std::min(w / doc->width(), h / doc->height());
		int dw = std::clamp(int(std::lround(doc->width() * scale)), 1, w);
		int dh = std::clamp(int(std::lround(doc->height() * scale)), 1, h);
		Bitmap one = doc->renderToBitmap(dw, dh);
		if (one.isNull())
			die(path + ": cannot be drawn");
		for (int y = 0; y < dh; y++) {
			auto src = reinterpret_cast<const uint32_t *>(one.data() + y * one.stride());
			auto dst = reinterpret_cast<uint32_t *>(out.data() + y * out.stride());
			for (int x = 0; x < dw; x++) {
				if (plane == 0)
					dst[x] = src[x] & 0xff000000;
				uint32_t red = std::min(src[x] >> 16 & 0xff, dst[x] >> 24);
				dst[x] |= red << (16 - 8 * plane);
			}
		}
	}
	return out;
}

int main(int argc, char **argv)
{
	std::string output;
	int w = -1, h = -1, opt;

	prog = argv[0];
	prog.erase(0, prog.rfind('/') + 1);
	bool sym = prog == "gtk-encode-symbolic-svg";
	while ((opt = getopt(argc, argv, sym ? "o:" : "o:w:h:")) != -1)
		switch (opt) {
		case 'o': output = optarg; break;
		case 'w': w = std::atoi(optarg); break;
		case 'h': h = std::atoi(optarg); break;
		default: return 2;
		}
	if (output.empty() || argc - optind != (sym ? 2 : 1))
		die(sym ? "usage: -o DIR SVG WxH" : "usage: [-w W] [-h H] -o PNG SVG");

	std::string path = argv[optind];
	Bitmap picture;
	if (sym) {
		if (std::sscanf(argv[optind + 1], "%dx%d", &w, &h) != 2 || w <= 0 || h <= 0)
			die("bad size");
		std::string name = path.substr(path.rfind('/') + 1);
		output += "/" + name.substr(0, name.rfind('.')) + ".symbolic.png";
		picture = symbolic(path, w, h);
	} else {
		picture = load(path)->renderToBitmap(w, h);
	}
	if (picture.isNull())
		die(path + ": cannot be drawn");
	if (!picture.writeToPng(output))
		die(output + ": cannot be written");
	return 0;
}
