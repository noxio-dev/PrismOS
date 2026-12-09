#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""PrismOS Kconfig tool (defconfig, oldconfig, savedefconfig, menuconfig, show)."""

import argparse
import os
import sys
from dataclasses import dataclass, field
from typing import Dict, List, Optional


@dataclass
class Symbol:
    name: str
    kind: str = "bool"  # bool | int | string
    prompt: str = ""
    default: str = "n"
    depends: Optional[str] = None
    help_text: str = ""
    menu: str = "General"


@dataclass
class Menu:
    title: str
    symbols: List[Symbol] = field(default_factory=list)


def parse_kconfig(path: str) -> List[Menu]:
    menus: List[Menu] = []
    cur_menu: Optional[Menu] = None
    cur_sym: Optional[Symbol] = None
    in_help = False
    help_indent = 0

    with open(path, "r", encoding="utf-8") as f:
        lines = f.readlines()

    for raw in lines:
        line = raw.rstrip("\n")
        stripped = line.strip()

        if in_help:
            if not stripped:
                cur_sym.help_text += "\n"
                continue
            indent = len(line) - len(line.lstrip())
            if indent >= help_indent and cur_sym is not None:
                cur_sym.help_text += stripped + "\n"
                continue
            in_help = False

        if not stripped or stripped.startswith("#"):
            continue

        if stripped.startswith("mainmenu "):
            continue
        if stripped.startswith("menu "):
            title = stripped[5:].strip().strip('"')
            cur_menu = Menu(title=title)
            menus.append(cur_menu)
            cur_sym = None
            continue
        if stripped == "endmenu":
            cur_menu = None
            cur_sym = None
            continue
        if stripped.startswith("config "):
            name = stripped.split(None, 1)[1].strip()
            if cur_menu is None:
                cur_menu = Menu(title="General")
                menus.append(cur_menu)
            cur_sym = Symbol(name=name, menu=cur_menu.title)
            cur_menu.symbols.append(cur_sym)
            continue

        if cur_sym is None:
            continue

        for kind in ("bool", "int", "string"):
            if stripped.startswith(kind + " ") or stripped == kind:
                cur_sym.kind = kind
                rest = stripped[len(kind):].strip()
                if rest.startswith('"') and rest.endswith('"'):
                    cur_sym.prompt = rest[1:-1]
                break
        else:
            if stripped.startswith("default "):
                val = stripped[len("default "):].strip()
                if val.startswith('"') and val.endswith('"'):
                    val = val[1:-1]
                cur_sym.default = val
            elif stripped.startswith("depends on "):
                cur_sym.depends = stripped[len("depends on "):].strip()
            elif stripped == "help":
                in_help = True
                help_indent = len(line) - len(line.lstrip()) + 2

    return menus


def load_config(path: str) -> Dict[str, str]:
    values: Dict[str, str] = {}
    if not os.path.exists(path):
        return values
    with open(path, "r", encoding="utf-8") as f:
        for raw in f:
            line = raw.strip()
            if not line:
                continue
            if line.startswith("# CONFIG_") and line.endswith(" is not set"):
                name = line[len("# CONFIG_"):-len(" is not set")]
                values[name] = "n"
            elif line.startswith("CONFIG_") and "=" in line:
                k, v = line[len("CONFIG_"):].split("=", 1)
                v = v.strip()
                if v.startswith('"') and v.endswith('"'):
                    v = v[1:-1]
                values[k.strip()] = v
    return values


def save_config(path: str, menus: List[Menu], values: Dict[str, str]) -> None:
    with open(path, "w", encoding="utf-8") as f:
        f.write("#\n# Automatically generated file; DO NOT EDIT.\n# PrismOS Kernel Configuration\n#\n")
        for menu in menus:
            f.write(f"\n#\n# {menu.title}\n#\n")
            for sym in menu.symbols:
                val = values.get(sym.name, sym.default)
                if sym.kind == "bool":
                    if val == "y":
                        f.write(f"CONFIG_{sym.name}=y\n")
                    else:
                        f.write(f"# CONFIG_{sym.name} is not set\n")
                elif sym.kind == "string":
                    f.write(f'CONFIG_{sym.name}="{val}"\n')
                else:
                    f.write(f"CONFIG_{sym.name}={val}\n")


def is_enabled(sym: Symbol, values: Dict[str, str]) -> bool:
    if not sym.depends:
        return True
    return values.get(sym.depends, "n") == "y"


def cmd_defconfig(menus: List[Menu], config_path: str, preset_path: Optional[str]) -> int:
    values: Dict[str, str] = {}
    for m in menus:
        for s in m.symbols:
            values[s.name] = s.default
    if preset_path:
        if not os.path.exists(preset_path):
            print(f"error: preset not found: {preset_path}", file=sys.stderr)
            return 1
        values.update(load_config(preset_path))
    save_config(config_path, menus, values)
    src = preset_path if preset_path else "Kconfig defaults"
    print(f"# configuration written to {config_path} (from {src})")
    return 0


def cmd_oldconfig(menus: List[Menu], config_path: str) -> int:
    values = load_config(config_path)
    added = 0
    for m in menus:
        for s in m.symbols:
            if s.name not in values:
                values[s.name] = s.default
                added += 1
    save_config(config_path, menus, values)
    print(f"# updated {config_path} ({added} new option(s) set to default)")
    return 0


def cmd_savedefconfig(menus: List[Menu], config_path: str, out_path: str) -> int:
    values = load_config(config_path)
    with open(out_path, "w", encoding="utf-8") as f:
        for m in menus:
            for s in m.symbols:
                val = values.get(s.name, s.default)
                if val != s.default:
                    if s.kind == "bool":
                        f.write(f"CONFIG_{s.name}=y\n" if val == "y" else f"# CONFIG_{s.name} is not set\n")
                    elif s.kind == "string":
                        f.write(f'CONFIG_{s.name}="{val}"\n')
                    else:
                        f.write(f"CONFIG_{s.name}={val}\n")
    print(f"# minimal defconfig written to {out_path}")
    return 0


def cmd_show(menus: List[Menu], config_path: str) -> int:
    values = load_config(config_path)
    exists = os.path.exists(config_path)
    print(f"Active config: {config_path}" + (" (using Kconfig defaults)" if not exists else ""))
    for m in menus:
        print(f"\n[{m.title}]")
        for s in m.symbols:
            val = values.get(s.name, s.default)
            dep = "" if is_enabled(s, values) else " (disabled by dependency)"
            print(f"  CONFIG_{s.name:<18} = {val}{dep}")
    return 0


def cmd_menuconfig(menus: List[Menu], config_path: str) -> int:
    import curses

    values = load_config(config_path)
    for m in menus:
        for s in m.symbols:
            values.setdefault(s.name, s.default)

    items = []
    for m in menus:
        items.append(("menu", m.title))
        for s in m.symbols:
            items.append(("sym", s))

    def tui(stdscr):
        curses.curs_set(0)
        stdscr.keypad(True)
        idx = 1 if len(items) > 1 else 0
        top = 0
        status = "Up/Down: navigate | Space/Enter: toggle/edit | ?: help | S: save | Q: quit"

        while True:
            stdscr.clear()
            h, w = stdscr.getmaxyx()
            title = " PrismOS Kernel Configuration (menuconfig) "
            stdscr.addnstr(0, 0, title.ljust(w), w - 1, curses.A_REVERSE)

            body_h = max(1, h - 3)
            if idx < top:
                top = idx
            elif idx >= top + body_h:
                top = idx - body_h + 1

            for row in range(body_h):
                pos = top + row
                if pos >= len(items):
                    break
                kind, obj = items[pos]
                y = row + 1
                if kind == "menu":
                    line = f"--- {obj} ---"
                    stdscr.addnstr(y, 1, line, w - 2, curses.A_BOLD)
                else:
                    sym: Symbol = obj
                    enabled = is_enabled(sym, values)
                    val = values.get(sym.name, sym.default)
                    if sym.kind == "bool":
                        mark = "[*]" if val == "y" else "[ ]"
                    else:
                        mark = f"({val})"
                    line = f"  {mark} {sym.prompt or sym.name} (CONFIG_{sym.name})"
                    attr = curses.A_REVERSE if pos == idx else curses.A_NORMAL
                    if not enabled:
                        attr |= curses.A_DIM
                    stdscr.addnstr(y, 1, line, w - 2, attr)

            stdscr.addnstr(h - 1, 0, status.ljust(w), w - 1, curses.A_REVERSE)
            stdscr.refresh()

            ch = stdscr.getch()
            if ch in (ord("q"), ord("Q"), 27):
                break
            elif ch in (curses.KEY_UP, ord("k")):
                idx = max(0, idx - 1)
                if items[idx][0] == "menu" and idx > 0:
                    idx -= 1
            elif ch in (curses.KEY_DOWN, ord("j")):
                idx = min(len(items) - 1, idx + 1)
                if items[idx][0] == "menu" and idx < len(items) - 1:
                    idx += 1
            elif ch in (ord("s"), ord("S")):
                save_config(config_path, menus, values)
                status = f"Saved configuration to {config_path}"
            elif ch in (ord(" "), 10, 13, curses.KEY_ENTER):
                kind, obj = items[idx]
                if kind == "sym" and is_enabled(obj, values):
                    sym = obj
                    if sym.kind == "bool":
                        values[sym.name] = "n" if values.get(sym.name) == "y" else "y"
                    else:
                        curses.echo()
                        curses.curs_set(1)
                        stdscr.addnstr(h - 1, 0, f"New value for {sym.name}: ".ljust(w), w - 1)
                        stdscr.refresh()
                        raw = stdscr.getstr(h - 1, len(f"New value for {sym.name}: "), 64)
                        curses.noecho()
                        curses.curs_set(0)
                        new_val = raw.decode("utf-8", errors="ignore").strip()
                        if new_val:
                            values[sym.name] = new_val
            elif ch == ord("?"):
                kind, obj = items[idx]
                if kind == "sym":
                    msg = obj.help_text.strip() or f"No help available for CONFIG_{obj.name}."
                    status = msg.splitlines()[0][: w - 1]

    curses.wrapper(tui)
    return 0


def main() -> int:
    p = argparse.ArgumentParser(description="PrismOS Kconfig tool")
    p.add_argument("--kconfig", default="sys/kern/Kconfig")
    p.add_argument("--config", default=".config")
    sub = p.add_subparsers(dest="cmd", required=True)

    d = sub.add_parser("defconfig")
    d.add_argument("--preset", default=None)
    sub.add_parser("oldconfig")
    s = sub.add_parser("savedefconfig")
    s.add_argument("--out", default="defconfig")
    sub.add_parser("show")
    sub.add_parser("menuconfig")

    args = p.parse_args()
    menus = parse_kconfig(args.kconfig)

    if args.cmd == "defconfig":
        return cmd_defconfig(menus, args.config, args.preset)
    if args.cmd == "oldconfig":
        return cmd_oldconfig(menus, args.config)
    if args.cmd == "savedefconfig":
        return cmd_savedefconfig(menus, args.config, args.out)
    if args.cmd == "show":
        return cmd_show(menus, args.config)
    if args.cmd == "menuconfig":
        return cmd_menuconfig(menus, args.config)
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
