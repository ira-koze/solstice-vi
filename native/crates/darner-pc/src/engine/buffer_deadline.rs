//! Unpaused-millisecond buffer request deadlines (`DARNER_BUFFER_DEADLINE=0` disables).
//!
//! The title measures streaming/save buffer request timeouts in rendered frames
//! (tuned for 30 FPS consoles: e.g. 100 frames = 3,333 ms). At 120-240 FPS on PC,
//! 100 frames elapse in 417-833 ms and cause spurious `"Couldn't save"` failures.
//! Replacing the request and expiry routines converts the frame budget into
//! 30-FPS-equivalent unpaused milliseconds using the title's own unpaused clock.
//!
//! Ported from `larp-more-better` `v0.9.0` (`L561`, GPL-3.0-or-later).

use std::sync::atomic::{AtomicUsize, Ordering::*};

use darner_game::hooks::BufferRequest;

const UNPAUSED_CLOCK_MS: u32 = 0xA94_3768;
const BUFFER_MODULE: u32 = 0x764_A92C;
const DEADLINE: usize = 4;
const CONSOLE_FRAMES_PER_SECOND: u32 = 30;

static TITLE: AtomicUsize = AtomicUsize::new(0);

fn address(rva: u32) -> usize {
    TITLE.load(Acquire) + rva as usize
}

macro_rules! title {
    ($rva:literal, fn($($argument:ty),*) $(-> $answer:ty)?) => {
        std::mem::transmute::<usize, unsafe extern "system" fn($($argument),*) $(-> $answer)?>(address($rva))
    };
}

/// Installs the unpaused-millisecond buffer deadline replacement for the active build.
/// Set `DARNER_BUFFER_DEADLINE=0` to keep the engine's original frame-counted deadlines.
pub fn install(base: usize) {
    if std::env::var_os("DARNER_BUFFER_DEADLINE").is_some() && !darner_core::switch::on("DARNER_BUFFER_DEADLINE") {
        tracing::info!("title buffer deadlines: disabled (DARNER_BUFFER_DEADLINE=0)");
        return;
    }
    if let Err(error) = install_for(crate::title::BUILD, base) {
        tracing::warn!(%error, "title buffer deadlines: could not install; still counted in frames");
    }
}

fn install_for(hash: &str, base: usize) -> Result<(), darner_loader::DetourError> {
    let Some(BufferRequest { request: writer, expired: reader }) = darner_game::hooks::hooks(hash).and_then(|hooks| hooks.buffer_request) else {
        tracing::warn!("title buffer deadlines: no entry for this build; still counted in frames");
        return Ok(());
    };
    for f in [&writer, &reader] {
        // SAFETY: `base` is the mapped title image before title threads start.
        let bytes = unsafe { std::slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) };
        if bytes != f.entry {
            tracing::warn!(rva = format_args!("{:#x}", f.rva), "title buffer deadlines: entry mismatch; still counted in frames");
            return Ok(());
        }
    }
    TITLE.store(base, Release);
    // SAFETY: entries verified above, replacement ABIs match the title's functions.
    unsafe {
        darner_loader::replace(base + writer.rva, writer.entry, request as *const () as usize)?;
        if let Err(error) = darner_loader::replace(base + reader.rva, reader.entry, expired as *const () as usize) {
            let patched = std::slice::from_raw_parts((base + writer.rva) as *const u8, writer.entry.len()).to_vec();
            let rollback = darner_loader::patch(base + writer.rva, &patched, writer.entry);
            tracing::warn!(%error, ?rollback, "title buffer deadlines: expired entry could not be replaced");
            return Err(error);
        }
    }
    tracing::info!("title buffer deadlines: counted in unpaused milliseconds (30 fps equivalent)");
    Ok(())
}

fn now() -> u32 {
    // SAFETY: `UNPAUSED_CLOCK_MS` is a live u32 global inside the mapped title image.
    unsafe { (address(UNPAUSED_CLOCK_MS) as *const u32).read_volatile() }
}

fn deadline_after(now: u32, frames: u32) -> u32 {
    if frames == 0 {
        return 0;
    }
    let allowed = (u64::from(frames) * 1000 / u64::from(CONSOLE_FRAMES_PER_SECOND)).min(0x7FFF_FFFF) as u32;
    let d = now.wrapping_add(allowed);
    if d == 0 { 1 } else { d }
}

extern "system" fn request(handle: *mut u32, bytes: u64, kind: u32, category: u32, frames: u32) {
    // SAFETY: verified retail title helpers and caller-owned handle.
    unsafe {
        title!(0x6B_9940, fn(*mut u32))(handle);
        let mut buffer = 0u32;
        title!(0x23D_5CD0, fn(*mut u32, u64, u32))(&mut buffer, bytes, kind);
        let mut object = 0u32;
        let module = (address(BUFFER_MODULE) as *const u32).read();
        title!(0x51D_0A60, fn(*mut u32, u32, u32))(&mut object, buffer, module);
        title!(0x4FE_FC40, fn(*mut u32, u32, u32))(handle, object, category);
        handle.byte_add(DEADLINE).write(deadline_after(now(), frames));
    }
}

extern "system" fn expired(handle: *mut u32) -> u8 {
    // SAFETY: verified retail title helpers and caller-owned handle.
    unsafe {
        let deadline = handle.byte_add(DEADLINE).read();
        if deadline == 0 || title!(0x553_47E0, fn(*mut u32) -> u8)(handle) != 0 {
            return 0;
        }
        let now = now();
        let overdue = now.wrapping_sub(deadline) as i32;
        if overdue <= 0 {
            return 0;
        }
        title!(0x6B_9940, fn(*mut u32))(handle);
        tracing::warn!(overdue_ms = overdue as u32, "title buffer request: gave up waiting for memory");
        1
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree};

    use super::*;

    const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
    const FRAME_COUNT: u32 = 0xABB_EF44;
    const SAVE_BUFFER_FRAMES: u32 = 100;
    const CONSOLE_WAIT_MS: u32 = 3333;

    #[derive(Debug, PartialEq)]
    enum Call {
        Released,
        Created(u64, u32),
        Looked(u32, u32),
        Requested(u32, u32),
    }

    static CALLS: Mutex<Vec<Call>> = Mutex::new(Vec::new());
    static RESIDENT: AtomicUsize = AtomicUsize::new(0);
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    fn note(call: Call) {
        CALLS.lock().unwrap().push(call);
    }

    extern "system" fn release(handle: *mut u32) {
        note(Call::Released);
        // SAFETY: test handle is `[u32; 2]`.
        unsafe { handle.cast::<[u32; 2]>().write([0, 0]) };
    }

    extern "system" fn create(buffer: *mut u32, bytes: u64, kind: u32) {
        note(Call::Created(bytes, kind));
        // SAFETY: test stack slot.
        unsafe { buffer.write(0x51) };
    }

    extern "system" fn look(object: *mut u32, buffer: u32, module: u32) {
        note(Call::Looked(buffer, module));
        // SAFETY: test stack slot.
        unsafe { object.write(0x62) };
    }

    extern "system" fn ask(handle: *mut u32, object: u32, category: u32) {
        note(Call::Requested(object, category));
        // SAFETY: test handle slot.
        unsafe { handle.write(object | 0x1000_0000) };
    }

    extern "system" fn resident(_: *mut u32) -> u8 {
        RESIDENT.load(Relaxed) as u8
    }

    struct Image(usize);

    impl Drop for Image {
        fn drop(&mut self) {
            // SAFETY: reserved by `Image::new`.
            unsafe { VirtualFree(self.0 as *mut _, 0, MEM_RELEASE) };
        }
    }

    impl Image {
        fn new() -> Self {
            const BYTES: usize = 0xABC_0000;
            // SAFETY: synthetic virtual image for isolated unit test.
            let base = unsafe { VirtualAlloc(std::ptr::null(), BYTES, MEM_RESERVE, PAGE_EXECUTE_READWRITE) } as usize;
            assert_ne!(base, 0);
            let image = Image(base);
            for (rva, stand_in) in [
                (0x6B_9940, release as *const () as usize),
                (0x23D_5CD0, create as *const () as usize),
                (0x51D_0A60, look as *const () as usize),
                (0x4FE_FC40, ask as *const () as usize),
                (0x553_47E0, resident as *const () as usize),
            ] {
                let mut jump = vec![0xFF, 0x25, 0, 0, 0, 0];
                jump.extend(stand_in.to_le_bytes());
                image.put(rva, &jump);
            }
            image.put(BUFFER_MODULE, &7u32.to_le_bytes());
            image.put(UNPAUSED_CLOCK_MS, &0u32.to_le_bytes());
            image.put(FRAME_COUNT, &0u32.to_le_bytes());
            image
        }

        fn put(&self, rva: u32, bytes: &[u8]) {
            let at = self.0 + rva as usize;
            // SAFETY: within reserved region of `Image`.
            unsafe {
                assert!(!VirtualAlloc(at as *const _, bytes.len(), MEM_COMMIT, PAGE_EXECUTE_READWRITE).is_null());
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), at as *mut u8, bytes.len());
            }
        }

        fn placed(&self) -> (extern "system" fn(*mut u32, u64, u32, u32, u32), extern "system" fn(*mut u32) -> u8) {
            let f = darner_game::hooks::hooks(BUILD).unwrap().buffer_request.unwrap();
            self.put(f.request.rva as u32, f.request.entry);
            self.put(f.expired.rva as u32, f.expired.entry);
            install_for(BUILD, self.0).unwrap();
            // SAFETY: patched entries jump directly to `request` and `expired`.
            unsafe { (std::mem::transmute(self.0 + f.request.rva), std::mem::transmute(self.0 + f.expired.rva)) }
        }

        fn frame(&self, count: u32, frames_per_second: u32) -> u32 {
            let elapsed = (u64::from(count) * 1000 / u64::from(frames_per_second)) as u32;
            self.put(FRAME_COUNT, &count.to_le_bytes());
            self.put(UNPAUSED_CLOCK_MS, &elapsed.to_le_bytes());
            elapsed
        }
    }

    #[test]
    fn a_save_buffer_gets_the_console_s_wait_at_every_frame_rate() {
        let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        RESIDENT.store(0, Relaxed);
        let image = Image::new();
        let (request, expired) = image.placed();
        for frames_per_second in [30, 47, 60, 120, 240] {
            let mut handle = [0u32; 2];
            image.frame(0, frames_per_second);
            request(handle.as_mut_ptr(), 1_546_697, 1, 0x29, SAVE_BUFFER_FRAMES);
            let gave_up = (1..).map(|count| image.frame(count, frames_per_second)).find(|_| expired(handle.as_mut_ptr()) != 0).unwrap();
            let frame_ms = 1000 / frames_per_second + 1;
            assert!((CONSOLE_WAIT_MS..=CONSOLE_WAIT_MS + frame_ms).contains(&gave_up), "{frames_per_second} fps gave up after {gave_up} ms");
            assert_eq!(handle, [0, 0]);
        }
    }

    #[test]
    fn wrapping_past_u32_max_still_waits_full_console_duration() {
        let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        RESIDENT.store(0, Relaxed);
        let image = Image::new();
        let (request, expired) = image.placed();
        let start = u32::MAX - 1000;
        image.put(UNPAUSED_CLOCK_MS, &start.to_le_bytes());
        let mut handle = [0u32; 2];
        request(handle.as_mut_ptr(), 64, 1, 0x29, SAVE_BUFFER_FRAMES);
        assert_eq!(handle[1], 2332);
        for elapsed in [1000, 1001, 3332, 3333] {
            image.put(UNPAUSED_CLOCK_MS, &start.wrapping_add(elapsed).to_le_bytes());
            assert_eq!(expired(handle.as_mut_ptr()), 0, "expired at {elapsed} ms");
        }
        image.put(UNPAUSED_CLOCK_MS, &start.wrapping_add(3334).to_le_bytes());
        assert_eq!(expired(handle.as_mut_ptr()), 1);
        assert_eq!(handle, [0, 0]);
        assert_eq!(deadline_after(0u32.wrapping_sub(CONSOLE_WAIT_MS), SAVE_BUFFER_FRAMES), 1);
        assert_eq!(deadline_after(0, u32::MAX), 0x7FFF_FFFF);
    }

    #[test]
    fn the_request_makes_the_title_s_calls_in_order_and_respects_resident() {
        let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let image = Image::new();
        let (request, expired) = image.placed();
        CALLS.lock().unwrap().clear();
        let mut handle = [9u32, 9];
        request(handle.as_mut_ptr(), 0x1_0000_0010, 3, 0x29, SAVE_BUFFER_FRAMES);
        assert_eq!(
            *CALLS.lock().unwrap(),
            vec![Call::Released, Call::Created(0x1_0000_0010, 3), Call::Looked(0x51, 7), Call::Requested(0x62, 0x29)]
        );
        assert_eq!(handle[0], 0x1000_0062);
        // Once resident, overdue clock does not release or expire the buffer.
        RESIDENT.store(1, Relaxed);
        image.put(UNPAUSED_CLOCK_MS, &10_000u32.to_le_bytes());
        assert_eq!(expired(handle.as_mut_ptr()), 0);
        assert_eq!(handle[0], 0x1000_0062);
    }
}
