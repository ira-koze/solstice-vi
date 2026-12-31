//! Filters of our own behind steps of the engine's, for pictures it makes of a few rays a frame: its fog and smoke ([`fog`]), and what water
//! mirrors ([`water`]). Ported from Darner `3392ea7` / PengVIn's `external/{fog,water}` (GPL-3.0-or-later).
//!
//! The engine's own step runs as ever and ours goes over what it wrote. Where something is not as it has to be, its picture stays, and the log
//! says once why. Both default ON in Wave 13 and are live-toggleable via [`super::bisect`] (`DARNER_FOG_FILTER`, `DARNER_WATER_FILTER`).
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard};

use super::bisect;
use super::engine::Pipe;
use super::recorder::Recorder;
use super::rr;
use super::textures::Tex;

mod fog;
mod water;

/// The player wants the pattern in fog and smoke evened out, or not.
#[allow(dead_code)]
pub(crate) fn ask_fog(on: bool) {
    let _ = bisect::set("fog_filter", on);
}

/// The player wants what water mirrors gathered by us, or not.
#[allow(dead_code)]
pub(crate) fn ask_water(on: bool) {
    let _ = bisect::set("water_filter", on);
}

fn held<T>(lock: &'static Mutex<T>) -> MutexGuard<'static, T> {
    lock.lock().unwrap_or_else(|e| e.into_inner())
}

fn size(tex: &Tex) -> [u32; 2] {
    [tex.title.width as u32, tex.title.height]
}

/// Says once that it went well, and once why it did not.
fn said(once: &AtomicU8, what: &str, done: Result<(), String>) {
    match done {
        Ok(()) if once.fetch_or(1, Relaxed) & 1 == 0 => tracing::info!("{what}: filtered"),
        Err(why) if once.fetch_or(2, Relaxed) & 2 == 0 => tracing::warn!("{what}: left as the game made it: {why}"),
        _ => {}
    }
}

impl Recorder {
    /// Behind a dispatch: was it one of those steps, ours follows it.
    ///
    /// # Safety
    /// As [`Recorder::dispatch`], right behind it, with nothing more to come into its list: that ends here.
    pub(super) unsafe fn smooth(&mut self, pipe: Pipe) {
        static SAID: [AtomicU8; 2] = [AtomicU8::new(0), AtomicU8::new(0)];
        let fog = bisect::fog_filter();
        let water = bisect::water_filter();
        if !(fog || water) {
            return;
        }
        let Some(hash) = self.hashes()[0] else { return };
        // SAFETY: the caller's.
        unsafe {
            if fog
                && let Some(moved) = fog::after(hash)
            {
                said(&SAID[0], "fog and smoke", self.even_fog(pipe, moved));
            } else if water && water::after(hash) && !rr::on() {
                // (Ray Reconstruction wants the rays as they are, and does this itself.)
                said(&SAID[1], "what water mirrors", self.gather_water(pipe));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::passes::texture;
    use crate::render::testgpu::Gpu;
    use windows::Win32::Graphics::Dxgi::Common::*;

    #[test]
    fn wave13_smooth_hashes_and_camera_decoding_work() {
        assert_eq!(fog::after(0xdb96_7f7b_25eb_a39a), Some(0));
        assert_eq!(fog::after(0xe1a4_af1d_3785_a7ab), Some(0));
        assert_eq!(fog::after(0x982f_3ccc_d5c0_4294), Some(1));
        assert_eq!(fog::after(0x1234), None);
        assert!(water::after(0x9a33_a94e_2820_9a2f));
        assert!(!water::after(0x1234));
        // Zeroed camera constants must cleanly reject without panicking.
        assert!(water::Camera::of(&[0u8; water::VIEW]).is_none());
    }

    #[test]
    fn wave13_smooth_fog_and_water_dxil_pipelines_compile_on_live_gpu() {
        let Some(gpu) = Gpu::get() else { return };
        let fog_pass = crate::render::passes::Pass::new(&gpu.device, fog::PROGRAM, 2, 3, 2).expect("fog_even.dxil pipeline");
        let water_pass = crate::render::passes::Pass::with_buffers(&gpu.device, water::PROGRAM, water::WORDS as u32, 8, 2, [1, 0]).expect("water_gather.dxil pipeline");
        let t = texture(&gpu.device, [16, 16], DXGI_FORMAT_R32_UINT).expect("test tex");
        drop((fog_pass, water_pass, t));
        let complaints = gpu.complaints();
        assert!(complaints.is_empty(), "D3D12 debug complaints: {}", complaints.join(" | "));
    }
}
