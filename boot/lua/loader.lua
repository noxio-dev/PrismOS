-- SPDX-License-Identifier: GPL-3.0-or-later
-- Copyright (c) 2026 noxio-dev
--
-- /boot/lua/loader.lua: entry point run by the C loader.
--
-- Reads /boot/defaults/loader.conf and /boot/loader.conf, then either boots
-- straight away (beastie_disable="YES"), shows the menu with its autoboot
-- countdown, or drops to the loader prompt.

local config = require("config")

local errors = config.load()
if errors > 0 then
    print(("%d configuration error(s), see above"):format(errors))
end

local function prompt()
    local cli = require("cli")
    return cli.run()
end

if config.yes("beastie_disable") then
    local delay = config.autoboot_delay()
    if delay and delay > 0 then
        loader.write(("Autoboot in %d s, press any key for the prompt... "):format(delay))
        if loader.getkey(delay * 1000) then
            loader.write("\n")
            prompt()
        end
    end
    local ok, err = config.boot()
    loader.write("boot failed: " .. tostring(err) .. "\n")
    prompt()
    return
end

-- The graphical boot picker (OpenCore style: big icons, one selected) takes the
-- place of the text menu.  Enter / click boots, the autoboot countdown boots the
-- default, Esc (or no graphics at all) falls through to the text menu below, so
-- the machine stays bootable.  loader_gfx="NO" skips it; beastie_disable="YES"
-- never gets here.
local gfx = loader.getenv("loader_gfx")
if loader.gfx_screen and (gfx == nil or gfx == "" or config.yes("loader_gfx")) then
    local picker = require("picker")
    picker.run(prompt)
end

local menu = require("menu")
while true do
    local where = menu.run()
    if where == "cli" then
        prompt()
    end
end
