#!/usr/bin/python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
msgfmt -- the part of GNU gettext's that the ports call, for PrismOS:

    msgfmt [-c] [-o FILE.mo] FILE.po
    msgfmt --desktop --template=FILE.desktop.in -d PODIR -o FILE.desktop
    msgfmt --xml --template=FILE.xml.in -d PODIR -o FILE.xml

An XML file keeps its English text only.
"""
import argparse
import os
import re
import struct
import sys

KEYWORDS = ("Name", "GenericName", "Comment", "Keywords")
ESCAPES = {"n": "\n", "t": "\t", "r": "\r", "a": "\a", "b": "\b", "f": "\f", "v": "\v"}


def unquote(s):
    return re.sub(r"\\([0-7]{1,3}|.)", lambda m: chr(int(m[1], 8)) if m[1][0] in "01234567"
                  else ESCAPES.get(m[1], m[1]), s)


def read_po(path):
    """{msgid: msgstr} of the translated messages, contexts and plurals as in a .mo."""
    with open(path, "rb") as f:
        raw = f.read()
    charset = re.search(rb"charset=([\w-]+)", raw)
    charset = charset[1].decode() if charset and charset[1] != b"CHARSET" else "utf-8"
    messages, entry, last, fuzzy = {}, {}, None, False

    def finish():
        if "msgid" in entry and (not fuzzy or not entry["msgid"]):
            key = entry["msgid"]
            if "msgid_plural" in entry:
                key += "\0" + entry["msgid_plural"]
            if "msgctxt" in entry:
                key = entry["msgctxt"] + "\4" + key
            forms = [entry[k] for k in entry if k.startswith("msgstr")]
            if forms and forms[0]:
                messages[key] = "\0".join(forms)

    for line in raw.decode(charset).splitlines() + ['msgid ""']:
        line = line.strip()
        if line.startswith("#"):
            if last and last.startswith("msgstr"):
                finish()
                entry, last, fuzzy = {}, None, False
            if line.startswith("#,") and "fuzzy" in line:
                fuzzy = True
            continue
        m = re.match(r'(?:(msg\w+(?:\[\d+\])?)\s*)?"(.*)"$', line)
        if not m:
            continue
        if m[1]:
            if m[1] in ("msgctxt", "msgid") and last and last.startswith("msgstr"):
                finish()
                entry, fuzzy = {}, False
            last = m[1]
            entry[last] = ""
        entry[last] += unquote(m[2])
    return messages


def mo(messages):
    items = sorted((k.encode(), v.encode()) for k, v in messages.items())
    n = len(items)
    at = 28 + 16 * n
    tables, text = [], b""
    for column in 0, 1:
        for item in items:
            tables += [len(item[column]), at + len(text)]
            text += item[column] + b"\0"
    return struct.pack("<7I", 0x950412DE, 0, n, 28, 28 + 8 * n, 0, at) + struct.pack("<%dI" % (4 * n), *tables) + text


def desktop(template, podir):
    linguas = os.environ.get("LINGUAS")
    if linguas is None:
        with open(os.path.join(podir, "LINGUAS"), encoding="utf-8") as f:
            linguas = " ".join(line.split("#")[0] for line in f)
    catalogs = [(lang, read_po(os.path.join(podir, lang + ".po"))) for lang in dict.fromkeys(linguas.split())]
    out = []
    with open(template, encoding="utf-8") as f:
        for line in f:
            m = re.match(r"(\w[\w-]*)\s*=\s*(.*?)\n?$", line)
            if m and m[1] in KEYWORDS and m[2]:
                for lang, messages in catalogs:
                    if m[2] in messages:
                        out.append("%s[%s]=%s\n" % (m[1], lang, messages[m[2]]))
            out.append(line)
    return "".join(out).encode()


def main():
    if "--version" in sys.argv:
        return print("msgfmt (GNU gettext-tools) 0.22 -- PrismOS's own, a part of it")
    p = argparse.ArgumentParser(prog="msgfmt")
    p.add_argument("-o", "--output-file", default="messages.mo")
    p.add_argument("-d", dest="podir")
    p.add_argument("-c", "--check", action="store_true")
    p.add_argument("--statistics", action="store_true")
    p.add_argument("--desktop", action="store_true")
    p.add_argument("--xml", action="store_true")
    p.add_argument("--template")
    p.add_argument("po", nargs="?")
    a = p.parse_args()
    if a.desktop:
        data = desktop(a.template, a.podir)
    elif a.xml:
        with open(a.template, "rb") as f:
            data = f.read()
    else:
        data = mo(read_po(a.po))
    if a.output_file == "-":
        sys.stdout.buffer.write(data)
    else:
        with open(a.output_file, "wb") as f:
            f.write(data)


if __name__ == "__main__":
    main()
