//! Native implementations of the title's script timecycle modifier set/clear
//! routines (`DARNER_PHONE_EXPOSURE=0` disables).
//!
//! Opening and closing the in-game phone sets and clears the `PHONE` modifier
//! (`0x89fc4a95`), which normally triggers a 3-frame auto-exposure reset and a
//! visible brightness flash. This replacement suppresses `EXPOSURE_REQUEST(3)`
//! strictly for the phone modifier while leaving all other modifiers untouched.
//!
//! Ported from `larp-more-better` `v0.9.0` (`L347`, GPL-3.0-or-later).

use std::sync::atomic::{AtomicUsize, Ordering};

use darner_game::{hooks::hooks, phone_exposure as site};

static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);

type Resolve = unsafe extern "system" fn(*const u8, u32) -> i32;
type Request = unsafe extern "system" fn(u32);

// The title clears the index and strength with a single unaligned 64-bit store.
#[repr(C, packed)]
struct Modifier {
    index: i32,
    strength: f32,
}

unsafe fn resolve(base: usize, hash: u32) -> i32 {
    // SAFETY: the installer verified the resolver and its table reference.
    let lookup: Resolve = unsafe { std::mem::transmute(base + site::LOOKUP) };
    unsafe { lookup((base + site::MODIFIER_TABLE) as *const u8, hash) }
}

unsafe fn request(base: usize, frames: Option<u32>) {
    if let Some(frames) = frames {
        // SAFETY: the installer verified the exposure request function.
        let setter: Request = unsafe { std::mem::transmute(base + site::EXPOSURE_REQUEST) };
        unsafe { setter(frames) };
    }
}

unsafe extern "system" fn set(hash: u32) {
    let base = IMAGE_BASE.load(Ordering::Relaxed);
    // SAFETY: verified image and script-thread ownership match the original entry.
    unsafe {
        let index = resolve(base, hash);
        ((base + site::MODIFIER_INDEX) as *mut i32).write_volatile(index);
        ((base + site::MODIFIER_SECONDARY) as *mut i32).write_volatile(site::UNSET);
        request(base, site::request_on_set(hash, index));
    }
}

unsafe extern "system" fn clear() {
    let base = IMAGE_BASE.load(Ordering::Relaxed);
    // SAFETY: verified image and script-thread ownership match the original entry.
    unsafe {
        let index = ((base + site::MODIFIER_INDEX) as *const i32).read_volatile();
        let frames = site::request_on_clear(index, || resolve(base, site::PHONE));
        ((base + site::MODIFIER_INDEX) as *mut Modifier).write_volatile(Modifier { index: site::UNSET, strength: 1.0 });
        ((base + site::MODIFIER_SECONDARY) as *mut i32).write_volatile(site::UNSET);
        ((base + site::MODIFIER_TRANSITION) as *mut u8).write_volatile(0);
        request(base, frames);
    }
}

/// Installs the phone exposure continuity hooks for the active build.
/// Set `DARNER_PHONE_EXPOSURE=0` to leave the engine's original functions intact.
pub fn install(base: usize) {
    if std::env::var_os("DARNER_PHONE_EXPOSURE").is_some() && !darner_core::switch::on("DARNER_PHONE_EXPOSURE") {
        tracing::info!("phone exposure: disabled (DARNER_PHONE_EXPOSURE=0)");
        return;
    }
    install_for(crate::title::BUILD, base);
}

fn install_for(hash: &str, base: usize) {
    if hooks(hash).is_none() {
        return;
    }
    // SAFETY: these addresses come from the known mapped image, before title threads start.
    if let Some(rva) = site::signature_mismatch(|rva, expected| unsafe { std::slice::from_raw_parts((base + rva) as *const u8, expected.len()) == expected }) {
        tracing::warn!(rva = format_args!("{rva:#x}"), "phone exposure: unexpected title code");
        return;
    }
    IMAGE_BASE.store(base, Ordering::Relaxed);
    let set_at = base + site::SET;
    let clear_at = base + site::CLEAR;
    // SAFETY: both entries were verified above, and the replacement ABIs match.
    unsafe {
        if let Err(error) = darner_loader::replace(set_at, &site::SET_HEAD, set as *const () as usize) {
            tracing::warn!(%error, "phone exposure: set entry could not be replaced");
            return;
        }
        if let Err(error) = darner_loader::replace(clear_at, &site::CLEAR_HEAD, clear as *const () as usize) {
            let patched = (set_at as *const [u8; site::SET_HEAD.len()]).read();
            let rollback = darner_loader::patch(set_at, &patched, &site::SET_HEAD);
            tracing::warn!(%error, ?rollback, "phone exposure: clear entry could not be replaced");
            return;
        }
    }
    tracing::info!("phone exposure: installed");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modifier_layout_matches_unaligned_64bit_store() {
        assert_eq!(size_of::<Modifier>(), 8);
        let m = Modifier { index: site::UNSET, strength: 1.0 };
        // SAFETY: 8-byte packed struct with initialized i32 + f32 fields.
        let bytes = unsafe { std::mem::transmute::<Modifier, [u8; 8]>(m) };
        assert_eq!(&bytes[..4], &(-1i32).to_le_bytes());
        assert_eq!(&bytes[4..], &1.0f32.to_le_bytes());
    }
}
