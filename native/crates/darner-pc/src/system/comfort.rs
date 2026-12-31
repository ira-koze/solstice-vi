//! Comfort features around the game window (docs/PC_SYSTEM.md, "The window"):
//! - keeping the screen and PC awake while the game runs;
//! - dark or system-matched title bar;
//! - suppressing Windows StickyKeys (5× Shift), FilterKeys (8 s Right Shift), and ToggleKeys
//!   (5 s Num Lock) popups while the game window is in the foreground, restoring user flags
//!   cleanly on focus loss, window close, or exit (ported from Clancy `38d511c`, GPL-3.0-or-later).
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::Relaxed, Ordering::SeqCst};
use std::sync::{Mutex, MutexGuard, OnceLock, TryLockError};
use std::time::Duration;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows_sys::Win32::System::Power::{PowerCreateRequest, PowerRequestDisplayRequired, PowerRequestSystemRequired, PowerSetRequest};
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW};
use windows_sys::Win32::System::Threading::{POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, IsWindow, SystemParametersInfoW};
use windows_sys::core::w;

use super::tasks::lock;
use super::window;

/// What asks Windows to keep the screen on; nought: nothing does.
static AWAKE: Mutex<usize> = Mutex::new(0);

/// The screen stays on and the PC awake, or both go by the player's power plan. (Somebody with a gamepad touches neither keys nor mouse.)
pub(crate) fn keep_awake(on: bool) {
    let mut held = lock(&AWAKE);
    match (on, *held) {
        (true, 0) => match asks_for_it() {
            Ok(request) => *held = request as usize,
            Err(e) => tracing::warn!("the screen may go off while the game runs: {e}"),
        },
        (false, request) if request != 0 => {
            // SAFETY: the handle made below, once. What it asked for goes with it.
            unsafe { CloseHandle(request as HANDLE) };
            *held = 0;
            tracing::info!("the screen goes off as the power plan has it");
        }
        _ => {}
    }
}

fn asks_for_it() -> std::io::Result<HANDLE> {
    // (`powercfg /requests` shows this.)
    let mut reason: Vec<u16> = "The game is running".encode_utf16().chain([0]).collect();
    let mut context = REASON_CONTEXT { Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING, ..Default::default() };
    context.Reason.SimpleReasonString = reason.as_mut_ptr();
    // SAFETY: a structure of the size Windows knows, with a text that lives for the call; then the handle it gave.
    unsafe {
        let request = PowerCreateRequest(&context);
        if request.is_null() || request == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        for what in [PowerRequestDisplayRequired, PowerRequestSystemRequired] {
            if PowerSetRequest(request, what) == 0 {
                let why = std::io::Error::last_os_error();
                CloseHandle(request);
                return Err(why);
            }
        }
        Ok(request)
    }
}

const AS_WINDOWS: u8 = 2;
static DARK: AtomicU8 = AtomicU8::new(AS_WINDOWS);

/// The title bar is dark, or bright; nothing: as Windows has its apps.
pub(crate) fn dark_title(dark: Option<bool>) {
    DARK.store(dark.map_or(AS_WINDOWS, u8::from), Relaxed);
    if let Some(window) = window::handle() {
        dress(window as HWND);
    }
}

/// Gives the window the title bar that is wanted: when it comes, when that changes, and when Windows' own colours do.
pub(super) fn dress(window: HWND) {
    let dark = match DARK.load(Relaxed) {
        AS_WINDOWS => windows_is_dark(),
        wish => wish != 0,
    };
    let on = i32::from(dark);
    // SAFETY: a whole number, as this attribute wants it. (An older Windows does not know it, and keeps its bar.)
    unsafe { DwmSetWindowAttribute(window, DWMWA_USE_IMMERSIVE_DARK_MODE as u32, (&raw const on).cast(), size_of_val(&on) as u32) };
    shortcuts::watch(window);
}

fn windows_is_dark() -> bool {
    let (mut bright, mut bytes) = (1u32, 4u32);
    // SAFETY: a question for a number, with room for it.
    let answer = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&raw mut bright).cast(),
            &mut bytes,
        )
    };
    answer == 0 && bright == 0
}

// ---- Windows Accessibility Shortcut Suppression (StickyKeys / ToggleKeys / FilterKeys) ---------------------------------------------------

mod shortcuts {
    use super::*;

    /// The feature is on (`SKF_STICKYKEYSON` and the like).
    const IN_USE: u32 = 1;
    /// Its shortcut works, and asks before turning it on (`SKF_HOTKEYACTIVE`, `SKF_CONFIRMHOTKEY`).
    const SHORTCUT: u32 = 4 | 8;

    pub(super) struct Feature {
        pub(super) name: &'static str,
        /// The words of its structure: the size in bytes, the flags, then its own.
        pub(super) words: usize,
        /// `SPI_GET...` and `SPI_SET...`.
        pub(super) read: u32,
        pub(super) write: u32,
        /// Its key under `HKCU\Control Panel\Accessibility`, whose `Flags` are the flags the user has saved.
        pub(super) key: &'static str,
    }

    pub(super) const FEATURES: [Feature; 3] = [
        Feature { name: "Sticky Keys", words: 2, read: 0x3a, write: 0x3b, key: "StickyKeys" },
        Feature { name: "Toggle Keys", words: 2, read: 0x34, write: 0x35, key: "ToggleKeys" },
        Feature { name: "Filter Keys", words: 6, read: 0x32, write: 0x33, key: "Keyboard Response" },
    ];

    /// A structure of any of the three; the words past `Feature::words` are 0.
    pub(super) type Settings = [u32; 6];

    /// Per feature, the settings to put back.
    #[derive(Default)]
    pub(super) struct Held([Option<Settings>; 3]);

    pub(super) trait Keyboard {
        fn read(&self, feature: &Feature) -> Option<Settings>;
        fn saved_flags(&self, feature: &Feature) -> Option<u32>;
        fn write(&self, feature: &Feature, settings: Settings) -> bool;
    }

    fn without_shortcut(mut settings: Settings) -> Settings {
        settings[1] &= !SHORTCUT;
        settings
    }

    /// What to put back later if the shortcut is to go off now: the settings as they are, or, where only the shortcut
    /// is missing from the saved ones (a killed run), with the saved flags.
    fn worth_holding(keyboard: &impl Keyboard, feature: &Feature) -> Option<Settings> {
        let mut found = keyboard.read(feature)?;
        if found[1] & SHORTCUT == 0 {
            found[1] = keyboard.saved_flags(feature).filter(|saved| saved & !SHORTCUT == found[1])?;
        }
        (found[1] & IN_USE == 0 && found[1] & SHORTCUT != 0).then_some(found)
    }

    /// Turns the shortcuts off; the names of those newly held. Safe to repeat.
    pub(super) fn set_aside(keyboard: &impl Keyboard, held: &mut Held) -> Vec<&'static str> {
        let mut names = Vec::new();
        for (feature, place) in FEATURES.iter().zip(&mut held.0) {
            if let Some(kept) = *place {
                // Another program has put back just what is held: off again.
                if keyboard.read(feature) == Some(kept) {
                    keyboard.write(feature, without_shortcut(kept));
                }
            } else if let Some(found) = worth_holding(keyboard, feature)
                && keyboard.write(feature, without_shortcut(found))
            {
                *place = Some(found);
                names.push(feature.name);
            }
        }
        names
    }

    /// Puts back what is held, unless it was changed meanwhile.
    pub(super) fn put_back(keyboard: &impl Keyboard, held: &mut Held) {
        for (feature, place) in FEATURES.iter().zip(&mut held.0) {
            if let Some(kept) = place.take()
                && keyboard.read(feature) == Some(without_shortcut(kept))
            {
                keyboard.write(feature, kept);
            }
        }
    }

    pub(super) fn enabled_from_env(darner: Option<&str>, clancy: Option<&str>) -> bool {
        let is_off = |v: Option<&str>| v.is_some_and(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false"));
        !is_off(darner) && !is_off(clancy)
    }

    fn wanted() -> bool {
        static WANTED: OnceLock<bool> = OnceLock::new();
        *WANTED.get_or_init(|| {
            enabled_from_env(std::env::var("DARNER_STICKY_KEYS").ok().as_deref(), std::env::var("CLANCY_STICKY_KEYS").ok().as_deref())
        })
    }

    static HELD: Mutex<Held> = Mutex::new(Held([None; 3]));
    /// The game is ending: nothing is set aside any more.
    static ENDED: AtomicBool = AtomicBool::new(false);

    /// The held settings, waiting a moment at most: a crash can come with the lock taken.
    fn held() -> Option<MutexGuard<'static, Held>> {
        for _ in 0..20 {
            match HELD.try_lock() {
                Ok(held) => return Some(held),
                Err(TryLockError::Poisoned(held)) => return Some(held.into_inner()),
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(1)),
            }
        }
        None
    }

    /// The game's window comes to the front, or is there no longer.
    fn in_front(is: bool) {
        if !wanted() || ENDED.load(SeqCst) {
            return;
        }
        let Some(mut held) = held() else { return };
        if !is {
            return put_back(&Windows, &mut held);
        }
        let names = set_aside(&Windows, &mut held);
        static SAID: AtomicBool = AtomicBool::new(false);
        if !names.is_empty() && !SAID.swap(true, Relaxed) {
            tracing::info!(
                "keyboard: the shortcuts of {} are off while the game is in front, such as Shift pressed five times (DARNER_STICKY_KEYS=0: not)",
                names.join(", ")
            );
        }
    }

    /// The game ends: the shortcuts come back and stay.
    pub(super) fn restore() {
        ENDED.store(true, SeqCst);
        if let Some(mut held) = held() {
            put_back(&Windows, &mut held);
        }
    }

    extern "C" fn on_process_exit() {
        restore();
    }

    /// Starts the focus watcher for `window` once (zero hooks required in `window.rs` / `ending.rs`).
    pub(super) fn watch(window: HWND) {
        if cfg!(test) || window.is_null() || !wanted() {
            return;
        }
        static WATCHING: AtomicBool = AtomicBool::new(false);
        if WATCHING.swap(true, SeqCst) {
            return;
        }
        unsafe extern "C" {
            fn atexit(cb: extern "C" fn()) -> i32;
        }
        // SAFETY: plain process-exit hook registering an idempotent restore callback.
        unsafe { let _ = atexit(on_process_exit); }
        let raw = window as usize;
        // Apply immediately if the game window is already foreground.
        // SAFETY: plain Win32 query comparing window handles.
        if unsafe { GetForegroundWindow() } == window {
            in_front(true);
        }
        let _ = std::thread::Builder::new().name("pc-shortcuts".into()).spawn(move || {
            let hwnd = raw as HWND;
            let mut active = unsafe { GetForegroundWindow() } == hwnd;
            if active {
                in_front(true);
            }
            while !ENDED.load(SeqCst) {
                std::thread::sleep(Duration::from_millis(120));
                // SAFETY: plain Win32 queries on the game's top-level window handle.
                let alive = unsafe { IsWindow(hwnd) != 0 };
                if !alive {
                    restore();
                    break;
                }
                let front = unsafe { GetForegroundWindow() } == hwnd;
                if front != active {
                    active = front;
                    in_front(front);
                }
            }
        });
    }

    pub(super) struct Windows;

    impl Keyboard for Windows {
        fn read(&self, feature: &Feature) -> Option<Settings> {
            let mut settings = Settings::default();
            let bytes = (feature.words * 4) as u32;
            settings[0] = bytes;
            // SAFETY: a buffer at least as large as the size said.
            let done = unsafe { SystemParametersInfoW(feature.read, bytes, settings.as_mut_ptr().cast(), 0) };
            (done != 0).then_some(settings)
        }

        fn saved_flags(&self, feature: &Feature) -> Option<u32> {
            let wide = |s: String| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
            let path = wide(format!("Control Panel\\Accessibility\\{}", feature.key));
            let name = wide("Flags".to_owned());
            let mut text = [0u16; 16];
            let mut bytes = size_of_val(&text) as u32;
            // SAFETY: terminated names, and a buffer of the size said; it only reads.
            let failed = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    path.as_ptr(),
                    name.as_ptr(),
                    RRF_RT_REG_SZ,
                    std::ptr::null_mut(),
                    text.as_mut_ptr().cast(),
                    &mut bytes,
                )
            };
            let end = text.iter().position(|&c| c == 0)?;
            (failed == 0).then(|| String::from_utf16_lossy(&text[..end]).trim().parse().ok())?
        }

        /// The last argument is 0: for this session, nothing written to the registry.
        fn write(&self, feature: &Feature, mut settings: Settings) -> bool {
            let bytes = (feature.words * 4) as u32;
            // SAFETY: as in `read`.
            unsafe { SystemParametersInfoW(feature.write, bytes, settings.as_mut_ptr().cast(), 0) != 0 }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::shortcuts::{FEATURES, Feature, Held, Keyboard, Settings, Windows, enabled_from_env, put_back, set_aside};
    use super::*;
    use std::cell::{Cell, RefCell};

    #[test]
    fn the_screen_is_kept_on_once_and_let_go() {
        keep_awake(true);
        let held = *lock(&AWAKE);
        keep_awake(true);
        assert!(held != 0 && *lock(&AWAKE) == held);
        keep_awake(false);
        keep_awake(false);
        assert_eq!(*lock(&AWAKE), 0);
    }

    /// A keyboard of the tests': none of them touches this PC's settings.
    struct Fake {
        now: RefCell<[Settings; 3]>,
        saved: [u32; 3],
        writes: Cell<usize>,
        refuses: bool,
    }

    fn at(feature: &Feature) -> usize {
        FEATURES.iter().position(|f| f.key == feature.key).unwrap()
    }

    impl Keyboard for Fake {
        fn read(&self, feature: &Feature) -> Option<Settings> {
            Some(self.now.borrow()[at(feature)])
        }

        fn saved_flags(&self, feature: &Feature) -> Option<u32> {
            Some(self.saved[at(feature)])
        }

        fn write(&self, feature: &Feature, settings: Settings) -> bool {
            if !self.refuses {
                self.now.borrow_mut()[at(feature)] = settings;
                self.writes.set(self.writes.get() + 1);
            }
            !self.refuses
        }
    }

    /// Windows' flags on a new PC, and the same without the shortcuts.
    const NEW_PC: [u32; 3] = [510, 62, 126];
    const QUIET: [u32; 3] = [498, 50, 114];

    fn fake(flags: [u32; 3]) -> Fake {
        let [sticky, toggle, filter] = flags;
        let now = [[8, sticky, 0, 0, 0, 0], [8, toggle, 0, 0, 0, 0], [24, filter, 1000, 1000, 500, 0]];
        Fake { now: RefCell::new(now), saved: flags, writes: Cell::new(0), refuses: false }
    }

    fn flags(k: &Fake) -> [u32; 3] {
        k.now.borrow().map(|s| s[1])
    }

    #[test]
    fn the_shortcuts_are_off_in_the_game_and_back_after_it() {
        let (k, mut held) = (fake(NEW_PC), Held::default());
        let before = *k.now.borrow();
        assert_eq!(set_aside(&k, &mut held), ["Sticky Keys", "Toggle Keys", "Filter Keys"]);
        assert_eq!(flags(&k), QUIET);
        assert_eq!(k.now.borrow()[2][2..], before[2][2..], "nothing but the flags changes");
        assert!(set_aside(&k, &mut held).is_empty(), "a second look changes nothing");
        assert_eq!(k.writes.get(), 3);
        put_back(&k, &mut held);
        assert_eq!(*k.now.borrow(), before);
        put_back(&k, &mut held);
        assert_eq!(k.writes.get(), 6);
    }

    #[test]
    fn a_feature_in_use_or_a_shortcut_already_off_is_left_alone() {
        let flags_then = [511, 50, 127];
        let (k, mut held) = (fake(flags_then), Held::default());
        assert!(set_aside(&k, &mut held).is_empty());
        put_back(&k, &mut held);
        assert_eq!((flags(&k), k.writes.get()), (flags_then, 0));
    }

    #[test]
    fn what_a_killed_game_left_off_comes_back_from_the_saved_settings() {
        let (mut k, mut held) = (fake(QUIET), Held::default());
        k.saved = NEW_PC;
        assert_eq!(set_aside(&k, &mut held).len(), 3);
        put_back(&k, &mut held);
        assert_eq!(flags(&k), NEW_PC);
    }

    #[test]
    fn saved_settings_that_differ_in_more_than_the_shortcut_are_not_used() {
        let (mut k, mut held) = (fake(QUIET), Held::default());
        k.saved = [NEW_PC[0] ^ 0x100, QUIET[1], NEW_PC[2] | 1];
        assert!(set_aside(&k, &mut held).is_empty());
        put_back(&k, &mut held);
        assert_eq!((flags(&k), k.writes.get()), (QUIET, 0));
    }

    #[test]
    fn a_change_the_player_makes_meanwhile_is_kept() {
        let (k, mut held) = (fake(NEW_PC), Held::default());
        set_aside(&k, &mut held);
        k.now.borrow_mut()[0][1] = 511;
        put_back(&k, &mut held);
        assert_eq!(flags(&k), [511, 62, 126]);
    }

    #[test]
    fn shortcuts_another_program_puts_back_during_the_game_are_set_aside_again() {
        let (k, mut held) = (fake(NEW_PC), Held::default());
        set_aside(&k, &mut held);
        k.now.borrow_mut()[0][1] = NEW_PC[0];
        set_aside(&k, &mut held);
        assert_eq!(flags(&k), QUIET);
        put_back(&k, &mut held);
        assert_eq!(flags(&k), NEW_PC);
    }

    #[test]
    fn a_refusal_of_windows_holds_nothing() {
        let (mut k, mut held) = (fake(NEW_PC), Held::default());
        k.refuses = true;
        assert!(set_aside(&k, &mut held).is_empty());
        k.refuses = false;
        put_back(&k, &mut held);
        assert_eq!(k.writes.get(), 0);
    }

    #[test]
    fn sticky_keys_opt_out_honors_darner_and_clancy_env_vars() {
        assert!(enabled_from_env(None, None));
        assert!(enabled_from_env(Some("1"), None));
        assert!(!enabled_from_env(Some("0"), None));
        assert!(!enabled_from_env(Some("off"), None));
        assert!(!enabled_from_env(None, Some("0")));
    }

    /// On Windows (or Wine): the three calls take the sizes said. Reads only.
    #[test]
    fn windows_answers_for_the_three() {
        for feature in &FEATURES {
            if let Some(settings) = Windows.read(feature) {
                assert_eq!(settings[0], feature.words as u32 * 4, "{}", feature.name);
            }
        }
    }
}
