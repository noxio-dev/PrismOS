#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""Ship the settings xfwm4 would otherwise write on its first start.

A setting that xfconf does not have is copied there from xfwm4's defaults, one
by one, and xfwm4 reloads itself and grabs every key again after each: about
4 seconds before the first window gets its frame.  This puts both copies in
the system files of /etc/xdg, where xfconf finds them:

  xfce4-keyboard-shortcuts.xml   /xfwm4/custom, from /xfwm4/default
  xfwm4.xml                      /general, from share/xfwm4/defaults, with the
                                 types of the table in xfwm4's settings.c

usage: defaults.py perchannel-xml-dir share/xfwm4/defaults settings.c
"""
import copy
import re
import sys
import xml.etree.ElementTree as ET

outdir, defaults, settings = sys.argv[1:]


def write(root, name):
    tree = ET.ElementTree(root)
    ET.indent(tree)
    tree.write(f"{outdir}/{name}", encoding="UTF-8", xml_declaration=True)


root = ET.parse(f"{outdir}/xfce4-keyboard-shortcuts.xml").getroot()
group = root.find("property[@name='xfwm4']")
old = group.find("property[@name='custom']")
if old is not None:
    group.remove(old)
custom = copy.deepcopy(group.find("property[@name='default']"))
custom.set("name", "custom")
ET.SubElement(custom, "property", name="override", type="bool", value="true")
group.append(custom)
write(root, "xfce4-keyboard-shortcuts.xml")

XFCONF = {"BOOLEAN": "bool", "INT": "int", "STRING": "string"}
with open(settings, encoding="utf-8") as f:
    types = dict(re.findall(r'\{"(\w+)", *NULL, *G_TYPE_(\w+)', f.read()))
root = ET.Element("channel", name="xfwm4", version="1.0")
general = ET.SubElement(root, "property", name="general", type="empty")
with open(defaults, encoding="utf-8") as f:
    for line in f:
        key, eq, value = line.rstrip("\n").partition("=")
        if eq and key in types:
            ET.SubElement(general, "property", name=key, type=XFCONF[types[key]], value=value)
if len(general) < 50:
    sys.exit(f"defaults.py: only {len(general)} settings found, xfwm4's sources changed")
write(root, "xfwm4.xml")
