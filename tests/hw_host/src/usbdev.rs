// Protocol-level USB device for the classic host controller models (UHCI,
// OHCI, EHCI): wraps the keyboard / mass storage models of xmodel.rs behind
// "a control request came in" / "a bulk packet came in" calls, so that each
// controller model only has to deal with its own descriptors and registers.

#![allow(dead_code)]

use crate::xmodel::{config_desc, Dev};

/// Speeds as the kernel's usbhc.rs numbers them.
pub const FULL: u8 = 1;
pub const LOW: u8 = 2;
pub const HIGH: u8 = 3;

pub struct Device {
    pub dev: Dev,
    pub speed: u8,
    /// Address set by SET_ADDRESS (0 = default address).
    pub addr: u8,
    pub configured: bool,
    /// Every control request seen: (bmRequestType, bRequest).
    pub reqs: Vec<(u8, u8)>,
}

impl Device {
    pub fn new(dev: Dev, speed: u8) -> Device {
        Device { dev, speed, addr: 0, configured: false, reqs: Vec::new() }
    }

    pub fn mps0(&self) -> u8 {
        if self.speed == LOW { 8 } else { 64 }
    }

    /// Max packet size of the bulk endpoints.
    pub fn bulk_mps(&self) -> usize {
        if self.speed == HIGH { 512 } else { 64 }
    }

    /// A control request.  `data_out` is the OUT data stage.  Ok(bytes of the
    /// IN data stage, possibly longer than wLength: the caller truncates);
    /// Err = the device STALLs.
    pub fn control(&mut self, s: [u8; 8], data_out: &[u8]) -> Result<Vec<u8>, ()> {
        let _ = data_out;
        let (bm, req, val, idx) = (s[0], s[1], u16::from_le_bytes([s[2], s[3]]), u16::from_le_bytes([s[4], s[5]]));
        self.reqs.push((bm, req));
        let mut resp = Vec::new();
        match (bm, req) {
            (0x80, 6) => match val >> 8 {
                1 => {
                    resp = vec![18, 1, 0x00, if self.speed == HIGH { 2 } else { 1 }, 0, 0, 0, self.mps0(), 0x34, 0x12,
                                match self.dev { Dev::Kbd(_) => 0x01, Dev::Msc(_) => 0x02 }, 0, 0, 1, 1, 2, 3, 1];
                }
                2 => {
                    resp = config_desc(&self.dev, self.speed);
                    if self.speed != HIGH {
                        // Bulk endpoints of a full speed device: 64 bytes.
                        let mut i = 9;
                        while i + 7 <= resp.len() {
                            let l = resp[i] as usize;
                            if l == 7 && resp[i + 1] == 5 && resp[i + 3] == 2 {
                                resp[i + 4] = 64;
                                resp[i + 5] = 0;
                            }
                            i += l.max(2);
                        }
                    }
                }
                t => panic!("descriptor type {}", t),
            },
            (0x00, 5) => self.addr = val as u8,
            (0x00, 9) => {
                assert_eq!(val, 1, "configuration value");
                self.configured = true;
            }
            (0x21, 0x0B) => if let Dev::Kbd(k) = &mut self.dev { k.protocol_set = Some(val); assert_eq!(val, 0, "boot protocol") },
            (0x21, 0x0A) => if let Dev::Kbd(k) = &self.dev { if k.stall_set_idle { return Err(()) } },
            (0x21, 0xFF) => {}
            (0x02, 1) => {
                // CLEAR_FEATURE(ENDPOINT_HALT)
                if let Dev::Msc(m) = &mut self.dev {
                    match idx { 0x81 => m.halt_in = false, 0x02 => m.halt_out = false, i => panic!("clear halt on {:#x}", i) }
                }
            }
            other => panic!("unexpected control request {:?}", other),
        }
        Ok(resp)
    }

    pub fn bulk_out(&mut self, ep: u8, data: &[u8]) -> Result<(), ()> {
        assert_eq!(ep, 0x02);
        match &mut self.dev { Dev::Msc(m) => m.out(data), _ => panic!("bulk on a keyboard") }
    }

    /// Bulk IN of up to `want` bytes (a short result ends the transfer).
    pub fn bulk_in(&mut self, ep: u8, want: usize) -> Result<Vec<u8>, ()> {
        assert_eq!(ep, 0x81);
        match &mut self.dev { Dev::Msc(m) => m.input(want), _ => panic!("bulk on a keyboard") }
    }

    /// Interrupt IN: the next pending keyboard report, if any.
    pub fn int_in(&mut self) -> Option<[u8; 8]> {
        match &mut self.dev { Dev::Kbd(k) => k.reports.pop_front(), _ => None }
    }

    pub fn push_report(&mut self, r: [u8; 8]) {
        if let Dev::Kbd(k) = &mut self.dev { k.reports.push_back(r) }
    }
}
