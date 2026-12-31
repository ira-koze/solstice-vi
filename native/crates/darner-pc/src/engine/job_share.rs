//! Every job that waits for the engine's workers counts for a whole worker.
//!
//! Each job says how much of a worker it is worth, in sixteenths, and a pool is given as many workers as its unfinished jobs are worth together
//! ([`super::jobs`]). Most kinds say five, some one. So three jobs of the usual kind that could run side by side get one worker, which does them one after
//! the other while the rest sleep, and a job that ends and lets two or three others begin wakes nobody at all, if it was worth as much as they are. On the
//! console that saves wakes a small job is not worth. On a PC there are processors with nothing to do, and the thread a frame waits for waits longer.
//!
//! Here the five places that read what a job is worth take [`WHOLE`] instead: what queues jobs (one, a list, a row of them), and in the worker's loop what
//! it takes off when a job is done and what it adds for those that can begin now. These are all that change a pool's sum, so what is added is what comes
//! off again. Which jobs there are, which wait for which, and which goes first stays the engine's; a pool never has more workers awake than it has.
//!
//! Adapted from Clancy `769859f` (`job_share.rs`, GPL-3.0-or-later).
//! `DARNER_JOB_SHARE=0` (or legacy `CLANCY_NATIVE_JOB_SHARE=0`): the engine's own numbers count.

const SWITCH: &str = "DARNER_JOB_SHARE";
const ALIAS: &str = "CLANCY_NATIVE_JOB_SHARE";

/// Sixteen sixteenths.
const WHOLE: u8 = 16;

/// A place that reads what a job is worth into a register: where, its bytes, and the same register given [`WHOLE`] in as many bytes, flags as they were.
struct Place {
    at: usize,
    is: &'static [u8],
    becomes: &'static [u8],
}

const PLACES: [Place; 5] = [
    // One job.
    Place { at: 0x050F_6BDD, is: &[0x0F, 0xB6, 0x7A, 0x0D], becomes: &[0x6A, WHOLE, 0x5F, 0x90] },
    // A list of them.
    Place { at: 0x04DA_4155, is: &[0x0F, 0xB6, 0x42, 0x0D], becomes: &[0x6A, WHOLE, 0x58, 0x90] },
    // A row of them.
    Place { at: 0x0527_192B, is: &[0x0F, 0xB6, 0x44, 0x03, 0x0D], becomes: &[0xB8, WHOLE, 0, 0, 0] },
    // The one a worker is about to do.
    Place { at: 0x0221_C28E, is: &[0x0F, 0xB6, 0x6B, 0x0D], becomes: &[0x6A, WHOLE, 0x5D, 0x90] },
    // One that can begin because of it.
    Place { at: 0x0221_C2D2, is: &[0x0F, 0xB6, 0x42, 0x0D], becomes: &[0x6A, WHOLE, 0x58, 0x90] },
];

/// Whether it is wanted: yes, unless told otherwise.
fn asked(primary: Option<&str>, alias: Option<&str>) -> bool {
    let value = primary.or(alias);
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        None | Some("" | "whole" | "1" | "on" | "true" | "yes") => true,
        Some("0" | "off" | "false" | "no") => false,
        Some(other) => {
            tracing::warn!("the engine: {SWITCH}={other} says nothing: whole, or 0; every job counts for a whole worker");
            true
        }
    }
}

/// All five or none: with some of them a pool's sum would run away.
///
/// # Safety
/// See [`super::install`].
unsafe fn put(base: usize) -> Result<(), String> {
    for p in &PLACES {
        // SAFETY: code of the program mapped at `base`, only read.
        let found = unsafe { std::slice::from_raw_parts((base + p.at) as *const u8, p.is.len()) };
        if found != p.is {
            return Err(format!("the engine: what a job is worth at +{:#x}: {found:02x?}", p.at));
        }
    }
    for p in &PLACES {
        // SAFETY: by contract; whole instructions, whose registers get what they did, and nothing jumps into them.
        unsafe { super::change(base, p.at, p.is, p.becomes, "what a job is worth") }?;
    }
    Ok(())
}

/// Where a mod has changed one of the places already, the engine's own numbers count, and the game starts.
///
/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) {
    let primary = std::env::var(SWITCH).ok();
    let alias = std::env::var(ALIAS).ok();
    if !asked(primary.as_deref(), alias.as_deref()) {
        tracing::info!("the engine: job share kept stock ({SWITCH}=0)");
        return;
    }
    // SAFETY: by contract.
    match unsafe { put(base) } {
        Ok(()) => tracing::info!("the engine: every job counts for a whole worker ({SWITCH}=0 turns it off)"),
        Err(why) => tracing::warn!("{why}; the engine's own numbers count"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unless_it_is_told_otherwise() {
        for on in [None, Some(""), Some("whole"), Some(" Whole "), Some("1"), Some("half")] {
            assert!(asked(on, None), "{on:?}");
        }
        for off in ["0", "off", " No ", "false"] {
            assert!(!asked(Some(off), None), "{off}");
            assert!(!asked(None, Some(off)), "alias {off}");
        }
        // Primary overrides alias.
        assert!(asked(Some("1"), Some("0")));
        assert!(!asked(Some("0"), Some("1")));
    }

    #[test]
    fn each_place_keeps_its_length() {
        for p in &PLACES {
            assert_eq!(p.is.len(), p.becomes.len(), "+{:#x}", p.at);
        }
    }

    #[test]
    fn mismatch_at_any_site_aborts_all_five_writes() {
        let end = PLACES.iter().map(|p| p.at + p.is.len()).max().unwrap() + 16;
        let mut image = vec![0u8; end];
        for p in &PLACES {
            image[p.at..p.at + p.is.len()].copy_from_slice(p.is);
        }
        let base = image.as_mut_ptr() as usize;

        // Corrupt site 4 -> none of sites 0..4 may be written.
        image[PLACES[4].at] ^= 0xFF;
        // SAFETY: private buffer covering all five RVAs.
        assert!(unsafe { put(base) }.is_err());
        for p in &PLACES[..4] {
            assert_eq!(&image[p.at..p.at + p.is.len()], p.is, "+{:#x} must stay stock", p.at);
        }

        // Restore -> all 5 patch cleanly.
        image[PLACES[4].at] = PLACES[4].is[0];
        // SAFETY: private buffer covering all five RVAs.
        unsafe { put(base) }.unwrap();
        for p in &PLACES {
            assert_eq!(&image[p.at..p.at + p.becomes.len()], p.becomes, "+{:#x} patched", p.at);
        }
    }

    #[test]
    #[ignore = "needs the game's program (HUSTLER_TEST_PROGRAM)"]
    fn job_share_sites_match_retail_pe() {
        let file = std::fs::read(std::env::var("HUSTLER_TEST_PROGRAM").expect("HUSTLER_TEST_PROGRAM")).unwrap();
        let info = darner_pe::ImageInfo::parse(&file).unwrap();
        for p in &PLACES {
            let off = info.rva_to_file_offset(p.at as u32).unwrap() as usize;
            assert_eq!(&file[off..off + p.is.len()], p.is, "retail 1.0.2.1 job_share site +{:#x}", p.at);
        }
    }
}
