//! Sunlit hair always keeps its shadow-tile flag (bit 28) even when `rt_local_shadows = low`.
//!
//! Four sun-shadow compute shaders (`CS_ShadowRenderTiledMiscHair*`) only receive 16x16 hair tiles when the engine builds a hair box (`+0x3B14B9`)
//! for hair carrying bit 28 (`0x1000_0000`) in its flags at `[rbp - 0x10]`. Stock code computes bit 28 from three boot-set globals (`+0x8D7AAE0`,
//! `+0x8D59C29`, `+0x8D59C28`) that are only nonzero when `rt_local_shadows > low`, so under `rt_local_shadows = low` hair blocks miss those shaders
//! and glow in direct sunlight.
//!
//! Leaving the three globals untouched preserves lamp-shadow behavior while forcing bit 28 at `+0x3B10A5`; overflow boxes are safely dropped by
//! `+0x516E2D0`. Default ON; set `DARNER_HAIR_TILE_SHADOWS=0` (or `DARNER_HAIR_SHADOW=0`) to leave stock.
//!
//! Adapted from `larp-more-better` `hair.rs` (Beer) via `808squigg/Fidelity` `3d888ff8`, GPL-3.0-or-later.

/// Where the engine computes bit 28 of `[rbp - 0x10]` before merging at `+0x3B_10CD`.
const AT: usize = 0x3B_10A5;

/// All 45 stock bytes from `+0x3B10A5` through the `<both>` merge instruction (`+0x3B10CD: and eax, 0xEFFFFFFF`).
const ASKS: [u8; 45] = [
    0x80, 0x3D, 0x34, 0x9A, 0x9C, 0x08, 0x00, // cmp byte ptr [+0x8D7AAE0], 0
    0x74, 0x1A,                               // je <none> (+0x3B10C8)
    0x8A, 0x0D, 0x75, 0x8B, 0x9A, 0x08,       // mov cl, [+0x8D59C29]
    0x0A, 0x0D, 0x6E, 0x8B, 0x9A, 0x08,       // or  cl, [+0x8D59C28]
    0x8B, 0x45, 0xF0,                         // mov eax, [rbp-0x10]
    0x0F, 0xB6, 0xC9,                         // movzx ecx, cl
    0x83, 0xE1, 0x01,                         // and ecx, 1
    0xC1, 0xE1, 0x1C,                         // shl ecx, 0x1C
    0xEB, 0x05,                               // jmp <both> (+0x3B10CD)
    0x8B, 0x45, 0xF0,                         // <none>: mov eax, [rbp-0x10]
    0x31, 0xC9,                               // xor ecx, ecx
    0x25, 0xFF, 0xFF, 0xFF, 0xEF,             // <both>: and eax, 0xEFFFFFFF (then or eax, ecx)
];

/// Replacement first 15 bytes: load `[rbp - 0x10]`, set bit 28 in `ecx`, and jump straight to `<both>` (`+0x3B10CD`).
const ALWAYS: [u8; 15] = [
    0x8B, 0x45, 0xF0,             // mov eax, [rbp-0x10]
    0xB9, 0x00, 0x00, 0x00, 0x10, // mov ecx, 0x10000000
    0xEB, 0x1E,                   // jmp <both> (+0x3B10CD: 0x3B10AF + 0x1E = 0x3B10CD)
    0x0F, 0x1F, 0x44, 0x00, 0x00, // 5-byte nop
];

/// Offset inside [`ASKS`] of the `<both>` merge instruction (`and eax, 0xEFFFFFFF`).
#[cfg(test)]
const MERGE_OFFSET: usize = 40;

fn enabled_for(primary: Option<&str>, alias: Option<&str>) -> bool {
    !primary
        .or(alias)
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    let primary = std::env::var("DARNER_HAIR_TILE_SHADOWS").ok();
    let alias = std::env::var("DARNER_HAIR_SHADOW").ok();
    if !enabled_for(primary.as_deref(), alias.as_deref()) {
        tracing::info!("hair shadows: stock (off via DARNER_HAIR_TILE_SHADOWS / DARNER_HAIR_SHADOW)");
        return Ok(());
    }
    // Verify all 45 bytes (including the `<both>` merge point at `+0x3B10CD`) before writing the first 15.
    // SAFETY: mapped image at `base`, by contract.
    let actual = unsafe { std::slice::from_raw_parts((base + AT) as *const u8, ASKS.len()) };
    if actual != ASKS {
        return Err(format!("the engine: hair tile shadow check at +{AT:#x} is another"));
    }
    // SAFETY: by contract; 15 bytes verified above and no title thread is running.
    unsafe { super::change(base, AT, &ASKS[..ALWAYS.len()], &ALWAYS, "sunlit hair shadows") }?;
    tracing::info!(
        "hair shadows: always keep hair shadow-tile flag under rt_local_shadows=low (DARNER_HAIR_TILE_SHADOWS=0 or DARNER_HAIR_SHADOW=0 turns it off)"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jump_lands_on_exact_merge_instruction() {
        assert_eq!(ALWAYS[8], 0xEB, "short jmp opcode");
        let after_jmp = 10usize;
        let target = after_jmp + ALWAYS[9] as usize;
        assert_eq!(target, MERGE_OFFSET, "jmp must land directly on `and eax, 0xEFFFFFFF`");
        assert_eq!(&ASKS[MERGE_OFFSET..], &[0x25, 0xFF, 0xFF, 0xFF, 0xEF]);
        // Stock `je <none>` and `jmp <both>` must also match offsets inside `ASKS`.
        assert_eq!(9 + ASKS[8] as usize, 35, "stock je -> <none>");
        assert_eq!(35 + ASKS[34] as usize, MERGE_OFFSET, "stock jmp -> <both>");
    }

    #[test]
    fn hair_tile_shadows_defaults_on_with_zero_opt_out() {
        assert!(enabled_for(None, None));
        assert!(enabled_for(Some("1"), None));
        assert!(enabled_for(Some("true"), None));
        assert!(!enabled_for(Some("0"), None));
        assert!(!enabled_for(Some(" off "), None));
        assert!(!enabled_for(Some("false"), None));
        assert!(!enabled_for(None, Some("0")));
        assert!(enabled_for(Some("1"), Some("0")));
    }

    #[test]
    #[ignore = "needs the game's program (HUSTLER_TEST_PROGRAM)"]
    fn hair_shadow_site_matches_retail_pe() {
        let file = std::fs::read(std::env::var("HUSTLER_TEST_PROGRAM").expect("HUSTLER_TEST_PROGRAM")).unwrap();
        let info = darner_pe::ImageInfo::parse(&file).unwrap();
        let off = info.rva_to_file_offset(AT as u32).unwrap() as usize;
        assert_eq!(&file[off..off + ASKS.len()], &ASKS, "retail 1.0.2.1 backlit hair shadow site +{AT:#x}");
    }

    #[test]
    fn patches_exact_retail_sequence_and_rejects_mismatched_merge_point() {
        let mut image = vec![0u8; AT + ASKS.len() + 16];
        let base = image.as_mut_ptr() as usize;

        // Mismatched tail (merge point byte altered) -> rejected cleanly with 0 bytes modified.
        image[AT..AT + ASKS.len()].copy_from_slice(&ASKS);
        image[AT + MERGE_OFFSET] = 0x90;
        // SAFETY: test-owned buffer covering `AT..AT + ASKS.len()`.
        assert!(unsafe { install(base) }.is_err());
        assert_eq!(&image[AT..AT + ALWAYS.len()], &ASKS[..ALWAYS.len()]);

        // Exact 45-byte retail sequence -> patches first 15 bytes and leaves tail intact.
        image[AT..AT + ASKS.len()].copy_from_slice(&ASKS);
        // SAFETY: as above.
        unsafe { install(base) }.unwrap();
        assert_eq!(&image[AT..AT + ALWAYS.len()], &ALWAYS);
        assert_eq!(&image[AT + ALWAYS.len()..AT + ASKS.len()], &ASKS[ALWAYS.len()..]);

        // Already patched -> second install rejects cleanly.
        // SAFETY: as above.
        assert!(unsafe { install(base) }.is_err());
    }
}
