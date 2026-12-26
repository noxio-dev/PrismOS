// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Loadable kernel modules (docs/MODULES.md).  `init_module` takes the bytes of
// a `.kmod` file, links it (`elf_core`) against the functions of `api`, maps it
// in a window of its own above the kernel -- code r-x, constants r--, data rw-,
// never writable and executable -- and calls its `km_init`.  `delete_module`
// calls `km_exit`, takes back whatever the module left registered, and unmaps.
//
// A module runs in ring 0 with no protection from its mistakes: only root may
// load one.  Loads and unloads are serialised by `BUSY`; `MODULES` is never
// locked while module code runs.
//
// arm64 has no loader yet: its drivers are built in (`builtin`).

pub mod api;
#[cfg(target_arch = "x86_64")]
pub mod elf_core;

#[cfg(any(target_arch = "aarch64", config_virtio_net))]
pub mod builtin;

use alloc::string::String;

/// A line from a module or about one: always in the kernel log, on the console
/// when the boot is verbose.
pub fn say(line: &str) {
    use crate::lib::klog;
    let console = crate::VERBOSE.load(core::sync::atomic::Ordering::Relaxed);
    if console {
        crate::kprintln!("{}", line);
    }
    if !console || !klog::boot_capturing() {
        klog::record(klog::Level::Info, line);
    }
}

#[cfg(target_arch = "aarch64")]
mod loader {
    pub fn sys_init_module(_: u64, _: u64, _: u64) -> i64 {
        -38 // ENOSYS
    }
    pub fn sys_delete_module(_: u64, _: u64) -> i64 {
        -38
    }
    pub fn proc_modules() -> alloc::string::String {
        alloc::string::String::new()
    }
    pub fn describe(_: u64) -> Option<alloc::string::String> {
        None
    }
    pub fn name_at(_: u64) -> Option<alloc::string::String> {
        None
    }
}

#[cfg(target_arch = "x86_64")]
mod loader {
    use super::{api, elf_core, say, String};
    use crate::hw::{driver, msi, netdev};
    use crate::lib::spin::SpinLock;
    use crate::mem::vmm::{self, pte_flags, KERNBASE};
    use crate::mem::pmm;
    use alloc::format;
    use alloc::vec::Vec;
    use core::sync::atomic::{AtomicBool, Ordering};
    use elf_core::{Error, Image, Plan, PAGE};

    /// 64 MiB above the console's back buffer, within reach of the kernel's
    /// code by a 32-bit displacement.
    const WINDOW: core::ops::Range<u64> = KERNBASE + 0x3000_0000..KERNBASE + 0x3400_0000;
    const MAX_FILE: usize = 4 * 1024 * 1024;

    const EPERM: i64 = 1;
    const ENOENT: i64 = 2;
    const ENOEXEC: i64 = 8;
    const ENOMEM: i64 = 12;
    const EFAULT: i64 = 14;
    const EBUSY: i64 = 16;
    const EEXIST: i64 = 17;
    const EINVAL: i64 = 22;

    struct Module {
        name: String,
        base: u64,
        size: usize,
        code: usize,
        exit: Option<u64>,
        live: bool,
    }

    static MODULES: SpinLock<Vec<Module>> = SpinLock::new(Vec::new());
    static BUSY: AtomicBool = AtomicBool::new(false);

    struct Turn;

    impl Turn {
        fn take() -> Option<Turn> {
            (!BUSY.swap(true, Ordering::Acquire)).then_some(Turn)
        }
    }

    impl Drop for Turn {
        fn drop(&mut self) {
            BUSY.store(false, Ordering::Release);
        }
    }

    fn is_root() -> bool {
        crate::user::process::current().is_some_and(|p| p.cred.euid == 0)
    }

    /// `init_module(image, len, flags)`; `flags` must be 0.
    pub fn sys_init_module(image: u64, len: u64, flags: u64) -> i64 {
        if !is_root() {
            return -EPERM;
        }
        if flags != 0 || len == 0 || len > MAX_FILE as u64 {
            return -EINVAL;
        }
        let mut file: Vec<u8> = Vec::new();
        if file.try_reserve_exact(len as usize).is_err() {
            return -ENOMEM;
        }
        file.resize(len as usize, 0);
        if !crate::user::fd::copy_in(image, 0, &mut file) {
            return -EFAULT;
        }
        let Some(_turn) = Turn::take() else { return -EBUSY };
        load(&file)
    }

    fn valid_name(n: &str) -> bool {
        !n.is_empty() && n.len() <= 48 && n.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
    }

    fn refuse(name: &str, e: Error) -> i64 {
        let (why, code) = match e {
            Error::Bad(w) => (String::from(w), ENOEXEC),
            Error::Unknown(s) => (format!("unknown symbol {}", s), ENOENT),
            Error::NoMemory => (String::from("out of memory"), ENOMEM),
        };
        say(&format!("kmod: {}: {}", name, why));
        -code
    }

    fn load(file: &[u8]) -> i64 {
        let info = match elf_core::modinfo(file) {
            Ok(i) => i,
            Err(e) => return refuse("?", e),
        };
        let get = |k: &str| info.iter().find(|i| i.0 == k).map(|i| i.1);
        let Some(name) = get("name").filter(|n| valid_name(n)) else {
            return refuse("?", Error::Bad("no name in .modinfo"));
        };
        if get("abi") != Some(api::ABI) {
            return refuse(name, Error::Bad("built for another module interface"));
        }
        if MODULES.lock().iter().any(|m| m.name == name) {
            return -EEXIST;
        }
        let plan = match Plan::new(file) {
            Ok(p) => p,
            Err(e) => return refuse(name, e),
        };
        let Some(base) = gap(plan.size) else { return -ENOMEM };
        let image = match plan.link(base, &api::symbol) {
            Ok(i) => i,
            Err(e) => return refuse(name, e),
        };
        if !map(&plan, &image, base) {
            return -ENOMEM;
        }
        let code = plan.rx_end;
        MODULES.lock().push(Module { name: name.into(), base, size: plan.size, code, exit: image.exit, live: false });
        // SAFETY: the address is inside the module's code, just mapped r-x.
        let init: extern "C" fn() -> i32 = unsafe { core::mem::transmute(image.init) };
        drop(image);
        let rc = init();
        if rc != 0 {
            say(&format!("kmod: {}: km_init failed ({})", name, rc));
            remove(name);
            return if (-4095..0).contains(&rc) { rc as i64 } else { -EINVAL };
        }
        if let Some(m) = MODULES.lock().iter_mut().find(|m| m.name == name) {
            m.live = true;
        }
        say(&format!("kmod: {} loaded at {:#x}, {} KiB", name, base, plan.size / 1024));
        0
    }

    /// First free range of the window, with an unmapped page after each module.
    fn gap(size: usize) -> Option<u64> {
        let mut taken: Vec<(u64, u64)> =
            MODULES.lock().iter().map(|m| (m.base, m.base + (m.size + PAGE) as u64)).collect();
        taken.sort_unstable();
        let mut at = WINDOW.start;
        for (start, end) in taken {
            if at + (size + PAGE) as u64 <= start {
                break;
            }
            at = end;
        }
        (at + (size + PAGE) as u64 <= WINDOW.end).then_some(at)
    }

    /// Copy the image to fresh pages, written through the direct map, and map
    /// each with its final protection.
    fn map(plan: &Plan, image: &Image, base: u64) -> bool {
        for (i, bytes) in image.bytes.chunks(PAGE).enumerate() {
            let at = i * PAGE;
            let flags = match at {
                a if a < plan.rx_end => 0,
                a if a < plan.ro_end => pte_flags::NX,
                _ => pte_flags::NX | pte_flags::RW,
            };
            let ok = pmm::alloc_page().is_some_and(|phys| {
                // SAFETY: a page this function just allocated.
                unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), vmm::phys_to_virt(phys) as *mut u8, PAGE) };
                let _g = crate::arch::irq::IrqGuard::new();
                let ok = vmm::map_4k(base + at as u64, phys, flags);
                if !ok {
                    pmm::free_page(phys);
                }
                ok
            });
            if !ok {
                unmap(base, at);
                return false;
            }
        }
        true
    }

    fn unmap(base: u64, size: usize) {
        for at in (0..size).step_by(PAGE) {
            let _g = crate::arch::irq::IrqGuard::new();
            if let Some(phys) = vmm::unmap_4k(base + at as u64) {
                pmm::free_page(phys);
            }
        }
    }

    /// Forget a module whose code no longer runs.  What it still has
    /// registered is taken back first: the kernel must not call unmapped code.
    fn remove(name: &str) {
        let Some((base, size, code)) =
            MODULES.lock().iter().find(|m| m.name == name).map(|m| (m.base, m.size, m.base..m.base + m.code as u64))
        else {
            return;
        };
        while let Some(d) = driver::owned_by(code.clone()) {
            say(&format!("kmod: {}: left a PCI driver registered", name));
            driver::unregister(d);
        }
        if msi::free_code(code.clone()) != 0 {
            say(&format!("kmod: {}: left an interrupt registered", name));
        }
        if let Some(n) = netdev::owned_by(code) {
            say(&format!("kmod: {}: left a network card registered", name));
            netdev::unregister(n);
        }
        unmap(base, size);
        MODULES.lock().retain(|m| m.name != name);
    }

    /// `delete_module(name, flags)`; `flags` must be 0.
    pub fn sys_delete_module(name: u64, flags: u64) -> i64 {
        if !is_root() {
            return -EPERM;
        }
        if flags != 0 {
            return -EINVAL;
        }
        let name = {
            let Some(cur) = crate::user::process::current() else { return -EFAULT };
            let Some(a) = cur.aspace.as_ref() else { return -EFAULT };
            match crate::user::syscall::read_user_cstr(a, name, 64) {
                Ok(n) => String::from_utf8(n).unwrap_or_default(),
                Err(e) if e == -EFAULT => return e,
                Err(_) => return -ENOENT,
            }
        };
        let Some(_turn) = Turn::take() else { return -EBUSY };
        let Some(exit) = MODULES.lock().iter().find(|m| m.name == name).map(|m| m.exit) else { return -ENOENT };
        let Some(exit) = exit else { return -EBUSY }; // no km_exit: it stays
        if let Some(m) = MODULES.lock().iter_mut().find(|m| m.name == name) {
            m.live = false;
        }
        // SAFETY: the address is inside the module's code, still mapped.
        let exit: extern "C" fn() = unsafe { core::mem::transmute(exit) };
        exit();
        remove(&name);
        say(&format!("kmod: {} unloaded", name));
        0
    }

    /// /proc/modules, in Linux's layout: name, size, devices in use, the
    /// modules that need it (none: a module only uses the kernel), state, address.
    pub fn proc_modules() -> String {
        let list: Vec<_> = MODULES.lock().iter().map(|m| (m.name.clone(), m.size, m.live, m.base, m.code)).collect();
        list.into_iter()
            .map(|(name, size, live, base, code)| {
                let used = driver::count(base..base + code as u64);
                format!("{} {} {} - {} {:#018x}\n", name, size, used, if live { "Live" } else { "Loading" }, base)
            })
            .collect()
    }

    /// Name of the module an address is in.
    pub fn name_at(addr: u64) -> Option<String> {
        let g = MODULES.lock();
        g.iter().find(|m| (m.base..m.base + m.size as u64).contains(&addr)).map(|m| m.name.clone())
    }

    /// `[name+0xoff]` for an address inside a module, for backtraces.
    pub fn describe(addr: u64) -> Option<String> {
        let g = MODULES.try_lock()?;
        let m = g.iter().find(|m| (m.base..m.base + m.size as u64).contains(&addr))?;
        Some(format!("[{}+{:#x}]", m.name, addr - m.base))
    }
}

pub use loader::{describe, name_at, proc_modules, sys_delete_module, sys_init_module};
