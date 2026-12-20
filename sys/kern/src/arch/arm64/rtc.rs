// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Wall-clock time, arm64: the PL031 RTC of QEMU `virt` at 0x0901_0000.  Its
// data register counts seconds since 1970-01-01 UTC, so the work is only the
// calendar conversion.  The base address will come from the device tree.

use core::ptr::read_volatile;

const PL031_BASE: usize = 0x0901_0000;
const RTCDR: usize = 0x00;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DateTime {
    pub year: u32,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub min: u8,
    pub sec: u8,
}

/// The current date and time (UTC), or None when the RTC was never set
/// (it reads 0).
pub fn read() -> Option<DateTime> {
    // SAFETY: fixed MMIO register of the `virt` machine.
    let secs = unsafe { read_volatile((PL031_BASE + RTCDR) as *const u32) } as u64;
    if secs == 0 {
        return None;
    }
    Some(from_unix(secs))
}

/// civil-from-days (Howard Hinnant's algorithm), no external crates.
fn from_unix(ts: u64) -> DateTime {
    let days = (ts / 86400) as i64;
    let rem = ts % 86400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    DateTime {
        year: y as u32,
        month: m as u8,
        day: d as u8,
        hour: (rem / 3600) as u8,
        min: ((rem % 3600) / 60) as u8,
        sec: (rem % 60) as u8,
    }
}
