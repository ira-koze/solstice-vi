//! A guard for retail build 1.0.2.1 against a child entity that no longer exists.
//!
//! The title's composite entity (children in an array at `+0x170`, their
//! count at `+0x16c`) passes its state on to each child with a virtual call
//! (`+0xDAB0F1: call [rax+0x28]`, `rax = [child]`), and later asks each
//! child what it is (`+0xDAB162`, `call [rax+0x90]`). When the child's
//! first eight bytes are zero (the object is gone and its memory has been
//! given back or cleared, which the console, where freed memory keeps its
//! contents, never shows), both read a null vtable and the title faults with
//! `0xC0000005 (read 0x28)`.
//!
//! This skips such a child instead: nothing is called on it and nothing is
//! written to it. Off with `DARNER_CHILD_GUARD=0` (or legacy `CLANCY_CHILD_GUARD=0`).
//! RVAs are from the preferred base `0x140000000`; the image's BLAKE3 hash is
//! checked, and the bytes of each site before anything is written.
//!
//! Adapted from Clancy `bbb1013` (`child_guard.rs`, GPL-3.0-or-later).

const SWITCH: &str = "DARNER_CHILD_GUARD";
const ALIAS: &str = "CLANCY_CHILD_GUARD";

/// The first 16 hex digits of the supported build's BLAKE3 hash.
const KNOWN_BUILD: &str = "b99f876b74d4a77f";

/// `mov rax, [r15]` / `call [rax+0x28]`, in the loop that passes state on.
const PASS_ON: usize = 0x00DA_B0EE;
const PASS_ON_OLD: [u8; 6] = [0x49, 0x8B, 0x07, 0xFF, 0x50, 0x28];
/// Stand-in: a null vtable skips the child (the return goes on to the loop's
/// test, `+0xDAB11F`, past the copy of the state into the child); any other
/// child gets the call as before (a jump, so the callee returns where the
/// call would have).
///
/// ```text
/// mov rax, [r15]; test rax, rax; jz skip
/// jmp [rax+0x28]
/// skip: add qword [rsp], 0x2c; ret
/// ```
const PASS_ON_STUB: [u8; 17] = [
    0x49, 0x8B, 0x07, 0x48, 0x85, 0xC0, 0x74, 0x03, 0xFF, 0x60, 0x28, 0x48, 0x83, 0x04, 0x24, 0x2C,
    0xC3,
];

/// `mov edx, 0x1d458290`, the first of the three type questions asked of each
/// child (`+0xDAB162` and on).
const ASK: usize = 0x00DA_B157;
const ASK_OLD: [u8; 5] = [0xBA, 0x90, 0x82, 0x45, 0x1D];
/// Stand-in: a null vtable skips the child (the return goes on to
/// `+0xDAB196`, the next child).
///
/// ```text
/// cmp qword [rdi], 0; je skip
/// mov edx, 0x1d458290; ret
/// skip: add qword [rsp], 0x3a; ret
/// ```
const ASK_STUB: [u8; 18] = [
    0x48, 0x83, 0x3F, 0x00, 0x74, 0x06, 0xBA, 0x90, 0x82, 0x45, 0x1D, 0xC3, 0x48, 0x83, 0x04, 0x24,
    0x3A, 0xC3,
];

fn guard_enabled(primary: Option<&str>, alias: Option<&str>) -> bool {
    !primary
        .or(alias)
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

fn build_matches(blake3_hex: &str) -> bool {
    blake3_hex.to_ascii_lowercase().starts_with(KNOWN_BUILD)
}

/// # Safety
/// `base` is the mapped title image and no title thread runs yet.
pub(super) unsafe fn install(blake3_hex: &str, base: usize) {
    let primary = std::env::var(SWITCH).ok();
    let alias = std::env::var(ALIAS).ok();
    if !guard_enabled(primary.as_deref(), alias.as_deref()) {
        tracing::info!("child guard: off ({SWITCH}=0)");
        return;
    }
    if !build_matches(blake3_hex) {
        return;
    }
    // SAFETY: the caller's promise; `call_stub` checks the bytes of each site
    // against the disassembly before it writes anything.
    let first = unsafe { darner_loader::call_stub(base + PASS_ON, &PASS_ON_OLD, &PASS_ON_STUB) };
    // SAFETY: as above.
    let second = unsafe { darner_loader::call_stub(base + ASK, &ASK_OLD, &ASK_STUB) };
    match (first, second) {
        (Ok(()), Ok(())) => tracing::info!(
            "child guard: a child entity with no vtable is skipped ({SWITCH}=0 turns it off)"
        ),
        (a, b) => tracing::warn!(pass_on = ?a, ask = ?b, "child guard: not fully installed"),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ASK, ASK_OLD, ASK_STUB, KNOWN_BUILD, PASS_ON, PASS_ON_OLD, PASS_ON_STUB, build_matches,
        guard_enabled,
    };

    #[test]
    fn child_guard_defaults_on_and_disables_on_opt_out() {
        assert!(guard_enabled(None, None));
        assert!(guard_enabled(Some(""), None));
        assert!(guard_enabled(Some("1"), None));
        assert!(!guard_enabled(Some("0"), None));
        assert!(!guard_enabled(Some(" 0 "), None));
        assert!(!guard_enabled(Some("off"), None));
        assert!(!guard_enabled(None, Some("0")));
        assert!(guard_enabled(Some("1"), Some("0")));
    }

    #[test]
    fn site_expectations_exceed_call_instruction_length() {
        assert!(PASS_ON_OLD.len() >= 5);
        assert!(ASK_OLD.len() >= 5);
        assert_eq!(PASS_ON_STUB.last(), Some(&0xC3));
        assert_eq!(ASK_STUB.last(), Some(&0xC3));
        assert_eq!(PASS_ON, 0x00DA_B0EE);
        assert_eq!(ASK, 0x00DA_B157);
    }

    #[test]
    fn build_hash_matches_known_retail_build_case_insensitively() {
        assert!(build_matches(KNOWN_BUILD));
        assert!(build_matches(&KNOWN_BUILD.to_ascii_uppercase()));
        assert!(build_matches("b99f876b74d4a77f0123456789abcdef"));
        assert!(!build_matches("0000000000000000"));
        assert!(!build_matches(""));
    }

    #[test]
    #[ignore = "needs the game's program (HUSTLER_TEST_PROGRAM)"]
    fn child_guard_sites_match_retail_pe() {
        let file = std::fs::read(std::env::var("HUSTLER_TEST_PROGRAM").expect("HUSTLER_TEST_PROGRAM")).unwrap();
        let info = darner_pe::ImageInfo::parse(&file).unwrap();
        let p_off = info.rva_to_file_offset(PASS_ON as u32).unwrap() as usize;
        assert_eq!(&file[p_off..p_off + PASS_ON_OLD.len()], &PASS_ON_OLD);
        let a_off = info.rva_to_file_offset(ASK as u32).unwrap() as usize;
        assert_eq!(&file[a_off..a_off + ASK_OLD.len()], &ASK_OLD);
    }
}
