//! Finer textures while driving at high speed (`> 100 km/h` / `28 m/s`).
//!
//! Above 28 m/s the console engine (`+0x04FCAB50`) refuses 99 out of 100 texture mip upgrades
//! on world geometry so the console disk reads less — leaving roads and buildings coarse while
//! driving fast. Patching the branch at `+0x04FCAB52` (`ja +3 -> nop; nop`) lets texture mips
//! upgrade cleanly at any speed while keeping `texture_streaming_quality` limits intact.
//!
//! Ported from `Macko/hustler-amd` PR #112 (`8a309695`, GPL-3.0-or-later).
//! Opt-out: `DARNER_PC_FINER_AT_SPEED=0` or `SOLSTICE_FINER_AT_SPEED=0`.

/// Behind `cmp cl, dl`: branches to the console speed throttle when requested mip is finer.
const TO_THE_RULE: usize = 0x04FC_AB52;
/// `ja +3; mov eax, ecx; ret`.
const RULE: [u8; 5] = [0x77, 0x03, 0x89, 0xC8, 0xC3];
/// `nop; nop; mov eax, ecx; ret` — always grant the requested mip level.
const NONE: [u8; 5] = [0x90, 0x90, 0x89, 0xC8, 0xC3];

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if !super::enabled_any(&["DARNER_PC_FINER_AT_SPEED", "SOLSTICE_FINER_AT_SPEED", "LARP_PC_FINER_AT_SPEED"]) {
        tracing::info!("the engine: high-speed texture mip throttle left as console default (DARNER_PC_FINER_AT_SPEED=0)");
        return Ok(());
    }
    // SAFETY: by contract; original bytes are verified before patching.
    unsafe { super::change(base, TO_THE_RULE, &RULE, &NONE, "finer textures at speed") }?;
    tracing::info!("the engine: high-speed (>100 km/h) texture mip throttle lifted (DARNER_PC_FINER_AT_SPEED=0 to disable)");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_wanted_is_what_comes_of_it() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
        };
        let answers = |change: [u8; 5]| {
            // cmp cl, dl; ...; xor eax, eax; ret
            let code = [&[0x38, 0xD1][..], &change, &[0x31, 0xC0, 0xC3]].concat();
            // SAFETY: private executable page filled with a self-contained leaf stub and freed after call.
            unsafe {
                let page = VirtualAlloc(std::ptr::null(), code.len(), MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE);
                assert!(!page.is_null());
                std::ptr::copy_nonoverlapping(code.as_ptr(), page.cast(), code.len());
                let f: extern "system" fn(u32, u32) -> u32 = std::mem::transmute(page);
                let out = [(3, 0), (1, 1), (0, 2)].map(|(wish, has)| f(wish, has));
                VirtualFree(page, 0, MEM_RELEASE);
                out
            }
        };
        assert_eq!(answers(RULE), [0, 1, 0], "console rule refuses finer mips at speed");
        assert_eq!(answers(NONE), [3, 1, 0], "lifted rule honors requested mip");
    }
}
