//! Fixes the retail SwissTable-not-found out-of-bounds dereference in the GPU page sub-allocator
//! free routine (`+0x0550A450`, vtable `0x061FDF30[2]`, retail build `1.0.2.1`).
//!
//! **What goes wrong.** When `0x0550A450` frees a sub-allocated GPU pointer (`rdx`, page-aligned in
//! `r14`) from its per-size-class SwissTable at `[r15 + 8]` (`r12d` groups of `0x110` bytes), four
//! not-found / empty-table branches jump into `0x0550AB15..0x0550AB2D`:
//! - `0x0550A4EC`: `test r12d, r12d; je 0x550ab15` (empty table -> falls through to `0x0550AB19`)
//! - `0x0550A580`: `cmp esi, -1; je 0x550ab19` (sentinel `-1`)
//! - `0x0550A9A0`: empty control slot found during probe -> `jne 0x550ab19` (key not present)
//! - `0x0550A58D`: `cmp esi, r12d; je 0x550ab25` (`esi == end()`)
//! - `0x0550AB38`: probe-advance hit `end()` -> `jmp 0x550ab1d`
//!
//! Instead of returning, both `0x0550AB19..0x0550AB24` and `0x0550AB25..0x0550AB2C` jump directly
//! back to `0x0550A5B7` with `esi = r12d << 4` (`end()`), which reads `rbx = [r13 + r12*0x110 + 0x18]`
//! past the end of the table and executes `and dword ptr [rbx + rax*4 + 8], edx` at `0x0550A5F6`
//! -> `0xC0000005` (`read 0xffffffffffffffff`).
//!
//! **What this does.** Replaces the 20 cold bytes at `0x0550AB19..0x0550AB2D` so every not-found /
//! empty-table branch jumps cleanly to the function's epilogue at `0x0550A733` (restoring `xmm6`,
//! writing `[rdi + 0x20] = [rsp + 0x38]`, releasing the `0x68`-byte stack frame, popping
//! `rbx..r15`, and returning). Zero hot-path overhead.
//!
//! `DARNER_GPU_SUBALLOC_GUARD=0` disables this patch.

const SWITCH: &str = "DARNER_GPU_SUBALLOC_GUARD";

/// Cold not-found / `end()` landing zone inside `0x0550A450`.
const PATCH_RVA: usize = 0x0550_AB19;

/// Exact retail bytes at `0x0550AB19..0x0550AB2D` (20 bytes):
/// ```text
/// 0x0550AB19: 41 c1 e4 04        shl r12d, 4
/// 0x0550AB1D: 44 89 e6           mov esi, r12d      ; also target of 0x0550AB38 `jmp 0x550ab1d`
/// 0x0550AB20: e9 92 fa ff ff     jmp 0x550a5b7      ; BUG: dereferences `end()` past table!
/// 0x0550AB25: 41 89 f4           mov r12d, esi      ; target of 0x0550A58D `je 0x550ab25`
/// 0x0550AB28: e9 8a fa ff ff     jmp 0x550a5b7      ; BUG: dereferences `end()` past table!
/// ```
const OLD_BYTES: [u8; 20] = [
    0x41, 0xC1, 0xE4, 0x04,
    0x44, 0x89, 0xE6,
    0xE9, 0x92, 0xFA, 0xFF, 0xFF,
    0x41, 0x89, 0xF4,
    0xE9, 0x8A, 0xFA, 0xFF, 0xFF,
];

/// Clean epilogue of `0x0550A450` (`vmovaps xmm6, [rsp+0x50]; mov rax, [rsp+0x38]; ... ret`).
const EPILOGUE_RVA: usize = 0x0550_A733;

/// Patched bytes at `0x0550AB19..0x0550AB2D` (20 bytes):
/// ```text
/// 0x0550AB19: 90 90 90 90        nop * 4            ; falls into 0x0550AB1D
/// 0x0550AB1D: e9 11 fc ff ff     jmp 0x550a733      ; handles 0x550ab15, 0x550ab19, 0x550ab1d
/// 0x0550AB22: 90 90 90           nop * 3
/// 0x0550AB25: e9 09 fc ff ff     jmp 0x550a733      ; handles 0x550ab25
/// 0x0550AB2A: 90 90 90           nop * 3
/// ```
const NEW_BYTES: [u8; 20] = [
    0x90, 0x90, 0x90, 0x90,
    0xE9, 0x11, 0xFC, 0xFF, 0xFF,
    0x90, 0x90, 0x90,
    0xE9, 0x09, 0xFC, 0xFF, 0xFF,
    0x90, 0x90, 0x90,
];

fn disabled() -> bool {
    std::env::var(SWITCH).is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"))
}

/// Installs the GPU page sub-allocator SwissTable-not-found fix for retail build `1.0.2.1`.
///
/// # Safety
/// The `1.0.2.1` title image is mapped at `base` and no title threads are executing yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if disabled() {
        tracing::info!("the engine: GPU sub-allocator SwissTable guard disabled ({SWITCH}=0)");
        return Ok(());
    }
    unsafe { super::change(base, PATCH_RVA, &OLD_BYTES, &NEW_BYTES, "GPU sub-allocator SwissTable not-found")? };
    tracing::info!(
        "the engine: GPU sub-allocator SwissTable not-found guard active (+{PATCH_RVA:#x} -> +{EPILOGUE_RVA:#x}; {SWITCH}=0 turns it off)"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_jumps_land_on_exact_epilogue() {
        let jmp1_from = PATCH_RVA + 4; // 0x0550AB1D
        let rel1 = i32::from_le_bytes(NEW_BYTES[5..9].try_into().unwrap());
        assert_eq!((jmp1_from as isize + 5 + rel1 as isize) as usize, EPILOGUE_RVA);

        let jmp2_from = PATCH_RVA + 12; // 0x0550AB25
        let rel2 = i32::from_le_bytes(NEW_BYTES[13..17].try_into().unwrap());
        assert_eq!((jmp2_from as isize + 5 + rel2 as isize) as usize, EPILOGUE_RVA);
    }

    #[test]
    fn retail_pe_bytes_and_epilogue_match() {
        let Ok(path) = std::env::var("HUSTLER_TEST_PROGRAM") else { return };
        let file = std::fs::read(path).expect("read retail PE");
        let info = darner_pe::ImageInfo::parse(&file).expect("parse retail PE");

        let off = info.rva_to_file_offset(PATCH_RVA as u32).expect("patch offset") as usize;
        assert_eq!(&file[off..off + OLD_BYTES.len()], &OLD_BYTES, "0x0550AB19 retail bytes mismatch");

        // Verify epilogue at 0x0550A733 starts with `vmovaps xmm6, [rsp+0x50]; mov rax, [rsp+0x38]`
        // and ends with `pop r15; ret` at 0x0550A750..0x0550A753.
        let epi = info.rva_to_file_offset(EPILOGUE_RVA as u32).expect("epilogue offset") as usize;
        assert_eq!(&file[epi..epi + 6], &[0xC5, 0xF8, 0x28, 0x74, 0x24, 0x50], "epilogue vmovaps mismatch");
        assert_eq!(&file[epi + 0x1D..epi + 0x20], &[0x41, 0x5F, 0xC3], "epilogue pop r15; ret mismatch");
    }
}
