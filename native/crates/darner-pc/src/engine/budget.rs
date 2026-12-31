//! The block of memory the engine cuts its back buffers from.
//!
//! It asks for one block, as large as a number it has for each kind of console says, cuts every back buffer out of it, and stops the program unless
//! less than 2 MiB are left. So the number must fit the output of this run: two pictures of that size, and two for the interface, which has a plane
//! of its own of 3840x2160 (none if the output has that size itself).

/// The interface's plane, as the settings have it (`crate::settings`), whatever shape the output has.
const INTERFACE: (u32, u32) = (3840, 2160);
/// A picture is kept in squares of so many pixels a side, 64 KiB each.
const SQUARE: u32 = 128;
const SQUARE_BYTES: u64 = 64 << 10;
/// What is left must be less than this.
const STEP: u64 = 2 << 20;

fn bytes(width: u32, height: u32) -> Option<u32> {
    if width == 0 || height == 0 {
        return None;
    }
    let picture = |(w, h): (u32, u32)| u64::from(w.div_ceil(SQUARE)) * u64::from(h.div_ceil(SQUARE)) * SQUARE_BYTES;
    let interface = if (width, height) == INTERFACE { 0 } else { picture(INTERFACE) };
    u32::try_from((2 * (picture((width, height)) + interface)).next_multiple_of(STEP)).ok()
}

/// What [`fit`] has put in the place of the engine's own number; zero: nothing yet.
static PUT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

unsafe fn fit_sites(
    base: usize,
    sites: &[(usize, u8, u32)],
    put: &std::sync::atomic::AtomicU32,
    width: u32,
    height: u32,
) -> Result<u32, String> {
    let bytes = bytes(width, height).ok_or_else(|| format!("no back buffers for an output of {width}x{height}"))?;
    let before = put.load(std::sync::atomic::Ordering::Relaxed);
    for &(rva, opcode, stock) in sites {
        let there = if before == 0 { stock } else { before };
        let code = |n: u32| {
            let mut code = [opcode; 5];
            code[1..].copy_from_slice(&n.to_le_bytes());
            code
        };
        // SAFETY: by contract: only making the back buffers runs this code.
        unsafe { super::change(base, rva, &code(there), &code(bytes), "the back buffers' block") }?;
    }
    put.store(bytes, std::sync::atomic::Ordering::Relaxed);
    Ok(bytes)
}

/// Makes the block fit an output of this size. May be called more than once
/// (e.g. by player settings and again by the engine's own resolution); the last size wins.
///
/// # Safety
/// The program of this build is mapped at `base` and has not made its back buffers yet. (That happens once, after its first settings.)
pub unsafe fn fit(base: usize, width: u32, height: u32) -> Result<(), String> {
    let sites = super::known(super::places()?.capacities.as_ref(), "the back buffers' block")?.backbuffer_budget;
    // SAFETY: by contract.
    let bytes = unsafe { fit_sites(base, &sites, &PUT, width, height) }?;
    tracing::info!("the engine: {} MiB for the back buffers of an output of {width}x{height}", bytes >> 20);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{bytes, fit_sites};
    use std::sync::atomic::AtomicU32;

    #[test]
    fn the_block_fits_each_output() {
        // The engine's own two numbers: two pictures of 3840x2160 on one console, two of 1920x1080 and the interface's on the other.
        assert_eq!((bytes(3840, 2160), bytes(1920, 1080)), (Some(0x0400_0000), Some(0x0520_0000)));
        assert_eq!([(2560, 1440), (1664, 936), (1280, 720)].map(|(w, h)| bytes(w, h)), [Some(0x05E0_0000), Some(0x04E0_0000), Some(0x0480_0000)]);
        // Outputs of another shape: as large as in Darner, where they run.
        assert_eq!([(3440, 1440), (5120, 1440)].map(|(w, h)| bytes(w, h)), [Some(106 << 20), Some(124 << 20)]);
        // 30 by 13 squares and the interface's 30 by 17, each twice, 64 KiB each.
        assert_eq!(bytes(3840, 1600), Some(114 << 20));
        assert_eq!((bytes(0, 1440), bytes(2560, 0)), (None, None));
    }

    #[test]
    fn fit_can_be_called_twice_and_last_resolution_wins() {
        let mut buf = [0u8; 32];
        let stock = 0x0400_0000u32;
        buf[8] = 0xB8;
        buf[9..13].copy_from_slice(&stock.to_le_bytes());
        buf[16] = 0xB9;
        buf[17..21].copy_from_slice(&stock.to_le_bytes());
        let sites = [(8usize, 0xB8u8, stock), (16usize, 0xB9u8, stock)];
        let put = AtomicU32::new(0);
        let base = buf.as_mut_ptr() as usize;

        // SAFETY: private writable test buffer covering both synthetic patch sites.
        let first = unsafe { fit_sites(base, &sites, &put, 1920, 1080) }.unwrap();
        assert_eq!(first, 0x0520_0000);
        assert_eq!(&buf[9..13], &0x0520_0000u32.to_le_bytes());
        assert_eq!(&buf[17..21], &0x0520_0000u32.to_le_bytes());

        // Second call replaces the previously written size cleanly instead of failing on stock mismatch.
        // SAFETY: as above.
        let second = unsafe { fit_sites(base, &sites, &put, 2560, 1440) }.unwrap();
        assert_eq!(second, 0x05E0_0000);
        assert_eq!(&buf[9..13], &0x05E0_0000u32.to_le_bytes());
        assert_eq!(&buf[17..21], &0x05E0_0000u32.to_le_bytes());
    }
}
