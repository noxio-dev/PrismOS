-- SPDX-License-Identifier: GPL-3.0-or-later
-- Copyright (c) 2026 noxio-dev
--
-- The graphical boot picker's entries and actions (the drawing and the input
-- loop are in C, see boot/loader/picker.c and gfx_screen.c).
--
-- Returns when the user wants the text menu (Esc), or when graphics are not
-- available.  Booting never returns here unless it fails, in which case the
-- picker comes back.

local config = require("config")
local picker = {}

local entries = {
    { label = "PrismOS", icon = "disk", run = function() return config.boot("") end },
    { label = "PrismOS verbose", icon = "disk", run = function() return config.boot("-v") end },
    { label = "Single user", icon = "disk", run = function() return config.boot("-s") end },
    { label = "Loader prompt", icon = "terminal", run = "cli" },
    { label = "Restart", icon = "restart", run = function() loader.reboot() end },
    { label = "Shutdown", icon = "power", run = function()
        if loader.shutdown then loader.shutdown() end
        return nil, "shutdown is not supported by this bootloader"
    end },
}

if config.has_previous() then
    table.insert(entries, 4, { label = "Previous kernel", icon = "disk",
                               run = function() return config.boot_previous("") end })
end

function picker.run(prompt)
    local first = true
    while true do
        local opts = { title = config.get("loader_menu_title", "Welcome to PrismOS"), default = 1 }
        if first then
            -- the countdown only runs on the first screen: after a failed boot
            -- or a visit to the prompt nobody wants it ticking again
            opts.timeout = config.autoboot_delay()
        end
        first = false

        local idx, why = loader.gfx_screen(entries, opts)
        if not idx then return why end          -- "esc" or "skip": text menu

        local e = entries[idx]
        if e.run == "cli" then
            prompt()
        else
            loader.write("\27[0m\27[2J\27[H")
            local ok, err = e.run()
            loader.write("\27[1;31mFailed: " .. tostring(err) .. "\27[0m\n")
            loader.write("Press any key to return to the picker.\n")
            loader.getkey()
        end
    end
end

return picker
