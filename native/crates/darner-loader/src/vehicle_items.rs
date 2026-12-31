//! Recovery for vehicles whose item/mod-kit sub-object is null (build 1.0.2.1).
//!
//! Modded, streamed, or add-on vehicles occasionally reach seven verified read sites with a null
//! vehicle-items pointer (`base + 0x0/0x10/0x60`), causing an access violation on page 0. Rather
//! than terminating the game, this VEH guard redirects the read to a clean zero-initialized
//! fallback struct (with default invalid-index sentinel `0xFFFF_FFFF` at `+0x64` and `1000.0f`
//! at `+0x1A4`), or jumps cleanly to the function epilogue (`+0x82D215`) for `+0x82D167`.
//!
//! Adapted from `InternalEXE/coroq` (`2afd14b6`, `vehicle_items.rs`) and `Mandy` (`56024e93f1` /
//! `8aa5ec8e35` by underlight3d and contributors), GPL-3.0-or-later.
//! Opt-out: `DARNER_VEHICLE_DIRT=0` / `DARNER_VEHICLE_LOOK=0`.
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use iced_x86::{Decoder, DecoderOptions, Register};
use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, EXCEPTION_RECORD};

use crate::crash::diagnostic_read;

const NULL_PAGE_END: usize = 0x1000;
const DIRT_ENV: &str = "DARNER_VEHICLE_DIRT";
const LOOK_ENV: &str = "DARNER_VEHICLE_LOOK";
const KEEP_LOOK: usize = 0x82_d215;

const READS: [(usize, Register, u64, usize); 7] = [
    (0x96_79b9, Register::RAX, 0x10, 0x1c),
    (0x96_7af3, Register::RAX, 0x10, 0x10),
    (0x96_7c4e, Register::RAX, 0x10, 0x10),
    (0x82_d167, Register::RDX, 0x10, 0x54),
    (0x374_bb68, Register::RDI, 0x10, 0x10),
    (0x1d_b5c5, Register::RCX, 0x60, 0x144),
    (0x4e6_80f7, Register::RAX, 0, 0x324),
];

#[repr(C, align(64))]
struct Items([u32; 0x330 / 4]);

static NEW: Items = {
    let mut words = [0; 0x330 / 4];
    words[0x64 / 4] = u32::MAX;
    words[0x1a4 / 4] = 1000_f32.to_bits();
    Items(words)
};

type Code = [u8; 24];

struct Image {
    base: usize,
    reads: [Option<Code>; READS.len()],
    exit: Option<Code>,
}

static IMAGE: RwLock<Option<Image>> = RwLock::new(None);
static TIMES: [AtomicU64; READS.len()] = [const { AtomicU64::new(0) }; READS.len()];

fn read_code(at: usize) -> Option<Code> {
    let mut b = [0u8; 24];
    diagnostic_read(at, &mut b).then_some(b)
}

impl Image {
    fn of(base: usize, dirt: bool, look: bool, read: impl Fn(usize) -> Option<Code>) -> Self {
        let reads = std::array::from_fn(|i| {
            let (at, register, _, field) = READS[i];
            if (i < 3 && !dirt) || (i >= 3 && !look) {
                return None;
            }
            let bytes = read(base.checked_add(at - 7)?)?;
            let load = Decoder::new(64, &bytes[7..], DecoderOptions::NONE).decode();
            (!load.is_invalid()
                && load.memory_base() == register
                && load.memory_index() == Register::None
                && load.memory_displacement64() == field as u64)
                .then_some(bytes)
        });
        Self {
            base,
            reads,
            exit: base.checked_add(KEEP_LOOK).and_then(read),
        }
    }

    fn answer(&self, kind: usize, address: usize, ctx: &mut CONTEXT, read: impl Fn(usize) -> Option<Code>) -> Option<usize> {
        let at = (ctx.Rip as usize).checked_sub(self.base)?;
        let i = READS.iter().position(|r| r.0 == at)?;
        let (_, register, offset, field) = READS[i];
        let held = match register {
            Register::RAX => &mut ctx.Rax,
            Register::RDX => &mut ctx.Rdx,
            Register::RDI => &mut ctx.Rdi,
            Register::RCX => &mut ctx.Rcx,
            _ => return None,
        };
        if kind != 0
            || *held != offset
            || address != offset as usize + field
            || self.reads[i]? != read(self.base + at - 7)?
        {
            return None;
        }
        if register == Register::RDX {
            let exit = self.base.checked_add(KEEP_LOOK)?;
            if self.exit? != read(exit)? {
                return None;
            }
            ctx.Rip = exit as u64;
        } else {
            *held = &raw const NEW as u64 + offset;
        }
        Some(i)
    }
}

/// Registers the build 1.0.2.1 vehicle-items null-read guard for the image mapped at `base`.
/// Returns how many of the 7 sites matched the expected x86-64 load instruction and were armed.
pub fn guard_vehicle_items(base: usize) -> usize {
    let enabled = |name: &str| std::env::var(name).map_or(true, |s| s.trim() != "0");
    let image = Image::of(base, enabled(DIRT_ENV), enabled(LOOK_ENV), read_code);
    let armed = image.reads.iter().filter(|r| r.is_some()).count();
    *IMAGE.write().unwrap_or_else(|e| e.into_inner()) = (armed > 0).then_some(image);
    armed
}

pub(crate) unsafe fn recover(record: &EXCEPTION_RECORD, ctx: &mut CONTEXT) -> bool {
    let [kind, address, ..] = record.ExceptionInformation;
    if kind != 0 || address >= NULL_PAGE_END || record.ExceptionAddress as u64 != ctx.Rip {
        return false;
    }
    let Some(i) = IMAGE
        .try_read()
        .ok()
        .and_then(|image| image.as_ref()?.answer(kind, address, ctx, read_code))
    else {
        return false;
    };
    let count = TIMES[i].fetch_add(1, Relaxed) + 1;
    if count.is_power_of_two() {
        let switch = if i < 3 { DIRT_ENV } else { LOOK_ENV };
        tracing::warn!(
            count,
            "title fault: vehicle without its items at title+{:#x} recovered ({switch}=0 to stop there)",
            READS[i].0
        );
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: usize = 0x7ff8_0000_0000;

    fn code(at: usize) -> Option<Code> {
        let mut bytes = [0x90; 24];
        let (operand, field) = match at - BASE {
            KEEP_LOOK => return Some(bytes),
            0x96_79b2 => (0x80, 0x1c_u32),
            0x96_7aec | 0x96_7c47 => (0x80, 0x10),
            0x82_d160 => (0x82, 0x54),
            0x374_bb61 => (0x87, 0x10),
            0x1d_b5be => (0x81, 0x144),
            0x4e6_80f0 => (0x80, 0x324),
            _ => return None,
        };
        bytes[7..9].copy_from_slice(&[0x8b, operand]);
        bytes[9..13].copy_from_slice(&field.to_le_bytes());
        Some(bytes)
    }

    fn check(at: usize, address: usize, register: fn(&mut CONTEXT) -> &mut u64, offset: u64, dirt: bool) {
        let mut ctx: CONTEXT = unsafe { std::mem::zeroed() };
        let rip = (BASE + at) as u64;
        ctx.Rip = rip;
        *register(&mut ctx) = offset;
        let image = Image::of(BASE, dirt, !dirt, code);
        let off = Image::of(BASE, !dirt, dirt, code);
        assert!(off.answer(0, address, &mut ctx, code).is_none());
        assert!(image.answer(1, address, &mut ctx, code).is_none());
        assert!(image.answer(0, address + 1, &mut ctx, code).is_none());
        assert!(image.answer(0, address, &mut ctx, |_| None).is_none());
        *register(&mut ctx) = 0x10_0000;
        assert!(image.answer(0, address, &mut ctx, code).is_none());
        *register(&mut ctx) = offset;
        ctx.Rip = rip;
        assert!(image.answer(0, address, &mut ctx, code).is_some());
        let expected = if at == 0x82_d167 {
            (offset, (BASE + KEEP_LOOK) as u64)
        } else {
            (&raw const NEW as u64 + offset, rip)
        };
        assert_eq!((*register(&mut ctx), ctx.Rip), expected);
    }

    #[test]
    fn missing_items_recover_dirt_and_look_sites() {
        check(0x96_79b9, 0x2c, |c| &mut c.Rax, 0x10, true);
        check(0x96_7af3, 0x20, |c| &mut c.Rax, 0x10, true);
        check(0x96_7c4e, 0x20, |c| &mut c.Rax, 0x10, true);
        check(0x82_d167, 0x64, |c| &mut c.Rdx, 0x10, false);
        check(0x374_bb68, 0x20, |c| &mut c.Rdi, 0x10, false);
        check(0x1d_b5c5, 0x1a4, |c| &mut c.Rcx, 0x60, false);
        check(0x4e6_80f7, 0x324, |c| &mut c.Rax, 0, false);
        assert_eq!(NEW.0[0x64 / 4], u32::MAX);
        assert_eq!(f32::from_bits(NEW.0[0x1a4 / 4]), 1000.0);
    }
}
