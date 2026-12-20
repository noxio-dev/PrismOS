// SPDX-License-Identifier: GPL-3.0-or-later
// QEMU virt has no VGA text device; all console output uses PL011/framebuffer.

pub struct Vga;
impl Vga {
    pub const fn new() -> Self { Self }
    pub fn clear(&mut self) {}
    pub fn put_char(&mut self, _c: char) {}
    pub fn set_attr(&mut self, _a: u8) {}
    pub fn cursor_to(&mut self, _r: usize, _c: usize) {}
    pub fn cursor_pos(&self) -> (usize, usize) { (0, 0) }
    pub fn move_rel(&mut self, _r: isize, _c: isize) {}
    pub fn col_set(&mut self, _c: usize) {}
    pub fn row_set(&mut self, _r: usize) {}
    pub fn erase_line(&mut self, _m: u8) {}
    pub fn erase_display(&mut self, _m: u8) {}
    pub fn hide_cursor(&mut self) {}
    pub fn show_cursor(&mut self) {}
    pub fn index(&mut self) {}
    pub fn reverse_index(&mut self) {}
    pub fn reset_margins(&mut self) {}
    pub fn set_margins(&mut self, _top: usize, _bottom: usize) {}
    pub fn home(&mut self) {}
}
