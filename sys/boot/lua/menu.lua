-- SPDX-License-Identifier: GPL-3.0-or-later
-- Copyright (c) 2026 noxio-dev
--
-- Boot menu.  Draws with ANSI escapes only, so it looks the same on the
-- VGA console, the UEFI console and a serial terminal.  ASCII only.
--
-- The mouse works too (loader_mouse="NO" turns it off): the pointer is a
-- reversed cell over the text, hover selects the entry under it, click
-- runs it and the wheel walks the list.  Pointer events come from
-- loader.event(), the unified input stream (keys and pointer together).

local config = require("config")
local menu = {}

local ESC = "\27["
local color = true

local function sgr(code) return color and (ESC .. code .. "m") or "" end
local function at(row, col) return ESC .. row .. ";" .. col .. "H" end
local function out(s) loader.write(s) end

local logo = {
    [[ ____  ____  ___ ____  __  __   ___  ____  ]],
    [[|  _ \|  _ \|_ _/ ___||  \/  | / _ \/ ___| ]],
    [[| |_) | |_) || |\___ \| |\/| || | | \___ \ ]],
    [[|  __/|  _ < | | ___) | |  | || |_| |___) |]],
    [[|_|   |_| \_\___|____/|_|  |_| \___/|____/ ]],
}

menu.options = { verbose = false, single = false }

local function boot(previous)
    local extra = {}
    if menu.options.verbose then extra[#extra + 1] = "-v" end
    if menu.options.single then extra[#extra + 1] = "-s" end
    out(sgr("0") .. ESC .. "2J" .. ESC .. "H")
    local ok, err = (previous == true and config.boot_previous or config.boot)(table.concat(extra, " "))
    out(sgr("1;31") .. "\nBoot failed: " .. tostring(err) .. sgr("0") .. "\n")
    out("Press any key to return to the menu.\n")
    loader.getkey()
    return "redraw"
end

local function memmap()
    out(sgr("0") .. ESC .. "2J" .. ESC .. "H")
    out(sgr("1;37") .. "Firmware memory map" .. sgr("0") .. "\n\n")
    local total = 0
    for _, e in ipairs(loader.memmap()) do
        out(("0x%012x  %10d KiB  %s\n"):format(e.base, e.length // 1024, e.type))
        if e.type == "usable" then total = total + e.length end
    end
    out(("\nUsable: %d MiB\n\nPress any key."):format(total // (1 << 20)))
    loader.getkey()
    return "redraw"
end

-- The resolutions the Display item cycles through: auto, native (when the
-- monitor says what it prefers), every distinct size biggest first, off.
local function display_choices()
    local list = { "auto" }
    local k = loader.kms()
    if not k then list[#list + 1] = "off" return list end
    if k.edid and k.edid.pref_w > 0 and k.native then list[#list + 1] = "native" end
    local seen, sizes = {}, {}
    for _, m in ipairs(k.modes) do
        local name = m.width .. "x" .. m.height
        if m.usable and not seen[name] then
            seen[name] = true
            sizes[#sizes + 1] = { name = name, area = m.width * m.height }
        end
    end
    table.sort(sizes, function(x, y) return x.area > y.area end)
    for _, s in ipairs(sizes) do list[#list + 1] = s.name end
    list[#list + 1] = "off"
    return list
end

local function display_setting()
    local v = loader.getenv("kms_resolution")
    if (not v or v == "") and loader.platform == "bios" then v = loader.getenv("vbe_mode") end
    return (v and v ~= "") and v or "auto"
end

local function display_next()
    local list, cur = display_choices(), display_setting():lower()
    local pick = list[1]
    for i, v in ipairs(list) do
        if v:lower() == cur then pick = list[i % #list + 1] break end
    end
    loader.setenv("kms_resolution", pick)
    return "redraw"
end

local items = {
    { label = "Boot PrismOS [Enter]", key = "1", run = boot },
    { label = function() return "Boot verbose: " .. (menu.options.verbose and "On" or "Off") end,
      key = "2", run = function() menu.options.verbose = not menu.options.verbose return "redraw" end },
    { label = function() return "Boot single user: " .. (menu.options.single and "On" or "Off") end,
      key = "3", run = function() menu.options.single = not menu.options.single return "redraw" end },
    { label = function() return "Display: " .. display_setting() end, key = "4", run = display_next },
    { label = "Memory map", key = "5", run = memmap },
    { label = "Escape to loader prompt", key = "6", run = function() return "cli" end },
    { label = "Reboot", key = "7", run = function() loader.reboot() end },
    {
        label = "Shutdown",
        key = "8",
        run = function()
            out(sgr("0") .. ESC .. "2J" .. ESC .. "H")
            out(sgr("1;37") .. "Shutting down PrismOS..." .. sgr("0") .. "\n")

            if loader.shutdown then
                loader.shutdown()
                out("\nShutdown failed or returned.\n")
            else
                out("\nShutdown is not supported by this bootloader.\n")
            end

            out("Press any key to return to the menu.")
            loader.getkey()
            return "redraw"
        end
    },
}

if config.has_previous() then
    items[#items + 1] = { label = "Boot previous kernel", key = "9", run = function() return boot(true) end }
end

local function label(item)
    return type(item.label) == "function" and item.label() or item.label
end

-- ---------------------------------------------------------------------------
-- Menu geometry (rows / cols here are ANSI's: 1-based)
--
--   rows 2-6   the logo
--   row  8     the title
--   row  10    box top
--   rows 11-10+#items   the entries (draw_item knows the padding)
--   row  13+#items      box bottom
--   row  rows-2         the footer line
--
-- Pointer cells from loader.event() are 0-based; +1 on both axes here.
-- ---------------------------------------------------------------------------

local sel = 1
local bw, bx = 44, 1
local title_text, title_x
local countdown_left
local mrows, mcols = 25, 80

local function geom()
    mrows, mcols = loader.size()
    bw, bx = 44, math.max(1, (mcols - 44) // 2)
end

local function item_row(i) return 10 + i end     -- ANSI row of items[i]

-- the entry on this pointer cell, or nil (pointer cells are 0-based)
local function item_at(x, y)
    local i = y - 9                             -- items[i] sits on row 10+i
    if i < 1 or i > #items then return nil end
    if x < bx - 1 or x > bx + bw - 3 then return nil end
    return i
end

local function draw_item(i)
    local text = (" %s. %s"):format(items[i].key, label(items[i]))
    text = text .. (" "):rep(bw - 4 - #text)
    out(at(item_row(i), bx + 1))
    if i == sel then out(sgr("0;30;47") .. " " .. text:sub(1, bw - 3) .. sgr("0;37"))
    else out(" " .. text:sub(1, bw - 3)) end
end

-- ---------------------------------------------------------------------------
-- Animated rainbow logo
--
-- Instead of swapping 5 block colors per line, every character gets its own
-- hue taken from a smooth HSL rainbow wave that flows across the logo.  Two
-- render modes are available through config:
--
--   loader_anim        "wave" (default) | "rainbow" (old 5-color shift) | "off"
--   loader_anim_mode   "16" (default: plain SGR, works on VGA/UEFI/serial) |
--                      "256" (xterm palette, terminals only) |
--                      "truecolor" (24-bit, smoothest, modern terminals only)
--
-- NOTE: the QEMU/SeaBIOS VGA console and the UEFI console silently ignore
-- 38;5 and 38;2 sequences, which leaves garbage colors behind.  That is why
-- the default mode is "16": those SGR codes are supported everywhere.  Only
-- opt into 256/truecolor if you boot over a serial terminal that supports it.
--
-- The frame rate is ~20 fps (50 ms); tune with loader_anim_fps (ms per frame).
-- ---------------------------------------------------------------------------

local FRAME_MS = 50          -- ms between animation frames
local WAVE_SPEED = 12        -- deg of hue advance per frame (time flow)
local WAVE_SPREAD = 140      -- deg of hue across one logo line (spatial gradient)

-- HSL (h in degrees, s/l in 0..1) -> r,g,b in 0..255.
local function hsl_to_rgb(h, s, l)
    h = h % 360
    local a = s * math.min(l, 1 - l)
    local function f(n)
        local k = (n + h / 30) % 12
        return l - a * math.max(-1, math.min(math.min(k - 3, 9 - k), 1))
    end
    return math.floor(f(0) * 255 + 0.5), math.floor(f(8) * 255 + 0.5), math.floor(f(4) * 255 + 0.5)
end

-- A hue in degrees -> the closest xterm-256 color index, using a 24-stop
-- saturated rainbow slice of the xterm cube (no muddy grays).
local xterm_rainbow = {
    196, 202, 208, 214, 220, 226, 190, 154, 118, 82, 46, 47,
    48,  49,  50,  51,  45,  39,  33,  27,  21, 57, 93, 129,
}
local function hue_to_256(h)
    return xterm_rainbow[(math.floor((h % 360) / 15) % 24) + 1]
end

-- A hue in degrees -> one of 12 bright SGR codes (the "16" fallback).
local sgr_rainbow = {
    "1;31", "1;31", "1;33", "1;33", "1;33", "1;32", "1;32", "1;36",
    "1;36", "1;34", "1;34", "1;35",
}
local function hue_to_16(h)
    return sgr_rainbow[(math.floor((h % 360) / 30) % 12) + 1]
end

local anim_mode  -- "truecolor" | "256" | "16"
local frame = 0
local last_anim = 0

-- Foreground escape for a given hue, in the active render mode.
local function hue_sgr(h)
    if anim_mode == "truecolor" then
        local r, g, b = hsl_to_rgb(h, 1.0, 0.55)
        return "38;2;" .. r .. ";" .. g .. ";" .. b
    elseif anim_mode == "256" then
        return "38;5;" .. hue_to_256(h)
    else
        return hue_to_16(h)
    end
end

-- Draw one logo line as a per-character color wave.  The hue combines a
-- spatial gradient (left -> right across the line) with a temporal offset
-- shared by all lines, so the whole logo shimmers as one flowing wave.
-- Consecutive characters that resolve to the same color share one SGR
-- sequence (big win on serial links, and the norm in "16" mode).
local function draw_logo_line(i, l, x)
    out(at(1 + i, x))
    local cur
    for col = 1, #l do
        local c = l:sub(col, col)
        if c == " " then
            out(" ")
        else
            local hue = frame * WAVE_SPEED
                + ((col - 1) / #l) * WAVE_SPREAD
                + (i - 1) * 18
            local code = hue_sgr(hue)
            if code ~= cur then
                cur = code
                out(sgr(code))
            end
            out(c)
        end
    end
    out(sgr("0"))
end

-- Old-style animation: 5 solid colors shifting down one line per frame.
local rainbow = { "1;31", "1;33", "1;32", "1;36", "1;34" }
local function draw_logo_step()
    local x = math.max(1, (mcols - #logo[1]) // 2)
    for i, l in ipairs(logo) do
        out(at(1 + i, x) .. sgr(rainbow[(i + frame - 1) % #rainbow + 1]) .. l .. sgr("0"))
    end
end

local function draw_logo()
    if anim_mode == "off" then return end
    if anim_mode == "rainbow" then draw_logo_step() return end
    local x = math.max(1, (mcols - #logo[1]) // 2)
    for i, l in ipairs(logo) do
        draw_logo_line(i, l, x)
    end
end

local function tick_logo(now)
    if anim_mode == "off" then return end
    if now - last_anim >= FRAME_MS then
        last_anim = now
        frame = frame + 1
        draw_logo()
    end
end

-- ---------------------------------------------------------------------------
-- The pointer (a reversed cell over the text)
--
-- The menu is a text screen, so the pointer is one cell: a bold 'X' on a
-- reversed background.  Moving it redraws exactly two rows (the one it
-- leaves -- restored from the menu's own geometry -- and the one it lands
-- on), so pointer traffic on the serial console stays cheap.  The logo
-- redraws whole: it animates anyway.
-- ---------------------------------------------------------------------------

local pointer_on, pointer_shown
local px, py = 0, 0

local function draw_pointer()
    if not pointer_on or not pointer_shown then return end
    out(at(py + 1, px + 1) .. sgr("1;30;47") .. "X" .. sgr("0;37"))
end

-- Redraw one menu row the way draw() painted it (ANSI row = y + 1).
local function draw_row(y)
    if y >= 1 and y <= 5 then
        draw_logo()                            -- the logo redraws whole
    elseif y == 7 then
        out(at(8, title_x) .. sgr("1;37") .. title_text .. sgr("0;37"))
    elseif y == 9 or y == 12 + #items then     -- box top / bottom
        out(sgr("0;37") .. at(y + 1, bx) .. "+" .. ("-"):rep(bw - 2) .. "+")
    elseif y > 9 and y < 12 + #items then
        local i = y - 9
        if i >= 1 and i <= #items then draw_item(i)
        else out(sgr("0;37") .. at(y + 1, bx) .. "|" .. (" "):rep(bw - 2) .. "|") end
    elseif y == mrows - 3 then                 -- the footer line
        out(sgr("0;37") .. at(mrows - 2, 2)
            .. ("%s | %s | Lua %s"):format(loader.version, loader.platform:upper(),
                loader.lua_version:gsub("^Lua ", "")))
    elseif y == mrows - 5 and countdown_left then
        out(at(mrows - 4, 2) .. sgr("0;33") .. ESC .. "K")
        out(("Autoboot in %d second%s: [Enter] boot now, [Esc] prompt, any other key stops.")
            :format(countdown_left, countdown_left == 1 and "" or "s") .. sgr("0"))
    else
        out(sgr("0;37") .. at(y + 1, 1) .. ESC .. "K")
    end
end

local function pointer_erase()
    if not pointer_on or not pointer_shown then return end
    pointer_shown = false
    draw_row(py)
end

local function draw()
    out(sgr("0") .. ESC .. "?25l" .. ESC .. "2J")
    pointer_shown = false                     -- the screen just went blank
    frame = 0
    geom()
    draw_logo()
    title_text = config.get("loader_menu_title", "Welcome to PrismOS")
    title_x = math.max(1, (mcols - #title_text) // 2)
    out(at(8, title_x) .. sgr("1;37") .. title_text)

    out(sgr("0;37") .. at(10, bx) .. "+" .. ("-"):rep(bw - 2) .. "+")
    for r = 1, #items + 2 do
        out(at(10 + r, bx) .. "|" .. (" "):rep(bw - 2) .. "|")
    end
    out(at(13 + #items, bx) .. "+" .. ("-"):rep(bw - 2) .. "+")
    for i = 1, #items do draw_item(i) end
    out(sgr("0;37") .. at(mrows - 2, 2) .. ("%s | %s | Lua %s"):format(loader.version, loader.platform:upper(), loader.lua_version:gsub("^Lua ", "")))
    if pointer_on then
        pointer_shown = true
        draw_pointer()
    end
end

local function pointer_move(x, y)
    if not pointer_on then return end
    if x == px and y == py then return end
    pointer_erase()
    px, py = x, y
    local i = item_at(px, py)
    if i and i ~= sel then
        sel = i
        draw()                                 -- hover selects the entry
    else
        pointer_shown = true
        draw_pointer()
    end
end

local function countdown_line(n)
    out(at(mrows - 4, 2) .. sgr("0;33") .. ESC .. "K")
    if n then
        out(("Autoboot in %d second%s: [Enter] boot now, [Esc] prompt, any other key stops."):format(n, n == 1 and "" or "s"))
    end
    out(sgr("0"))
    countdown_left = n
end

-- Resolve animation settings from config (with sane defaults).
local function setup_anim()
    local mode = (config.get("loader_anim") or "wave"):lower()
    if not color or mode == "off" then
        anim_mode = "off"
        return
    end
    anim_mode = mode
    if anim_mode == "wave" then
        local m = (config.get("loader_anim_mode") or "16"):lower()
        if m == "truecolor" or m == "256" or m == "16" then anim_mode = m end
    end
    local fps = tonumber(config.get("loader_anim_fps"))
    if fps and fps >= 10 and fps <= 200 then FRAME_MS = 1000 // fps end
end

-- Run the menu. Returns "cli" when the user wants the prompt.
function menu.run()
    color = config.yes("loader_color") or loader.getenv("loader_color") == nil
    setup_anim()
    sel = 1
    -- pointer_on: loader_mouse="NO" turns it off, otherwise any present mouse
    pointer_on = (config.yes("loader_mouse") or loader.getenv("loader_mouse") == nil)
        and loader.mouse() ~= nil
    local m = loader.mouse()
    px, py = m and m.x or mcols // 2, m and m.y or mrows // 2
    geom()
    draw()

    local delay = config.autoboot_delay()
    if delay then
        local deadline = loader.time() + delay * 1000
        local last = -1
        while true do
            local left = math.ceil((deadline - loader.time()) / 1000)
            if left <= 0 then
                countdown_line(nil)
                boot()
                draw()
                break
            end
            if left ~= last then countdown_line(left); last = left end
            tick_logo(loader.time())
            local ev = loader.event(FRAME_MS)
            if ev then
                if ev.type == "key" then
                    local k = ev.name
                    if k == "enter" then countdown_line(nil); boot(); draw(); break
                    elseif k == "esc" then
                        countdown_line(nil)
                        out(ESC .. "?25h")
                        return "cli"
                    else countdown_line(nil); break end
                elseif ev.type == "move" then
                    pointer_move(ev.x, ev.y)
                else                                    -- click / wheel: intentional
                    countdown_line(nil)
                    break
                end
            end
        end
    end

    while true do
        -- Poll with a timeout so the logo keeps animating while idle.
        local ev = loader.event(FRAME_MS)
        if ev == nil then
            tick_logo(loader.time())
        elseif ev.type == "key" then
            local k = ev.name
            local act
            if k == "up" then sel = (sel - 2) % #items + 1; draw()
            elseif k == "down" then sel = sel % #items + 1; draw()
            elseif k == "enter" then act = items[sel].run()
            elseif k == "esc" then act = "cli"
            else
                for i, item in ipairs(items) do
                    if item.key == k then sel = i; act = item.run() end
                end
            end
            if act == "cli" then
                out(ESC .. "?25h")
                return "cli"
            elseif act == "redraw" then
                draw()
            end
        elseif ev.type == "move" then
            pointer_move(ev.x, ev.y)
        elseif ev.type == "wheel" then
            sel = (sel - 1 - ev.delta) % #items + 1      -- +1 up, -1 down
            draw()
        elseif ev.type == "down" and ev.button == "left" then
            local i = item_at(ev.x, ev.y)
            if i then
                sel = i
                local act = items[sel].run()
                if act == "cli" then
                    out(ESC .. "?25h")
                    return "cli"
                elseif act == "redraw" then
                    draw()
                end
            end
        end
    end
end

return menu
