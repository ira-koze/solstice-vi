//! Win32 platform primitives: Single-Instance Named Mutex, Kill-on-Close Job Object,
//! DPI-aware `SPI_GETWORKAREA` 88% window sizing, and Windows 11 Obsidian DWM styling.

use anyhow::{Result, bail};

pub const WINDOW_CLASS_NAME: &str = "SolsticeVILauncherWindow";
pub const WINDOW_TITLE: &str = "Solstice Studio";
pub const SINGLE_INSTANCE_MUTEX: &str = r"Local\SolsticeVILauncher_SingleInstance";

pub const DEFAULT_LOGICAL_WIDTH: f64 = 1160.0;
pub const DEFAULT_LOGICAL_HEIGHT: f64 = 740.0;
pub const MIN_LOGICAL_WIDTH: f64 = 900.0;
pub const MIN_LOGICAL_HEIGHT: f64 = 600.0;
pub const WORKAREA_MAX_RATIO: f64 = 0.88;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkArea {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowGeometry {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub min_width: u32,
    pub min_height: u32,
}

/// Computes physical pixel placement & bounds for a DPI-aware frameless window:
/// default `1160 x 740` logical px (`min 900 x 600` logical px), clamped to `<= 88%`
/// of the primary monitor work-area (`SPI_GETWORKAREA`) and centered inside it.
pub fn compute_window_geometry(work_area: WorkArea, scale_factor: f64) -> WindowGeometry {
    let scale = if scale_factor.is_finite() && scale_factor > 0.25 {
        scale_factor
    } else {
        1.0
    };
    let avail_w = work_area.width.max(320);
    let avail_h = work_area.height.max(240);

    let max_w = ((avail_w as f64) * WORKAREA_MAX_RATIO).floor().max(320.0) as u32;
    let max_h = ((avail_h as f64) * WORKAREA_MAX_RATIO).floor().max(240.0) as u32;

    let desired_w = (DEFAULT_LOGICAL_WIDTH * scale).round() as u32;
    let desired_h = (DEFAULT_LOGICAL_HEIGHT * scale).round() as u32;

    let raw_min_w = (MIN_LOGICAL_WIDTH * scale).round() as u32;
    let raw_min_h = (MIN_LOGICAL_HEIGHT * scale).round() as u32;

    let min_width = raw_min_w.min(max_w);
    let min_height = raw_min_h.min(max_h);

    let width = desired_w.min(max_w).max(min_width);
    let height = desired_h.min(max_h).max(min_height);

    let x = work_area.x + ((avail_w.saturating_sub(width)) / 2) as i32;
    let y = work_area.y + ((avail_h.saturating_sub(height)) / 2) as i32;

    WindowGeometry {
        x,
        y,
        width,
        height,
        min_width,
        min_height,
    }
}

#[cfg(windows)]
fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
pub struct SingleInstanceGuard {
    handle: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: Valid mutex handle owned exclusively by this guard.
            unsafe {
                let _ = windows_sys::Win32::Foundation::CloseHandle(self.handle);
            }
        }
    }
}

#[cfg(windows)]
pub enum SingleInstanceOutcome {
    Primary(SingleInstanceGuard),
    AlreadyRunning,
}

#[cfg(windows)]
pub fn acquire_single_instance() -> SingleInstanceOutcome {
    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, GetLastError};
    use windows_sys::Win32::System::Threading::CreateMutexW;

    let name = to_wide(SINGLE_INSTANCE_MUTEX);
    // SAFETY: NUL-terminated wide mutex name, default security attributes.
    let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    let err = unsafe { GetLastError() };
    if handle.is_null() {
        if err == ERROR_ACCESS_DENIED {
            focus_existing_launcher_window();
            return SingleInstanceOutcome::AlreadyRunning;
        }
        return SingleInstanceOutcome::Primary(SingleInstanceGuard {
            handle: std::ptr::null_mut(),
        });
    }
    if err == ERROR_ALREADY_EXISTS {
        // SAFETY: Closing our duplicate handle before focusing the primary instance.
        unsafe {
            let _ = windows_sys::Win32::Foundation::CloseHandle(handle);
        }
        focus_existing_launcher_window();
        return SingleInstanceOutcome::AlreadyRunning;
    }
    SingleInstanceOutcome::Primary(SingleInstanceGuard { handle })
}

#[cfg(windows)]
pub fn focus_existing_launcher_window() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowW, IsIconic, SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindow,
    };

    let class_w = to_wide(WINDOW_CLASS_NAME);
    let title_w = to_wide(WINDOW_TITLE);

    // SAFETY: FindWindowW with NUL-terminated class/title strings.
    let mut hwnd = unsafe { FindWindowW(class_w.as_ptr(), std::ptr::null()) };
    if hwnd.is_null() {
        hwnd = unsafe { FindWindowW(std::ptr::null(), title_w.as_ptr()) };
    }
    if hwnd.is_null() {
        return false;
    }
    // SAFETY: Valid top-level window handle located via FindWindowW.
    unsafe {
        let cmd = if IsIconic(hwnd) != 0 { SW_RESTORE } else { SW_SHOW };
        let _ = ShowWindow(hwnd, cmd);
        let _ = SetForegroundWindow(hwnd);
    }
    true
}

/// Win32 Job Object configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` so closing or
/// terminating `Solstice-Launcher.exe` automatically reaps the entire Python Studio process tree.
#[cfg(windows)]
pub struct JobObject {
    handle: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
// SAFETY: Win32 Job Object kernel HANDLE is thread-safe to transfer across threads.
unsafe impl Send for JobObject {}
#[cfg(windows)]
unsafe impl Sync for JobObject {}

#[cfg(windows)]
impl JobObject {
    pub fn new_kill_on_close() -> Result<Self> {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::JobObjects::{
            CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };

        // SAFETY: Anonymous Win32 Job Object creation.
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            bail!("CreateJobObjectW failed: {}", std::io::Error::last_os_error());
        }

        // SAFETY: Plain C struct zero-initialized.
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

        // SAFETY: Valid job handle and sized JOBOBJECT_EXTENDED_LIMIT_INFORMATION buffer.
        let ok = unsafe {
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            // SAFETY: Cleaning up job handle on configuration failure.
            unsafe {
                let _ = CloseHandle(handle);
            }
            bail!("SetInformationJobObject(KILL_ON_JOB_CLOSE) failed: {err}");
        }

        Ok(Self { handle })
    }

    pub fn assign_child(&self, child: &std::process::Child) -> Result<()> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;

        let proc_handle = child.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE;
        // SAFETY: Both job handle and child process handle are valid kernel handles.
        let ok = unsafe { AssignProcessToJobObject(self.handle, proc_handle) };
        if ok == 0 {
            bail!(
                "AssignProcessToJobObject failed: {}",
                std::io::Error::last_os_error()
            );
        }
        Ok(())
    }
}

#[cfg(windows)]
impl Drop for JobObject {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: Closing the job handle triggers JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE.
            unsafe {
                let _ = windows_sys::Win32::Foundation::CloseHandle(self.handle);
            }
        }
    }
}

#[cfg(windows)]
pub fn primary_work_area() -> WorkArea {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SM_CXSCREEN, SM_CYSCREEN, SPI_GETWORKAREA, SystemParametersInfoW, GetSystemMetrics,
    };

    let mut rect = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: SPI_GETWORKAREA writes into a valid RECT struct.
    let ok = unsafe {
        SystemParametersInfoW(SPI_GETWORKAREA, 0, (&raw mut rect).cast(), 0)
    };
    if ok != 0 && rect.right > rect.left && rect.bottom > rect.top {
        return WorkArea {
            x: rect.left,
            y: rect.top,
            width: (rect.right - rect.left) as u32,
            height: (rect.bottom - rect.top) as u32,
        };
    }

    // SAFETY: GetSystemMetrics has no memory safety preconditions.
    let sw = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(1280) as u32;
    let sh = unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(720) as u32;
    WorkArea {
        x: 0,
        y: 0,
        width: sw,
        height: sh.saturating_sub(48),
    }
}

#[cfg(windows)]
pub fn system_scale_factor() -> f64 {
    use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
    // SAFETY: GetDpiForSystem reads process/system DPI with no pointer args.
    let dpi = unsafe { GetDpiForSystem() };
    if dpi >= 72 {
        f64::from(dpi) / 96.0
    } else {
        1.0
    }
}

/// Applies Obsidian Pro (`#07080a`) dark background brush, immersive dark mode,
/// subtle dark border hairline, and Windows 11 hardware-rounded corners to `hwnd`.
#[cfg(windows)]
pub fn apply_obsidian_window_frame(hwnd_raw: isize) {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::Graphics::Dwm::{
        DWMWCP_ROUND, DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
        DWMWA_WINDOW_CORNER_PREFERENCE, DwmSetWindowAttribute,
    };
    use windows_sys::Win32::Graphics::Gdi::CreateSolidBrush;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GCLP_HBRBACKGROUND, SetClassLongPtrW};

    let hwnd = hwnd_raw as HWND;
    if hwnd.is_null() {
        return;
    }

    let dark_mode: u32 = 1;
    let corner_round: u32 = DWMWCP_ROUND as u32;
    // COLORREF is 0x00BBGGRR: #07080a -> R=0x07, G=0x08, B=0x0A -> 0x000A0807
    let caption_color: u32 = 0x000A_0807;
    // Subtle translucent-equivalent obsidian hairline border: #1b1f28 -> 0x00281F1B
    let border_color: u32 = 0x0028_1F1B;

    // SAFETY: Valid HWND and 4-byte u32 attribute values per DwmSetWindowAttribute contract.
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            (&raw const dark_mode).cast(),
            std::mem::size_of::<u32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            (&raw const corner_round).cast(),
            std::mem::size_of::<u32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_CAPTION_COLOR as u32,
            (&raw const caption_color).cast(),
            std::mem::size_of::<u32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR as u32,
            (&raw const border_color).cast(),
            std::mem::size_of::<u32>() as u32,
        );

        let brush = CreateSolidBrush(caption_color);
        if !brush.is_null() {
            let _ = SetClassLongPtrW(hwnd, GCLP_HBRBACKGROUND, brush as isize);
        }
    }
}

/// Attaches to an existing parent console ONLY when stdout is not already redirected/piped,
/// so both interactive terminals and piped `--self-test` callers receive stdout without ever
/// creating a console window on normal GUI double-click starts.
#[cfg(windows)]
pub fn attach_parent_console_if_present() {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_OUTPUT_HANDLE,
    };
    // SAFETY: Standard Win32 console handle check and optional parent console attach.
    unsafe {
        let out = GetStdHandle(STD_OUTPUT_HANDLE);
        if out.is_null() || out == INVALID_HANDLE_VALUE {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

#[cfg(windows)]
pub fn show_error_dialog(title: &str, message: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
    let title_w = to_wide(title);
    let msg_w = to_wide(message);
    // SAFETY: NUL-terminated UTF-16 strings with null owner HWND.
    unsafe {
        let _ = MessageBoxW(
            std::ptr::null_mut(),
            msg_w.as_ptr(),
            title_w.as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geometry_clamps_to_88_percent_on_1080p_at_125_dpi_and_centers() {
        // 1920x1080 physical display with 60px taskbar at 125% DPI -> work-area 1920x1020.
        // 1160x740 logical @ 1.25 = 1450x925 physical; 88% of 1020 = 897 physical!
        let wa = WorkArea {
            x: 0,
            y: 0,
            width: 1920,
            height: 1020,
        };
        let geom = compute_window_geometry(wa, 1.25);
        assert_eq!(geom.width, 1450);
        assert_eq!(geom.height, 897, "must clamp height <= 88% of 1020px work-area");
        assert!(geom.width <= (1920.0 * 0.88) as u32);
        assert!(geom.height <= (1020.0 * 0.88) as u32);
        assert_eq!(geom.x, (1920 - 1450) / 2);
        assert_eq!(geom.y, (1020 - 897) / 2);
        assert!(geom.min_width <= geom.width && geom.min_height <= geom.height);
    }

    #[test]
    fn geometry_uses_exact_1160x740_on_1080p_100_dpi_and_1440p() {
        let wa_1080 = WorkArea {
            x: 0,
            y: 0,
            width: 1920,
            height: 1032,
        };
        let g1 = compute_window_geometry(wa_1080, 1.0);
        assert_eq!((g1.width, g1.height), (1160, 740));
        assert_eq!((g1.min_width, g1.min_height), (900, 600));
        assert_eq!((g1.x, g1.y), (380, 146));

        let wa_1440 = WorkArea {
            x: 100,
            y: 40,
            width: 2560,
            height: 1392,
        };
        let g2 = compute_window_geometry(wa_1440, 1.25);
        assert_eq!((g2.width, g2.height), (1450, 925));
        assert_eq!(g2.x, 100 + (2560 - 1450) / 2);
        assert_eq!(g2.y, 40 + (1392 - 925) / 2);
    }

    #[test]
    fn geometry_handles_high_150_dpi_and_small_768p_workareas_safely() {
        // 1920x1020 @ 150% DPI: desired 1740x1110, 88% limit = 1689x897 -> clamps both axes!
        let wa_150 = WorkArea {
            x: 0,
            y: 0,
            width: 1920,
            height: 1020,
        };
        let g = compute_window_geometry(wa_150, 1.5);
        assert_eq!((g.width, g.height), (1689, 897));
        assert!(g.min_width <= g.width && g.min_height <= g.height);

        // Small 1366x720 work-area @ 100% DPI: 88% height = 633
        let wa_small = WorkArea {
            x: 0,
            y: 0,
            width: 1366,
            height: 720,
        };
        let gs = compute_window_geometry(wa_small, 1.0);
        assert_eq!((gs.width, gs.height), (1160, 633));
        assert_eq!((gs.min_width, gs.min_height), (900, 600));
    }

    #[cfg(windows)]
    #[test]
    fn job_object_kill_on_close_creates_and_drops_cleanly() {
        let job = JobObject::new_kill_on_close().expect("Win32 Job Object creation");
        drop(job);
    }
}
