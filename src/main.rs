#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![allow(deprecated)]

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui;
use windows::core::{w, GUID, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, FILETIME, HANDLE, HINSTANCE, HWND, LPARAM,
    LRESULT, POINT, RECT, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{
    CallNtPowerInformation, RegisterPowerSettingNotification, SetThreadExecutionState,
    SystemBatteryState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED, EXECUTION_STATE, POWERBROADCAST_SETTING,
    SYSTEM_BATTERY_STATE,
};
use windows::Win32::System::ProcessStatus::{
    EmptyWorkingSet, EnumProcesses, GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
};
use windows::Win32::System::SystemInformation::{GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, GetCurrentProcess, GetProcessTimes, OpenEventW, OpenProcess,
    QueryFullProcessImageNameW, SetEvent, SetPriorityClass, WaitForSingleObject,
    BELOW_NORMAL_PRIORITY_CLASS, EVENT_MODIFY_STATE, INFINITE, PROCESS_NAME_FORMAT,
    PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_WARNING, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW, SHEmptyRecycleBinW, SHQueryRecycleBinW, SHERB_NOCONFIRMATION,
    SHERB_NOPROGRESSUI, SHERB_NOSOUND, SHQUERYRBINFO,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForSystem, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DispatchMessageW,
    FindWindowW, GetCursorPos, GetForegroundWindow, GetMessageW, GetSystemMetrics,
    GetWindowThreadProcessId, LoadImageW, PostMessageW,
    RegisterClassW, RegisterWindowMessageW, SetForegroundWindow, SetWindowPos, ShowWindow,
    SystemParametersInfoW, TrackPopupMenu,
    TranslateMessage, DEVICE_NOTIFY_WINDOW_HANDLE, HMENU, HWND_TOP, HICON, IMAGE_ICON, LR_DEFAULTCOLOR,
    LR_SHARED, MF_CHECKED, MF_SEPARATOR, MF_STRING, MSG, PBT_POWERSETTINGCHANGE, SM_CXSMICON, SM_CYSMICON,
    SPI_GETWORKAREA, SW_HIDE, SW_RESTORE, SW_SHOW, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
    SWP_SHOWWINDOW, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    WINDOW_EX_STYLE, WM_APP, WM_CLOSE, WM_CONTEXTMENU, WM_NULL, WM_POWERBROADCAST, WM_RBUTTONUP,
    WNDCLASSW, WS_POPUP,
};

const DESIGN_MWH: f32 = 54_700.0; // design capacity of this laptop's battery
const GB: f64 = 1024.0 * 1024.0 * 1024.0;
const NO_WINDOW: u32 = 0x0800_0000;

const LOGO_PNG: &[u8] = include_bytes!("../assets/lapcare.png");

/// Decodes the bundled LapCare logo (256x256 RGBA) for the window icon,
/// taskbar and the in-app sidebar.
fn logo_color_image() -> Option<egui::ColorImage> {
    let img = image::load_from_memory_with_format(LOGO_PNG, image::ImageFormat::Png)
        .ok()?
        .to_rgba8();
    let (w, h) = img.dimensions();
    Some(egui::ColorImage::from_rgba_unmultiplied(
        [w as usize, h as usize],
        img.as_raw(),
    ))
}

/// Raw unmultiplied RGBA pixels for the native window / taskbar icon.
fn logo_rgba() -> Option<(Vec<u8>, u32, u32)> {
    let img = image::load_from_memory_with_format(LOGO_PNG, image::ImageFormat::Png)
        .ok()?
        .to_rgba8();
    let (w, h) = img.dimensions();
    Some((img.into_raw(), w, h))
}

// RigSight-inspired dark palette
const BG: egui::Color32 = egui::Color32::from_rgb(8, 8, 10);
const SIDEBAR_BG: egui::Color32 = egui::Color32::from_rgb(12, 12, 14);
const CARD: egui::Color32 = egui::Color32::from_rgb(18, 18, 21);
const TILE: egui::Color32 = egui::Color32::from_rgb(25, 25, 29);
const STROKE: egui::Color32 = egui::Color32::from_rgb(38, 38, 44);
const TEXT: egui::Color32 = egui::Color32::from_rgb(237, 237, 242);
const MUTED: egui::Color32 = egui::Color32::from_rgb(140, 140, 152);
const ACCENT: egui::Color32 = egui::Color32::from_rgb(92, 226, 142);
const BLUE: egui::Color32 = egui::Color32::from_rgb(96, 165, 250);
const PURPLE: egui::Color32 = egui::Color32::from_rgb(167, 139, 250);
const TEAL: egui::Color32 = egui::Color32::from_rgb(45, 212, 191);
const GREEN: egui::Color32 = ACCENT;
const AMBER: egui::Color32 = egui::Color32::from_rgb(240, 190, 90);
const RED: egui::Color32 = egui::Color32::from_rgb(240, 110, 110);

// ---------------------------------------------------------------- helpers

fn local_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Users\arrav\AppData\Local"))
}

fn base_dir() -> PathBuf {
    local_dir().join("LapCare")
}

fn fmt_bytes(b: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB_F: f64 = MB * 1024.0;
    let b = b as f64;
    if b >= GB_F {
        format!("{:.2} GB", b / GB_F)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{:.0} B", b)
    }
}

fn fmt_uptime(secs: u64) -> String {
    let d = secs / 86400;
    let h = (secs % 86400) / 3600;
    let m = (secs % 3600) / 60;
    if d > 0 {
        format!("{}d {}h {}m", d, h, m)
    } else if h > 0 {
        format!("{}h {}m", h, m)
    } else {
        format!("{}m", m)
    }
}

fn fmt_dur(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    if h > 0 {
        format!("{}h {:02}m", h, m)
    } else {
        format!("{}m {:02}s", m, secs % 60)
    }
}

fn fmt_hours(h: f32) -> String {
    if !h.is_finite() || h <= 0.0 {
        "-".to_string()
    } else {
        format!("{}h {:02}m", h as u64, ((h - h.floor()) * 60.0) as u64)
    }
}

fn fmt_clock(ts: i64) -> String {
    use chrono::TimeZone;
    match chrono::Local.timestamp_opt(ts, 0).single() {
        Some(dt) => dt.format("%d-%m %H:%M").to_string(),
        None => "-".to_string(),
    }
}

fn fmt_ts_secs(ts: i64) -> String {
    use chrono::TimeZone;
    match chrono::Local.timestamp_opt(ts, 0).single() {
        Some(dt) => dt.format("%d-%m %H:%M:%S").to_string(),
        None => "-".to_string(),
    }
}

// ---------------------------------------------------------------- tray icon

static TRAY_QUIT: AtomicBool = AtomicBool::new(false);
static RESTORE_REQUESTED: AtomicBool = AtomicBool::new(false);
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
static KEEP_AWAKE: AtomicBool = AtomicBool::new(true);
static TRAY_HWND: AtomicUsize = AtomicUsize::new(0);
static APP_CTX: OnceLock<egui::Context> = OnceLock::new();
const WM_TRAYICON: u32 = WM_APP + 1;
const WM_KEEP_AWAKE_MSG: u32 = WM_APP + 2;
const RESTORE_EVENT: PCWSTR = w!("Local\\LapCare_RestoreEvent");

/// Ask the GUI (same process) to show/unhide its window through egui, so
/// winit's own visibility state stays in sync.
fn request_restore() {
    RESTORE_REQUESTED.store(true, Ordering::SeqCst);
    unsafe {
        if let Ok(hwnd) = FindWindowW(PCWSTR::null(), w!("LapCare")) {
            if !hwnd.0.is_null() {
                // Put the tool window back at its on-screen position (it may
                // have been parked off-screen while hidden in the tray).
                let (_, pos) = initial_window_geometry();
                let scale = GetDpiForSystem().max(96) as f32 / 96.0;
                let x = (pos[0] * scale).round() as i32;
                let y = (pos[1] * scale).round() as i32;
                let _ = ShowWindow(hwnd, SW_SHOW);
                let _ = ShowWindow(hwnd, SW_RESTORE);
                let _ = SetWindowPos(
                    hwnd,
                    HWND_TOP,
                    x,
                    y,
                    0,
                    0,
                    SWP_NOSIZE | SWP_SHOWWINDOW | SWP_NOACTIVATE,
                );
                let _ = SetForegroundWindow(hwnd);
            }
        }
    }
    if let Some(ctx) = APP_CTX.get() {
        ctx.request_repaint();
    }
}

/// First instance: wait for a later launch to signal the named event.
fn spawn_restore_watcher() {
    unsafe {
        let Ok(event) = CreateEventW(None, false, false, RESTORE_EVENT) else {
            return;
        };
        let raw = event.0 as isize;
        thread::spawn(move || loop {
            let event = HANDLE(raw as *mut core::ffi::c_void);
            if WaitForSingleObject(event, INFINITE) == WAIT_OBJECT_0 {
                request_restore();
            }
        });
    }
}

/// Second launch in another process: signal the running instance to show its
/// window, then exit quietly without starting a duplicate logger.
unsafe fn signal_existing_instance() {
    if let Ok(event) = OpenEventW(EVENT_MODIFY_STATE, false, RESTORE_EVENT) {
        let _ = SetEvent(event);
        let _ = CloseHandle(event);
    }
}

unsafe fn tray_popup_menu(owner: HWND) {
    let Ok(menu) = CreatePopupMenu() else {
        return;
    };
    let _ = AppendMenuW(menu, MF_STRING, 1, w!("Open LapCare"));
    let mut ka_flags = MF_STRING;
    if KEEP_AWAKE.load(Ordering::Relaxed) {
        ka_flags |= MF_CHECKED;
    }
    let _ = AppendMenuW(menu, ka_flags, 3, w!("Keep awake (no sleep)"));
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(menu, MF_STRING, 2, w!("Quit LapCare"));
    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let _ = SetForegroundWindow(owner);
    let cmd = TrackPopupMenu(menu, TPM_RIGHTBUTTON | TPM_RETURNCMD, pt.x, pt.y, 0, owner, None);
    let _ = DestroyMenu(menu);
    let _ = PostMessageW(owner, WM_NULL, WPARAM(0), LPARAM(0));
    match cmd.0 as u32 {
        1 => request_restore(),
        3 => {
            // Runs on the tray thread: execution-state changes apply here.
            let on = !KEEP_AWAKE.load(Ordering::Relaxed);
            KEEP_AWAKE.store(on, Ordering::Relaxed);
            apply_keep_awake();
            apply_sleep_scheme(on);
            if let Some(ctx) = APP_CTX.get() {
                ctx.request_repaint();
            }
        }
        2 => {
            TRAY_QUIT.store(true, Ordering::SeqCst);
            if let Ok(hwnd) = FindWindowW(PCWSTR::null(), w!("LapCare")) {
                if !hwnd.0.is_null() {
                    let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
            if let Some(ctx) = APP_CTX.get() {
                ctx.request_repaint();
            }
            // Safety net: if the event loop is hidden and does not process the
            // close promptly, still exit cleanly a moment later.
            thread::spawn(|| {
                thread::sleep(Duration::from_millis(900));
                if TRAY_QUIT.load(Ordering::SeqCst) {
                    std::process::exit(0);
                }
            });
        }
        _ => {}
    }
}

unsafe extern "system" fn tray_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_TRAYICON {
        // The tray icon is a status indicator only: clicking it must never
        // pop the app window onto the screen. Right-click opens the menu.
        let ev = (lparam.0 as u32) & 0xffff;
        if ev == WM_RBUTTONUP || ev == WM_CONTEXTMENU {
            tray_popup_menu(hwnd);
        }
        return LRESULT(0);
    }
    if msg == WM_KEEP_AWAKE_MSG {
        apply_keep_awake();
        return LRESULT(0);
    }
    // Explorer restarted: add the icon again so it never goes missing.
    let created = TASKBAR_CREATED.load(Ordering::Relaxed);
    if created != 0 && msg == created {
        tray_add_icon(hwnd);
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// Apply the keep-awake execution state. Must run on the tray thread (it owns
/// this thread's execution state for the lifetime of the process).
unsafe fn apply_keep_awake() {
    if KEEP_AWAKE.load(Ordering::Relaxed) {
        let _ = SetThreadExecutionState(EXECUTION_STATE(
            ES_CONTINUOUS.0 | ES_SYSTEM_REQUIRED.0,
        ));
    } else {
        let _ = SetThreadExecutionState(ES_CONTINUOUS);
    }
}

/// Keep-awake also drives the battery sleep timeouts so the toggle is real
/// (execution state alone cannot re-enable a scheme timeout set to Never).
fn apply_sleep_scheme(on: bool) {
    let (standby, hibernate) = if on { (0, 0) } else { (1800, 10800) };
    for (setting, val) in [("STANDBYIDLE", standby), ("HIBERNATEIDLE", hibernate)] {
        let _ = std::process::Command::new("powercfg")
            .args([
                "-setdcvalueindex",
                "SCHEME_CURRENT",
                "SUB_SLEEP",
                setting,
                &val.to_string(),
            ])
            .creation_flags(NO_WINDOW)
            .output();
    }
    let _ = std::process::Command::new("powercfg")
        .args(["/setactive", "SCHEME_CURRENT"])
        .creation_flags(NO_WINDOW)
        .output();
}

fn set_wide(dst: &mut [u16], s: &str) {
    for (d, c) in dst.iter_mut().zip(s.encode_utf16()) {
        *d = c;
    }
}

/// Update the tray tooltip, optionally showing a warning balloon.
fn tray_modify(tip: &str, balloon: Option<(&str, &str)>) {
    let raw = TRAY_HWND.load(Ordering::Relaxed);
    if raw == 0 {
        return;
    }
    unsafe {
        let mut nid = NOTIFYICONDATAW::default();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = HWND(raw as *mut core::ffi::c_void);
        nid.uID = 1;
        nid.uFlags = NIF_TIP;
        set_wide(&mut nid.szTip, tip);
        if let Some((title, info)) = balloon {
            nid.uFlags |= NIF_INFO;
            set_wide(&mut nid.szInfoTitle, title);
            set_wide(&mut nid.szInfo, info);
            nid.dwInfoFlags = NIIF_WARNING;
        }
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn tray_tooltip_text(s: &BatterySample) -> String {
    let w = s.rate_mw as f32 / 1000.0;
    if s.charging {
        format!("LapCare - {:.0}% - charging {:.1}W", s.percent, w)
    } else if s.discharging && s.rate_mw > 0 {
        format!(
            "LapCare - {:.0}% - {:.1}W - ~{} left",
            s.percent,
            w,
            fmt_hours(s.remaining_mwh as f32 / s.rate_mw as f32)
        )
    } else if s.ac {
        format!("LapCare - {:.0}% - plugged in", s.percent)
    } else {
        format!("LapCare - {:.0}%", s.percent)
    }
}

/// Fire a tray balloon once when crossing below 20%, then again below 10%.
fn check_low_battery(s: &BatterySample, alerted: &mut Option<i32>) {
    if s.ac || s.charging || s.percent >= 22.0 {
        *alerted = None;
        return;
    }
    let thr = if s.percent < 10.0 {
        10
    } else if s.percent < 20.0 {
        20
    } else {
        return;
    };
    if *alerted != Some(thr) {
        *alerted = Some(thr);
        let left = if s.rate_mw > 0 {
            fmt_hours(s.remaining_mwh as f32 / s.rate_mw as f32)
        } else {
            "-".to_string()
        };
        tray_modify(
            &tray_tooltip_text(s),
            Some((
                "LapCare - battery low",
                &format!(
                    "Battery at {:.0}%. Plug in soon - about {} left at this rate.",
                    s.percent, left
                ),
            )),
        );
    }
}

unsafe fn tray_add_icon(hwnd: HWND) {
    TRAY_HWND.store(hwnd.0 as usize, Ordering::Relaxed);
    let hmodule = match GetModuleHandleW(PCWSTR::null()) {
        Ok(h) => h,
        Err(_) => return,
    };
    // Icon resource id 1 is embedded by build.rs from assets/lapcare.ico.
    let icon = LoadImageW(
        HINSTANCE(hmodule.0),
        PCWSTR(1 as *const u16),
        IMAGE_ICON,
        GetSystemMetrics(SM_CXSMICON),
        GetSystemMetrics(SM_CYSMICON),
        LR_DEFAULTCOLOR | LR_SHARED,
    )
    .map(|h| HICON(h.0))
    .unwrap_or_default();
    let mut nid = NOTIFYICONDATAW::default();
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = 1;
    nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    nid.uCallbackMessage = WM_TRAYICON;
    nid.hIcon = icon;
    for (dst, src) in nid
        .szTip
        .iter_mut()
        .zip("LapCare - battery logging on".encode_utf16())
    {
        *dst = src;
    }
    let _ = Shell_NotifyIconW(NIM_ADD, &nid);
    apply_keep_awake();
}

fn spawn_tray_icon() {
    thread::spawn(|| unsafe {
        let hmodule = match GetModuleHandleW(PCWSTR::null()) {
            Ok(h) => h,
            Err(_) => return,
        };
        let class_name = w!("LapCareTrayWnd");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(tray_wndproc),
            hInstance: HINSTANCE(hmodule.0),
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
        let hwnd = match CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class_name,
            w!("LapCareTray"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            HWND::default(),
            HMENU::default(),
            HINSTANCE(hmodule.0),
            None,
        ) {
            Ok(h) => h,
            Err(_) => return,
        };
        TASKBAR_CREATED.store(
            RegisterWindowMessageW(w!("TaskbarCreated")),
            Ordering::Relaxed,
        );
        tray_add_icon(hwnd);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    });
}

// ---------------------------------------------------------------- screen on time

static SCREEN_STATE: AtomicU8 = AtomicU8::new(1);

const GUID_CONSOLE_DISPLAY_STATE: GUID =
    GUID::from_values(0x6fe69556, 0x704a, 0x47a0, [0x8f, 0x24, 0xc2, 0x8d, 0x93, 0x6f, 0xda, 0x47]);

unsafe extern "system" fn screen_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_POWERBROADCAST && wparam.0 == PBT_POWERSETTINGCHANGE as usize && lparam.0 != 0 {
        let pbs = &*(lparam.0 as *const POWERBROADCAST_SETTING);
        if pbs.PowerSetting == GUID_CONSOLE_DISPLAY_STATE && pbs.DataLength >= 4 {
            let v = std::ptr::read_unaligned(pbs.Data.as_ptr() as *const u32);
            SCREEN_STATE.store(v.min(2) as u8, Ordering::Relaxed);
        }
        return LRESULT(1);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn spawn_screen_monitor() {
    thread::spawn(|| unsafe {
        let hmodule = match GetModuleHandleW(PCWSTR::null()) {
            Ok(h) => h,
            Err(_) => return,
        };
        let class_name = windows::core::w!("LapCarePowerSink");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(screen_wndproc),
            hInstance: HINSTANCE(hmodule.0),
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
        let hwnd = match CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class_name,
            class_name,
            WS_POPUP,
            0,
            0,
            0,
            0,
            HWND::default(),
            HMENU::default(),
            HINSTANCE(hmodule.0),
            None,
        ) {
            Ok(h) => h,
            Err(_) => return,
        };
        let _ = RegisterPowerSettingNotification(
            HANDLE(hwnd.0),
            &GUID_CONSOLE_DISPLAY_STATE,
            DEVICE_NOTIFY_WINDOW_HANDLE,
        );
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    });
}

struct ScreenEvents {
    path: PathBuf,
    events: Mutex<Vec<(i64, u8)>>,
}

impl ScreenEvents {
    fn load(path: PathBuf) -> Self {
        let mut v = Vec::new();
        if let Ok(c) = fs::read_to_string(&path) {
            for line in c.lines().skip(1) {
                let mut it = line.split(',');
                if let (Some(a), Some(b)) = (it.next(), it.next()) {
                    if let (Ok(ts), Ok(st)) = (a.trim().parse::<i64>(), b.trim().parse::<u8>()) {
                        v.push((ts, st));
                    }
                }
            }
        }
        ScreenEvents {
            path,
            events: Mutex::new(v),
        }
    }

    fn record(&self, ts: i64, state: u8) {
        let mut g = match self.events.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        if let Some(&(_, last)) = g.last() {
            if last == state {
                return;
            }
        }
        g.push((ts, state));
        let new = !self.path.exists();
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&self.path) {
            if new {
                let _ = writeln!(f, "ts,state");
            }
            let _ = writeln!(f, "{},{}", ts, state);
        }
    }

    fn snapshot(&self) -> Vec<(i64, u8)> {
        self.events.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

/// Screen state at `ts` from the sorted transition list (default: on).
fn screen_state_at(events: &[(i64, u8)], ts: i64) -> u8 {
    let idx = events.partition_point(|&(t, _)| t <= ts);
    if idx == 0 {
        1
    } else {
        events[idx - 1].1
    }
}

#[derive(Default)]
struct ScreenTracker {
    session_secs: AtomicU64,
    today_secs: AtomicU64,
}

fn screen_time_path() -> PathBuf {
    base_dir().join("screen-time.csv")
}

fn load_screen_days(path: &Path) -> Vec<(String, u64)> {
    let mut out = Vec::new();
    if let Ok(c) = fs::read_to_string(path) {
        for line in c.lines() {
            let mut it = line.split(',');
            if let (Some(d), Some(s)) = (it.next(), it.next()) {
                if let Ok(secs) = s.trim().parse::<u64>() {
                    if d.len() >= 8 {
                        out.push((d.to_string(), secs));
                    }
                }
            }
        }
    }
    out
}

fn save_screen_days(path: &Path, days: &[(String, u64)]) {
    let mut s = String::from("date,seconds\n");
    for (d, secs) in days {
        s.push_str(&format!("{},{}\n", d, secs));
    }
    let _ = fs::write(path, s);
}

fn screen_add_today(path: &Path, day: &str, secs: u64) {
    let mut days = load_screen_days(path);
    if let Some(e) = days.iter_mut().find(|(d, _)| d == day) {
        e.1 = secs;
    } else {
        days.push((day.to_string(), secs));
    }
    if days.len() > 120 {
        let cut = days.len() - 120;
        days.drain(0..cut);
    }
    save_screen_days(path, &days);
}

/// A new screen-on session starts when the display turns back on, or when the
/// tracker wakes from suspend (a long gap between 1-second ticks).
fn should_reset_session(prev: u8, cur: u8, gap: Duration) -> bool {
    gap > Duration::from_secs(10) || (prev == 0 && cur != 0)
}

fn spawn_screen_tracker(tracker: Arc<ScreenTracker>, path: PathBuf, events: Arc<ScreenEvents>) {
    thread::spawn(move || {
        let mut day = chrono::Local::now().format("%Y-%m-%d").to_string();
        let seed = load_screen_days(&path)
            .into_iter()
            .find(|(d, _)| *d == day)
            .map(|(_, s)| s)
            .unwrap_or(0);
        tracker.today_secs.store(seed, Ordering::Relaxed);
        events.record(
            chrono::Local::now().timestamp(),
            SCREEN_STATE.load(Ordering::Relaxed),
        );
        let mut tick: u64 = 0;
        let mut prev_st = SCREEN_STATE.load(Ordering::Relaxed);
        let mut last_tick = Instant::now();
        loop {
            thread::sleep(Duration::from_secs(1));
            let now_inst = Instant::now();
            let gap = now_inst.duration_since(last_tick);
            last_tick = now_inst;
            let st = SCREEN_STATE.load(Ordering::Relaxed);
            events.record(chrono::Local::now().timestamp(), st);
            // Session = current continuous screen-on period. It resets on the
            // off->on edge and after suspend; while the screen is off it stays
            // frozen showing the last completed session.
            if should_reset_session(prev_st, st, gap) {
                tracker.session_secs.store(0, Ordering::Relaxed);
            }
            if st != 0 {
                tracker.session_secs.fetch_add(1, Ordering::Relaxed);
                tracker.today_secs.fetch_add(1, Ordering::Relaxed);
            }
            prev_st = st;
            let now_day = chrono::Local::now().format("%Y-%m-%d").to_string();
            if now_day != day {
                day = now_day;
                tracker.today_secs.store(0, Ordering::Relaxed);
            }
            tick += 1;
            if tick % 15 == 0 {
                screen_add_today(&path, &day, tracker.today_secs.load(Ordering::Relaxed));
            }
        }
    });
}

// ---------------------------------------------------------------- Windows probes

#[derive(Clone, Copy, Default)]
struct BatterySample {
    ts: i64,
    percent: f32,
    ac: bool,
    charging: bool,
    discharging: bool,
    rate_mw: u32,
    remaining_mwh: u32,
    max_mwh: u32,
}

fn read_battery() -> Option<BatterySample> {
    unsafe {
        let mut s: SYSTEM_BATTERY_STATE = std::mem::zeroed();
        let st = CallNtPowerInformation(
            SystemBatteryState,
            None,
            0,
            Some(&mut s as *mut _ as *mut std::ffi::c_void),
            std::mem::size_of::<SYSTEM_BATTERY_STATE>() as u32,
        );
        if st.0 < 0 || !s.BatteryPresent.as_bool() {
            return None;
        }
        let max = s.MaxCapacity;
        let rem = s.RemainingCapacity;
        let percent = if max > 0 { rem as f32 * 100.0 / max as f32 } else { 0.0 };
        let now = chrono::Local::now();
        Some(BatterySample {
            ts: now.timestamp(),
            percent,
            ac: s.AcOnLine.as_bool(),
            charging: s.Charging.as_bool(),
            discharging: s.Discharging.as_bool(),
            rate_mw: (s.Rate as i32).unsigned_abs(),
            remaining_mwh: rem,
            max_mwh: max,
        })
    }
}

#[derive(Clone, Copy, Default)]
struct MemInfo {
    total: u64,
    avail: u64,
    load: u32,
}

fn read_mem() -> MemInfo {
    unsafe {
        let mut m: MEMORYSTATUSEX = std::mem::zeroed();
        m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        let _ = GlobalMemoryStatusEx(&mut m);
        MemInfo {
            total: m.ullTotalPhys,
            avail: m.ullAvailPhys,
            load: m.dwMemoryLoad,
        }
    }
}

fn disk_c() -> (u64, u64) {
    unsafe {
        let path: Vec<u16> = "C:\\".encode_utf16().chain(std::iter::once(0)).collect();
        let mut free_avail = 0u64;
        let mut total = 0u64;
        let ok = GetDiskFreeSpaceExW(PCWSTR(path.as_ptr()), Some(&mut free_avail), Some(&mut total), None);
        if ok.is_ok() {
            (free_avail, total)
        } else {
            (0, 0)
        }
    }
}

fn uptime_secs() -> u64 {
    unsafe { GetTickCount64() / 1000 }
}

fn trim_working_sets() -> (usize, usize) {
    let mut ok = 0usize;
    let mut tried = 0usize;
    unsafe {
        let mut pids = vec![0u32; 8192];
        let mut needed = 0u32;
        if EnumProcesses(pids.as_mut_ptr(), (pids.len() * 4) as u32, &mut needed).is_err() {
            return (0, 0);
        }
        let count = (needed as usize / 4).min(pids.len());
        for &pid in &pids[..count] {
            if pid == 0 {
                continue;
            }
            if let Ok(h) = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_SET_QUOTA, false, pid) {
                if !h.is_invalid() {
                    tried += 1;
                    if EmptyWorkingSet(h).is_ok() {
                        ok += 1;
                    }
                    let _ = CloseHandle(h);
                }
            }
        }
    }
    (ok, tried)
}

/// One battery-hog row: (process name, % of one core, total working set MB).
type HogRow = (String, f32, f64);

fn filetime_secs(ft: FILETIME) -> f64 {
    (((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64) as f64 / 10_000_000.0
}

/// Snapshot every process: pid -> (image name, total CPU seconds, working set MB).
fn sample_processes() -> std::collections::HashMap<u32, (String, f64, f64)> {
    let mut out = std::collections::HashMap::new();
    unsafe {
        let mut pids = vec![0u32; 8192];
        let mut needed = 0u32;
        if EnumProcesses(pids.as_mut_ptr(), (pids.len() * 4) as u32, &mut needed).is_err() {
            return out;
        }
        let count = (needed as usize / 4).min(pids.len());
        for &pid in &pids[..count] {
            if pid == 0 {
                continue;
            }
            let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                continue;
            };
            if h.is_invalid() {
                continue;
            }
            let (mut ct, mut et, mut kt, mut ut) = (
                FILETIME::default(),
                FILETIME::default(),
                FILETIME::default(),
                FILETIME::default(),
            );
            let cpu = if GetProcessTimes(h, &mut ct, &mut et, &mut kt, &mut ut).is_ok() {
                filetime_secs(kt) + filetime_secs(ut)
            } else {
                0.0
            };
            let mut buf = [0u16; 260];
            let mut sz: u32 = 260;
            let name =
                if QueryFullProcessImageNameW(h, PROCESS_NAME_FORMAT(0), PWSTR(buf.as_mut_ptr()), &mut sz).is_ok() {
                    let s = String::from_utf16_lossy(&buf[..(sz as usize).min(260)]);
                    s.rsplit('\\')
                        .next()
                        .unwrap_or(&s)
                        .trim_end_matches(".exe")
                        .to_string()
                } else {
                    format!("pid {}", pid)
                };
            let mut counters: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
            counters.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
            let ws_mb = if GetProcessMemoryInfo(h, &mut counters, counters.cb).is_ok() {
                counters.WorkingSetSize as f64 / 1_048_576.0
            } else {
                0.0
            };
            let _ = CloseHandle(h);
            out.insert(pid, (name, cpu, ws_mb));
        }
    }
    out
}

/// One-shot scan on a worker thread: two snapshots 5 s apart, grouped by name.
fn spawn_hog_scan(tx: std::sync::mpsc::Sender<Vec<HogRow>>) {
    thread::spawn(move || {
        let first = sample_processes();
        let t0 = Instant::now();
        thread::sleep(Duration::from_secs(5));
        let second = sample_processes();
        let elapsed = t0.elapsed().as_secs_f32().max(0.1);
        let mut map: std::collections::HashMap<String, (f32, f64)> =
            std::collections::HashMap::new();
        for (pid, (name, cpu1, _)) in &first {
            if let Some((_, cpu2, ws2)) = second.get(pid) {
                let delta = (cpu2 - cpu1).max(0.0) as f32;
                let e = map.entry(name.clone()).or_default();
                e.0 += delta / elapsed * 100.0;
                e.1 += ws2;
            }
        }
        let mut rows: Vec<HogRow> = map.into_iter().map(|(n, (p, w))| (n, p, w)).collect();
        rows.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        rows.truncate(10);
        let _ = tx.send(rows);
    });
}

fn recycle_info() -> (u64, u64) {
    unsafe {
        let mut info: SHQUERYRBINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<SHQUERYRBINFO>() as u32;
        if SHQueryRecycleBinW(PCWSTR::null(), &mut info).is_ok() {
            (info.i64Size.max(0) as u64, info.i64NumItems.max(0) as u64)
        } else {
            (0, 0)
        }
    }
}

fn empty_recycle_bin() -> bool {
    unsafe {
        SHEmptyRecycleBinW(
            HWND(std::ptr::null_mut()),
            PCWSTR::null(),
            SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND,
        )
        .is_ok()
    }
}

fn cpu_name() -> String {
    let out = std::process::Command::new("reg")
        .args([
            "query",
            r"HKLM\HARDWARE\DESCRIPTION\System\CentralProcessor\0",
            "/v",
            "ProcessorNameString",
        ])
        .creation_flags(NO_WINDOW)
        .output();
    if let Ok(o) = out {
        let s = String::from_utf8_lossy(&o.stdout);
        for line in s.lines() {
            if let Some(idx) = line.find("REG_SZ") {
                let name = line[idx + 6..].trim();
                if !name.is_empty() {
                    return name.to_string();
                }
            }
        }
    }
    std::env::var("PROCESSOR_IDENTIFIER").unwrap_or_else(|_| "Unknown CPU".into())
}

fn open_folder(p: &Path) {
    let _ = fs::create_dir_all(p);
    let _ = std::process::Command::new("explorer").arg(p).spawn();
}

fn autostart_enabled() -> bool {
    std::process::Command::new("reg")
        .args([
            "query",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
            "/v",
            "LapCare",
        ])
        .creation_flags(NO_WINDOW)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn set_autostart(on: bool) {
    if on {
        if let Ok(exe) = std::env::current_exe() {
            // Start minimized on login so LapCare is always logging without
            // stealing focus or rendering the UI.
            let val = format!("\"{}\" --minimized", exe.display());
            let _ = std::process::Command::new("reg")
                .args([
                    "add",
                    r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
                    "/v",
                    "LapCare",
                    "/t",
                    "REG_SZ",
                    "/d",
                    &val,
                    "/f",
                ])
                .creation_flags(NO_WINDOW)
                .output();
        }
    } else {
        let _ = std::process::Command::new("reg")
            .args([
                "delete",
                r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
                "/v",
                "LapCare",
                "/f",
            ])
            .creation_flags(NO_WINDOW)
            .output();
    }
}

// ---------------------------------------------------------------- cleaner

#[derive(Clone)]
enum CatKind {
    Dir(PathBuf),
    Thumb(PathBuf),
    Recycle,
}

#[derive(Clone)]
struct Category {
    name: String,
    desc: String,
    kind: CatKind,
    size: u64,
    files: u64,
    selected: bool,
    requires_admin: bool,
}

impl Category {
    fn dir(name: &str, desc: &str, path: PathBuf, requires_admin: bool, selected: bool) -> Self {
        Category {
            name: name.into(),
            desc: desc.into(),
            kind: CatKind::Dir(path),
            size: 0,
            files: 0,
            selected,
            requires_admin,
        }
    }
    fn thumb(name: &str, desc: &str, dir: PathBuf) -> Self {
        Category {
            name: name.into(),
            desc: desc.into(),
            kind: CatKind::Thumb(dir),
            size: 0,
            files: 0,
            selected: false,
            requires_admin: false,
        }
    }
    fn recycle(name: &str, desc: &str) -> Self {
        Category {
            name: name.into(),
            desc: desc.into(),
            kind: CatKind::Recycle,
            size: 0,
            files: 0,
            selected: false,
            requires_admin: false,
        }
    }
}

fn default_categories() -> Vec<Category> {
    let local = local_dir();
    let temp = std::env::var_os("TEMP")
        .map(PathBuf::from)
        .unwrap_or_else(|| local.join("Temp"));
    vec![
        Category::dir(
            "User Temp",
            "App temp files & installer leftovers",
            temp,
            false,
            true,
        ),
        Category::dir(
            "Windows Temp",
            "System temp files",
            PathBuf::from(r"C:\Windows\Temp"),
            false,
            true,
        ),
        Category::dir(
            "Crash Dumps",
            "Application crash dumps",
            local.join("CrashDumps"),
            false,
            true,
        ),
        Category::thumb(
            "Thumbnail Cache",
            "Explorer thumbnails & icons (rebuilds itself)",
            local.join(r"Microsoft\Windows\Explorer"),
        ),
        Category::dir(
            "DirectX Shader Cache",
            "GPU shader cache (rebuilds itself)",
            local.join("D3DSCache"),
            false,
            true,
        ),
        Category::dir(
            "Windows Update Cache",
            "Downloaded update installers",
            PathBuf::from(r"C:\Windows\SoftwareDistribution\Download"),
            true,
            false,
        ),
        Category::recycle("Recycle Bin", "Deleted files still sitting in Recycle Bin"),
    ]
}

fn walk_size(path: &Path) -> (u64, u64) {
    let mut bytes = 0u64;
    let mut files = 0u64;
    if let Ok(rd) = fs::read_dir(path) {
        for e in rd.flatten() {
            let ft = match e.file_type() {
                Ok(t) => t,
                Err(_) => continue,
            };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                let (b, f) = walk_size(&e.path());
                bytes += b;
                files += f;
            } else if ft.is_file() {
                if let Ok(md) = e.metadata() {
                    bytes += md.len();
                    files += 1;
                }
            }
        }
    }
    (bytes, files)
}

fn thumb_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_lowercase();
            if name.starts_with("thumbcache_") || name.starts_with("iconcache_") {
                out.push(e.path());
            }
        }
    }
    out
}

fn cat_size(c: &Category) -> (u64, u64) {
    match &c.kind {
        CatKind::Dir(p) => walk_size(p),
        CatKind::Thumb(d) => {
            let mut sz = 0u64;
            let mut n = 0u64;
            for f in thumb_files(d) {
                if let Ok(m) = fs::metadata(&f) {
                    sz += m.len();
                    n += 1;
                }
            }
            (sz, n)
        }
        CatKind::Recycle => recycle_info(),
    }
}

fn clean_walk(path: &Path, freed: &mut u64, deleted: &mut u64, failed: &mut u64) {
    let rd = match fs::read_dir(path) {
        Ok(r) => r,
        Err(_) => {
            *failed += 1;
            return;
        }
    };
    for e in rd.flatten() {
        let p = e.path();
        let ft = match e.file_type() {
            Ok(t) => t,
            Err(_) => {
                *failed += 1;
                continue;
            }
        };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            clean_walk(&p, freed, deleted, failed);
            let _ = fs::remove_dir(&p);
        } else if ft.is_file() {
            let len = e.metadata().map(|m| m.len()).unwrap_or(0);
            match fs::remove_file(&p) {
                Ok(_) => {
                    *freed += len;
                    *deleted += 1;
                }
                Err(_) => *failed += 1,
            }
        }
    }
}

fn clean_cat(c: &Category) -> (u64, u64, u64, Option<String>) {
    match &c.kind {
        CatKind::Dir(p) => {
            let mut freed = 0u64;
            let mut deleted = 0u64;
            let mut failed = 0u64;
            if p.exists() {
                clean_walk(p, &mut freed, &mut deleted, &mut failed);
            }
            (freed, deleted, failed, None)
        }
        CatKind::Thumb(d) => {
            let mut freed = 0u64;
            let mut deleted = 0u64;
            let mut failed = 0u64;
            for f in thumb_files(d) {
                let len = fs::metadata(&f).map(|m| m.len()).unwrap_or(0);
                if fs::remove_file(&f).is_ok() {
                    freed += len;
                    deleted += 1;
                } else {
                    failed += 1;
                }
            }
            (freed, deleted, failed, None)
        }
        CatKind::Recycle => {
            let (sz, n) = recycle_info();
            if empty_recycle_bin() {
                (sz, n, 0, None)
            } else {
                (0, 0, 1, Some("Recycle Bin could not be emptied".to_string()))
            }
        }
    }
}

#[derive(Default, Clone)]
struct CleanResult {
    freed: u64,
    deleted: u64,
    failed: u64,
    per: Vec<(String, u64, u64, u64)>,
    notes: Vec<String>,
}

// ---------------------------------------------------------------- battery log

fn append_csv(path: &Path, s: &BatterySample) {
    let new = !path.exists();
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        if new {
            let _ = writeln!(
                f,
                "ts,time,percent,ac,charging,discharging,rate_mw,remaining_mwh,max_mwh"
            );
        }
        let _ = writeln!(
            f,
            "{},{},{:.2},{},{},{},{},{},{}",
            s.ts,
            fmt_ts_secs(s.ts),
            s.percent,
            s.ac as u8,
            s.charging as u8,
            s.discharging as u8,
            s.rate_mw,
            s.remaining_mwh,
            s.max_mwh
        );
    }
}

fn load_csv(path: &Path) -> Vec<BatterySample> {
    let mut out = Vec::new();
    let content = match fs::read_to_string(path) {
        Ok(c) => c,
        Err(_) => return out,
    };
    for line in content.lines().skip(1) {
        let p: Vec<&str> = line.split(',').collect();
        if p.len() < 9 {
            continue;
        }
        let (Ok(ts), Ok(percent), Ok(rate), Ok(rem), Ok(max)) = (
            p[0].parse::<i64>(),
            p[2].parse::<f32>(),
            p[6].parse::<u32>(),
            p[7].parse::<u32>(),
            p[8].parse::<u32>(),
        ) else {
            continue;
        };
        out.push(BatterySample {
            ts,
            percent,
            ac: p[3] == "1",
            charging: p[4] == "1",
            discharging: p[5] == "1",
            rate_mw: rate,
            remaining_mwh: rem,
            max_mwh: max,
        });
    }
    out
}

/// Foreground window's process image name (exe file name only, no titles).
fn foreground_app_name() -> String {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return String::new();
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return String::new();
        }
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        if h.is_invalid() {
            return String::new();
        }
        let mut buf = [0u16; 260];
        let mut sz: u32 = 260;
        let name = if QueryFullProcessImageNameW(
            h,
            PROCESS_NAME_FORMAT(0),
            PWSTR(buf.as_mut_ptr()),
            &mut sz,
        )
        .is_ok()
        {
            let s = String::from_utf16_lossy(&buf[..(sz as usize).min(260)]);
            s.rsplit('\\')
                .next()
                .unwrap_or(&s)
                .trim_end_matches(".exe")
                .to_string()
        } else {
            String::new()
        };
        let _ = CloseHandle(h);
        name
    }
}

type UsageMap = std::collections::HashMap<(String, String), u64>;

fn load_usage(path: &Path) -> UsageMap {
    let mut m = UsageMap::new();
    if let Ok(text) = fs::read_to_string(path) {
        for line in text.lines().skip(1) {
            let mut it = line.splitn(3, ',');
            if let (Some(d), Some(a), Some(s)) = (it.next(), it.next(), it.next()) {
                if let Ok(secs) = s.trim().parse::<u64>() {
                    m.insert((d.trim().to_string(), a.trim().to_string()), secs);
                }
            }
        }
    }
    m
}

fn save_usage(path: &Path, m: &UsageMap) {
    let mut rows: Vec<(&String, &String, &u64)> =
        m.iter().map(|(k, v)| (&k.0, &k.1, v)).collect();
    rows.sort();
    let mut s = String::from("date,app,seconds\n");
    for (d, a, v) in rows {
        s.push_str(&format!("{},{},{}\n", d, a, v));
    }
    let _ = fs::write(path, s);
}

/// Foreground-app seconds aggregated over the last `days` days, most-used first.
fn aggregate_usage(path: &Path, days: i64) -> Vec<(String, u64)> {
    let cutoff = (chrono::Local::now().date_naive() - chrono::TimeDelta::days(days - 1))
        .format("%Y-%m-%d")
        .to_string();
    let mut agg: std::collections::HashMap<String, u64> = std::collections::HashMap::new();
    for ((d, a), secs) in load_usage(path) {
        if d >= cutoff {
            *agg.entry(a).or_default() += secs;
        }
    }
    let mut v: Vec<(String, u64)> = agg.into_iter().collect();
    v.sort_by(|x, y| y.1.cmp(&x.1));
    v
}

fn spawn_logger(
    log: Arc<Mutex<Vec<BatterySample>>>,
    charging: Arc<Mutex<Vec<ChargingSession>>>,
    logging: Arc<AtomicBool>,
    version: Arc<AtomicU64>,
    path: PathBuf,
) {
    thread::spawn(move || {
        let mut alerted: Option<i32> = None;
        let usage_path = path.parent().map(|d| d.join("app-usage.csv"));
        let mut usage: UsageMap = usage_path
            .as_ref()
            .map(|p| load_usage(p))
            .unwrap_or_default();
        loop {
        if logging.load(Ordering::Relaxed) {
            if let Some(s) = read_battery() {
                append_csv(&path, &s);
                if let Ok(mut v) = log.lock() {
                    v.push(s);
                    if v.len() > 40_000 {
                        let n = v.len() - 40_000;
                        v.drain(0..n);
                    }
                }
                if let Ok(mut cs) = charging.lock() {
                    push_charging_sample(&mut cs, s);
                }
                // Live tray tooltip + one-shot low-battery balloon.
                check_low_battery(&s, &mut alerted);
                if alerted.is_none() {
                    tray_modify(&tray_tooltip_text(&s), None);
                }
                // Foreground app sampling for the usage history (screen on only,
                // exe name only - never window titles).
                if SCREEN_STATE.load(Ordering::Relaxed) != 0 {
                    if let Some(up) = &usage_path {
                        let app = foreground_app_name();
                        if !app.is_empty() && app != "LogonUI" {
                            let day = chrono::Local::now().format("%Y-%m-%d").to_string();
                            *usage.entry((day, app)).or_default() += 300;
                            save_usage(up, &usage);
                        }
                    }
                }
                version.fetch_add(1, Ordering::Relaxed);
            }
        }
        thread::sleep(Duration::from_secs(300)); // 5 minutes between samples
        }
    });
}

// ---------------------------------------------------------------- sessions

#[derive(Clone, Default)]
struct DischargeSession {
    start_ts: i64,
    end_ts: i64,
    start_pct: f32,
    end_pct: f32,
    active: bool,
    avg_w: f32,
    max_mwh: u32,
    samples: usize,
    screen_on: u64,
    /// Awake seconds covered by samples (gaps between consecutive samples,
    /// ignoring suspend/sleep gaps). Falls back to wall duration if zero.
    awake_secs: u64,
    last_remaining_mwh: u32,
}

impl DischargeSession {
    fn duration(&self) -> u64 {
        if self.awake_secs > 0 {
            self.awake_secs
        } else {
            (self.end_ts - self.start_ts).max(0) as u64
        }
    }
    fn full_runtime_h(&self) -> f32 {
        if self.avg_w > 0.0 {
            (self.max_mwh as f32 / 1000.0) / self.avg_w
        } else {
            0.0
        }
    }
    fn remaining_h(&self) -> f32 {
        if self.avg_w > 0.0 {
            (self.last_remaining_mwh as f32 / 1000.0) / self.avg_w
        } else {
            0.0
        }
    }
}

/// Largest gap between consecutive samples that still counts as one awake
/// period. Bigger gaps mean the system was suspended/asleep in between.
const MAX_SAMPLE_GAP_SECS: i64 = 900;

/// Today's totals from already-logged samples: (Wh used, charging seconds,
/// avg discharging W, lowest % seen today).
fn compute_daily(
    samples: &[BatterySample],
    charging: &[ChargingSession],
    now_ts: i64,
) -> (f32, u64, f32, f32) {
    use chrono::TimeZone;
    let day_start = chrono::Local::now()
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .and_then(|dt| chrono::Local.from_local_datetime(&dt).single())
        .map(|d| d.timestamp())
        .unwrap_or(now_ts);
    let mut wh = 0f32;
    let mut lowest = f32::MAX;
    for r in samples.iter().filter(|s| s.ts >= day_start) {
        lowest = lowest.min(r.percent);
    }
    for w in samples.windows(2) {
        let (a, b) = (w[0], w[1]);
        if b.ts < day_start {
            continue;
        }
        let dt = (b.ts - a.ts).max(0);
        if dt > MAX_SAMPLE_GAP_SECS {
            continue;
        }
        if a.discharging && !a.ac {
            let wavg = (a.rate_mw as f32 + b.rate_mw as f32) / 2.0 / 1000.0;
            wh += wavg * dt as f32 / 3600.0;
        }
    }
    let rates: Vec<f32> = samples
        .iter()
        .filter(|s| s.ts >= day_start && s.discharging && s.rate_mw > 0)
        .map(|s| s.rate_mw as f32 / 1000.0)
        .collect();
    let avg_w = if rates.is_empty() {
        0.0
    } else {
        rates.iter().sum::<f32>() / rates.len() as f32
    };
    let mut chg: u64 = 0;
    for c in charging {
        let end = if c.active { now_ts } else { c.end_ts };
        let lo = c.start_ts.max(day_start);
        let hi = end.min(now_ts);
        if hi > lo {
            chg += (hi - lo) as u64;
        }
    }
    let lowest = if lowest == f32::MAX { 0.0 } else { lowest };
    (wh, chg, avg_w, lowest)
}

fn compute_sessions(samples: &[BatterySample], events: &[(i64, u8)]) -> Vec<DischargeSession> {
    let mut runs: Vec<Vec<&BatterySample>> = Vec::new();
    let mut cur: Vec<&BatterySample> = Vec::new();
    for s in samples {
        if s.discharging && !s.ac {
            // Suspend/sleep gap: end this run and start a fresh one, instead
            // of merging yesterday's discharge with today's.
            if let Some(last) = cur.last() {
                if s.ts - last.ts > MAX_SAMPLE_GAP_SECS {
                    runs.push(std::mem::take(&mut cur));
                }
            }
            cur.push(s);
        } else if !cur.is_empty() {
            runs.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        runs.push(cur);
    }

    let last_ts = samples.last().map(|s| s.ts).unwrap_or(0);
    let last_discharging = samples.last().map(|s| s.discharging).unwrap_or(false);

    runs.into_iter()
        .map(|run| {
            let start = run[0];
            let end = *run.last().unwrap();
            let rates: Vec<f32> = run.iter().filter(|s| s.rate_mw > 0).map(|s| s.rate_mw as f32).collect();
            let avg = if rates.is_empty() {
                0.0
            } else {
                rates.iter().sum::<f32>() / rates.len() as f32
            };
            // Awake time and screen-on time come from the samples themselves,
            // capped per gap: wall-clock spans across suspend would otherwise
            // inflate both (screen events can stay stale across standby).
            let mut awake_secs: u64 = 0;
            let mut screen_on: u64 = 0;
            for w in run.windows(2) {
                let dt = (w[1].ts - w[0].ts).max(0);
                if dt <= MAX_SAMPLE_GAP_SECS {
                    awake_secs += dt as u64;
                    if screen_state_at(events, w[0].ts) != 0 {
                        screen_on += dt as u64;
                    }
                }
            }
            DischargeSession {
                start_ts: start.ts,
                end_ts: end.ts,
                start_pct: start.percent,
                end_pct: end.percent,
                active: last_discharging && end.ts == last_ts,
                avg_w: avg / 1000.0,
                max_mwh: run.iter().map(|s| s.max_mwh).max().unwrap_or(0),
                samples: run.len(),
                screen_on,
                awake_secs,
                last_remaining_mwh: end.remaining_mwh,
            }
        })
        .collect()
}

#[derive(Clone, Copy, Default)]
struct ChargingSession {
    start_ts: i64,
    end_ts: i64,
    start_pct: f32,
    end_pct: f32,
    active: bool,
}

impl ChargingSession {
    fn duration(&self) -> u64 {
        (self.end_ts - self.start_ts).max(0) as u64
    }
}

/// Feed one battery sample into the charging history: opens a session when
/// charging starts, extends it while charging, closes it when charging stops.
fn push_charging_sample(out: &mut Vec<ChargingSession>, s: BatterySample) {
    // Suspend gap while charging: close the old session instead of spanning it.
    if let Some(last) = out.last_mut() {
        if last.active && s.ts - last.end_ts > MAX_SAMPLE_GAP_SECS {
            last.active = false;
        }
    }
    if s.charging {
        match out.last_mut() {
            Some(last) if last.active => {
                last.end_ts = s.ts;
                last.end_pct = s.percent;
            }
            _ => out.push(ChargingSession {
                start_ts: s.ts,
                end_ts: s.ts,
                start_pct: s.percent,
                end_pct: s.percent,
                active: true,
            }),
        }
    } else if let Some(last) = out.last_mut() {
        if last.active {
            last.active = false;
        }
    }
}

fn compute_charging_sessions(samples: &[BatterySample]) -> Vec<ChargingSession> {
    let mut out = Vec::new();
    for &s in samples {
        push_charging_sample(&mut out, s);
    }
    out
}

// ---------------------------------------------------------------- app

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tab {
    Dashboard,
    Cleaner,
    Memory,
    Battery,
}

struct App {
    tab: Tab,
    logo: Option<egui::TextureHandle>,
    cpu_name: String,
    autostart: bool,
    battery_live: Option<BatterySample>,
    log: Arc<Mutex<Vec<BatterySample>>>,
    charging: Arc<Mutex<Vec<ChargingSession>>>,
    logging: Arc<AtomicBool>,
    log_version: Arc<AtomicU64>,
    log_dir: PathBuf,
    log_path: PathBuf,
    screen: Arc<ScreenTracker>,
    screen_events: Arc<ScreenEvents>,
    sessions_cache: Vec<DischargeSession>,
    screen_days_cache: Vec<(String, u64)>,
    cache_ver: u64,
    last_days_load: Instant,
    last_ws_trim: Instant,
    mem: MemInfo,
    trim_msg: Option<String>,
    cats: Vec<Category>,
    scan_rx: Option<Receiver<Vec<Category>>>,
    clean_rx: Option<Receiver<CleanResult>>,
    scanning: bool,
    cleaning: bool,
    confirm_open: bool,
    last_clean: Option<CleanResult>,
    show_all_samples: bool,
    toast: Option<(String, Instant)>,
    start_minimized: bool,
    hidden_to_tray: bool,
    pending_trim: Option<Instant>,
    daily_wh_used: f32,
    daily_charging_secs: u64,
    daily_avg_w: f32,
    daily_lowest_pct: f32,
    hog_rx: Option<Receiver<Vec<HogRow>>>,
    hogs: Option<Vec<HogRow>>,
    hog_scanning: bool,
    usage_cache: Vec<(String, u64)>,
}

// ------------------------------------------------------------ theme + widgets

fn bold_family() -> egui::FontFamily {
    egui::FontFamily::Name(std::sync::Arc::from("Bold"))
}

fn bold_rt(text: impl Into<String>) -> egui::RichText {
    egui::RichText::new(text).family(bold_family()).color(TEXT)
}

fn card_title(text: impl Into<String>) -> egui::RichText {
    egui::RichText::new(text).family(bold_family()).size(16.0).color(TEXT)
}

fn title_rt(text: impl Into<String>) -> egui::RichText {
    egui::RichText::new(text).family(bold_family()).size(28.0).color(TEXT)
}

fn tiny_label(text: impl Into<String>) -> egui::RichText {
    egui::RichText::new(text).family(bold_family()).size(10.0).color(MUTED)
}

fn muted_rt(text: impl Into<String>) -> egui::RichText {
    egui::RichText::new(text).size(12.5).color(MUTED)
}

fn apply_theme(ctx: &egui::Context) {
    let mut v = egui::Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = CARD;
    v.extreme_bg_color = egui::Color32::from_rgb(10, 10, 12);
    v.faint_bg_color = CARD;
    v.override_text_color = Some(TEXT);
    v.hyperlink_color = ACCENT;
    v.window_stroke = egui::Stroke::new(1.0, STROKE);
    v.window_corner_radius = egui::CornerRadius::same(12);
    v.menu_corner_radius = egui::CornerRadius::same(10);
    v.popup_shadow = egui::epaint::Shadow {
        offset: [0, 6],
        blur: 18,
        spread: 0,
        color: egui::Color32::from_black_alpha(140),
    };
    v.window_shadow = egui::epaint::Shadow {
        offset: [0, 10],
        blur: 30,
        spread: 0,
        color: egui::Color32::from_black_alpha(170),
    };
    v.selection.bg_fill = egui::Color32::from_rgba_unmultiplied(92, 226, 142, 42);
    v.selection.stroke = egui::Stroke::new(1.0, ACCENT);
    v.widgets.noninteractive.bg_fill = CARD;
    v.widgets.noninteractive.weak_bg_fill = CARD;
    v.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, STROKE);
    v.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0, TEXT);
    v.widgets.inactive.bg_fill = TILE;
    v.widgets.inactive.weak_bg_fill = TILE;
    v.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, STROKE);
    v.widgets.inactive.fg_stroke = egui::Stroke::new(1.0, TEXT);
    v.widgets.inactive.corner_radius = egui::CornerRadius::same(8);
    v.widgets.hovered.bg_fill = egui::Color32::from_rgb(35, 35, 41);
    v.widgets.hovered.weak_bg_fill = egui::Color32::from_rgb(35, 35, 41);
    v.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, egui::Color32::from_rgb(70, 70, 82));
    v.widgets.hovered.fg_stroke = egui::Stroke::new(1.5, egui::Color32::WHITE);
    v.widgets.hovered.corner_radius = egui::CornerRadius::same(8);
    v.widgets.active.bg_fill = egui::Color32::from_rgb(44, 44, 52);
    v.widgets.active.weak_bg_fill = egui::Color32::from_rgb(44, 44, 52);
    v.widgets.active.bg_stroke = egui::Stroke::new(1.0, ACCENT);
    v.widgets.active.fg_stroke = egui::Stroke::new(1.5, egui::Color32::WHITE);
    v.widgets.active.corner_radius = egui::CornerRadius::same(8);
    v.widgets.open.bg_fill = TILE;
    v.widgets.open.weak_bg_fill = TILE;
    v.widgets.open.bg_stroke = egui::Stroke::new(1.0, STROKE);
    v.widgets.open.fg_stroke = egui::Stroke::new(1.0, TEXT);
    ctx.set_visuals(v);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    style.spacing.button_padding = egui::vec2(12.0, 6.0);
    style.spacing.interact_size = egui::vec2(38.0, 24.0);
    style.spacing.scroll.bar_width = 6.0;
    style.spacing.scroll.floating = true;
    ctx.set_style(style);
}

fn card(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(CARD)
        .corner_radius(egui::CornerRadius::same(14))
        .inner_margin(egui::Margin::same(16))
        .stroke(egui::Stroke::new(1.0, STROKE))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical(|ui| add(ui));
        });
}

/// Card placed in a fixed-width column inside a horizontal_top row.
fn column(ui: &mut egui::Ui, w: f32, min_h: f32, add: impl FnOnce(&mut egui::Ui)) {
    ui.allocate_ui_with_layout(
        egui::vec2(w, min_h),
        egui::Layout::top_down(egui::Align::Min),
        |ui| {
            ui.set_width(w);
            ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
            egui::Frame::new()
                .fill(CARD)
                .corner_radius(egui::CornerRadius::same(14))
                .inner_margin(egui::Margin::same(16))
                .stroke(egui::Stroke::new(1.0, STROKE))
                .show(ui, |ui| {
                    ui.set_width((w - 32.0).max(40.0));
                    if min_h > 0.0 {
                        ui.set_min_height((min_h - 32.0).max(0.0));
                    }
                    ui.vertical(|ui| add(ui));
                });
        },
    );
}

fn stat_tile(
    ui: &mut egui::Ui,
    w: f32,
    label: &str,
    value: &str,
    sub: &str,
    color: egui::Color32,
) {
    egui::Frame::new()
        .fill(TILE)
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(egui::Margin::same(12))
        .show(ui, |ui| {
            ui.set_width((w - 24.0).max(20.0));
            ui.set_min_height(68.0);
            ui.vertical(|ui| {
                ui.label(tiny_label(label));
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(value)
                        .family(bold_family())
                        .size(23.0)
                        .color(color),
                );
                if !sub.is_empty() {
                    ui.add_space(2.0);
                    ui.label(egui::RichText::new(sub).size(11.0).color(MUTED));
                }
            });
        });
}

fn bar(ui: &mut egui::Ui, w: f32, frac: f32, color: egui::Color32, h: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w.max(12.0), h), egui::Sense::hover());
    let p = ui.painter_at(rect);
    let rad = egui::CornerRadius::same((h / 2.0).round().clamp(1.0, 255.0) as u8);
    p.rect_filled(rect, rad, egui::Color32::from_rgb(38, 38, 44));
    let f = frac.clamp(0.0, 1.0);
    if f > 0.0 {
        let w2 = (rect.width() * f).max(h).min(rect.width());
        p.rect_filled(
            egui::Rect::from_min_size(rect.min, egui::vec2(w2, h)),
            rad,
            color,
        );
    }
}

fn usage_row(
    ui: &mut egui::Ui,
    width: f32,
    dot: egui::Color32,
    label: &str,
    frac: f32,
    value: &str,
    color: egui::Color32,
) {
    ui.allocate_ui_with_layout(
        egui::vec2(width, 24.0),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.x = 8.0;
            let (r, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
            ui.painter().rect_filled(r, 2.0, dot);
            let label_w = 112.0;
            ui.add_sized(
                [label_w, 20.0],
                egui::Label::new(egui::RichText::new(label).size(13.0).color(TEXT)).truncate(),
            );
            let val_w = 116.0;
            let bar_w = (width - 8.0 - label_w - val_w - 24.0).max(36.0);
            let (brect, _) = ui.allocate_exact_size(egui::vec2(bar_w, 6.0), egui::Sense::hover());
            let p = ui.painter();
            p.rect_filled(brect, 3.0, egui::Color32::from_rgb(38, 38, 44));
            let f = frac.clamp(0.0, 1.0);
            if f > 0.0 {
                let w2 = (brect.width() * f).max(6.0).min(brect.width());
                p.rect_filled(
                    egui::Rect::from_min_size(brect.min, egui::vec2(w2, 6.0)),
                    3.0,
                    color,
                );
            }
            ui.allocate_ui_with_layout(
                egui::vec2(val_w, 20.0),
                egui::Layout::right_to_left(egui::Align::Center),
                |ui| {
                    ui.label(
                        egui::RichText::new(value)
                            .family(bold_family())
                            .size(12.0)
                            .color(TEXT),
                    );
                },
            );
        },
    );
}

fn pill_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(egui::RichText::new(text).size(13.0).color(TEXT))
            .fill(TILE)
            .stroke(egui::Stroke::new(1.0, STROKE))
            .corner_radius(16.0),
    )
}

fn accent_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(
            egui::RichText::new(text)
                .family(bold_family())
                .size(13.0)
                .color(egui::Color32::from_rgb(6, 22, 12)),
        )
        .fill(ACCENT)
        .stroke(egui::Stroke::NONE)
        .corner_radius(16.0),
    )
}

fn page_header(
    ui: &mut egui::Ui,
    title: &str,
    subtitle: &str,
    actions: impl FnOnce(&mut egui::Ui),
) {
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.label(title_rt(title));
            if !subtitle.is_empty() {
                ui.label(muted_rt(subtitle));
            }
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), actions);
    });
    ui.add_space(14.0);
}

#[derive(Clone, Copy)]
enum NavIcon {
    Home,
    Disk,
    Chip,
    Battery,
}

fn paint_nav_icon(p: &egui::Painter, r: egui::Rect, icon: NavIcon, color: egui::Color32) {
    let s = egui::Stroke::new(1.5, color);
    match icon {
        NavIcon::Home => {
            let pts = vec![
                egui::pos2(r.left(), r.top() + r.height() * 0.42),
                egui::pos2(r.center().x, r.top()),
                egui::pos2(r.right(), r.top() + r.height() * 0.42),
            ];
            p.add(egui::Shape::line(pts, s));
            p.rect_stroke(
                egui::Rect::from_min_max(
                    egui::pos2(r.left() + 2.5, r.top() + r.height() * 0.42),
                    egui::pos2(r.right() - 2.5, r.bottom()),
                ),
                2.0,
                s,
                egui::StrokeKind::Inside,
            );
        }
        NavIcon::Disk => {
            p.rect_stroke(
                egui::Rect::from_min_max(
                    egui::pos2(r.left(), r.top() + 2.0),
                    egui::pos2(r.right(), r.bottom() - 2.0),
                ),
                3.0,
                s,
                egui::StrokeKind::Inside,
            );
            p.line_segment(
                [
                    egui::pos2(r.left() + 3.0, r.center().y - 1.0),
                    egui::pos2(r.right() - 3.0, r.center().y - 1.0),
                ],
                s,
            );
            p.circle_filled(egui::pos2(r.right() - 4.0, r.center().y + 3.0), 1.4, color);
        }
        NavIcon::Chip => {
            let inner = egui::Rect::from_center_size(r.center(), egui::vec2(9.0, 9.0));
            p.rect_stroke(inner, 2.0, s, egui::StrokeKind::Inside);
            p.rect_filled(
                egui::Rect::from_center_size(r.center(), egui::vec2(3.0, 3.0)),
                1.0,
                color,
            );
            for off in [-3.5f32, 3.5] {
                p.line_segment(
                    [
                        egui::pos2(r.center().x + off, r.top()),
                        egui::pos2(r.center().x + off, inner.top()),
                    ],
                    s,
                );
                p.line_segment(
                    [
                        egui::pos2(r.center().x + off, inner.bottom()),
                        egui::pos2(r.center().x + off, r.bottom()),
                    ],
                    s,
                );
                p.line_segment(
                    [
                        egui::pos2(r.left(), r.center().y + off),
                        egui::pos2(inner.left(), r.center().y + off),
                    ],
                    s,
                );
                p.line_segment(
                    [
                        egui::pos2(inner.right(), r.center().y + off),
                        egui::pos2(r.right(), r.center().y + off),
                    ],
                    s,
                );
            }
        }
        NavIcon::Battery => {
            let body = egui::Rect::from_min_max(
                egui::pos2(r.left(), r.top() + 3.0),
                egui::pos2(r.right() - 2.5, r.bottom() - 3.0),
            );
            p.rect_stroke(body, 2.5, s, egui::StrokeKind::Inside);
            p.rect_filled(
                egui::Rect::from_min_size(
                    egui::pos2(r.right() - 2.5, r.center().y - 3.0),
                    egui::vec2(2.5, 6.0),
                ),
                1.0,
                color,
            );
            p.rect_filled(
                egui::Rect::from_min_max(
                    egui::pos2(body.left() + 2.0, body.top() + 2.0),
                    egui::pos2(
                        body.left() + body.width() * 0.52,
                        body.bottom() - 2.0,
                    ),
                ),
                1.0,
                color,
            );
        }
    }
}

fn nav_item(ui: &mut egui::Ui, selected: bool, icon: NavIcon, label: &str) -> bool {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 36.0), egui::Sense::click());
    let p = ui.painter_at(rect);
    if selected {
        p.rect_filled(
            rect,
            egui::CornerRadius::same(9),
            egui::Color32::from_rgb(30, 30, 35),
        );
        p.rect_filled(
            egui::Rect::from_min_size(rect.min + egui::vec2(0.0, 9.0), egui::vec2(3.0, 18.0)),
            2.0,
            ACCENT,
        );
    } else if resp.hovered() {
        p.rect_filled(
            rect,
            egui::CornerRadius::same(9),
            egui::Color32::from_rgb(21, 21, 25),
        );
    }
    let col = if selected { TEXT } else { egui::Color32::from_rgb(150, 150, 162) };
    let irect =
        egui::Rect::from_min_size(rect.min + egui::vec2(16.0, 10.0), egui::vec2(16.0, 16.0));
    paint_nav_icon(&p, irect, icon, if selected { ACCENT } else { col });
    p.text(
        irect.right_center() + egui::vec2(11.0, 0.0),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::new(
            14.0,
            if selected {
                bold_family()
            } else {
                egui::FontFamily::Proportional
            },
        ),
        col,
    );
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp.clicked()
}

fn nav_section(ui: &mut egui::Ui, text: &str) {
    ui.add_space(16.0);
    ui.label(
        egui::RichText::new(text)
            .family(bold_family())
            .size(10.0)
            .color(egui::Color32::from_rgb(108, 108, 120)),
    );
    ui.add_space(4.0);
}

fn mini_stat(ui: &mut egui::Ui, label: &str, value: &str, color: egui::Color32) {
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(label).size(12.5).color(MUTED));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                egui::RichText::new(value)
                    .family(bold_family())
                    .size(13.0)
                    .color(color),
            );
        });
    });
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        apply_theme(&cc.egui_ctx);
        let _ = APP_CTX.set(cc.egui_ctx.clone());
        let dir = base_dir();
        let _ = fs::create_dir_all(&dir);
        let log_path = dir.join("battery-log.csv");
        let all_samples = load_csv(&log_path);
        let charging_init = compute_charging_sessions(&all_samples);
        let log: Arc<Mutex<Vec<BatterySample>>> = Arc::new(Mutex::new(all_samples));
        let charging: Arc<Mutex<Vec<ChargingSession>>> = Arc::new(Mutex::new(charging_init));
        let logging = Arc::new(AtomicBool::new(true));
        let log_version = Arc::new(AtomicU64::new(1));
        spawn_logger(
            log.clone(),
            charging.clone(),
            logging.clone(),
            log_version.clone(),
            log_path.clone(),
        );

        // Segoe UI (system font) with a real bold face for headings and numbers.
        // Fallback: the bundled Ubuntu-Light only.
        let regular = fs::read(r"C:\Windows\Fonts\segoeui.ttf").ok();
        let bold = fs::read(r"C:\Windows\Fonts\segoeuib.ttf").ok();
        let mut fonts = egui::FontDefinitions::default();
        if let (Some(regular), Some(bold)) = (regular, bold) {
            fonts.font_data.clear();
            fonts.families.clear();
            fonts
                .font_data
                .insert("SegoeUI".to_owned(), Arc::new(egui::FontData::from_owned(regular)));
            fonts
                .font_data
                .insert("SegoeUIBold".to_owned(), Arc::new(egui::FontData::from_owned(bold)));
            let reg = "SegoeUI".to_owned();
            fonts
                .families
                .insert(egui::FontFamily::Proportional, vec![reg.clone()]);
            fonts
                .families
                .insert(egui::FontFamily::Monospace, vec![reg]);
            fonts.families.insert(
                bold_family(),
                vec!["SegoeUIBold".to_owned()],
            );
        } else if fonts.font_data.contains_key("Ubuntu-Light") {
            fonts.font_data.retain(|k, _| k == "Ubuntu-Light");
            fonts.families.clear();
            let name = "Ubuntu-Light".to_owned();
            fonts.families.insert(egui::FontFamily::Proportional, vec![name.clone()]);
            fonts.families.insert(egui::FontFamily::Monospace, vec![name.clone()]);
            fonts.families.insert(bold_family(), vec![name]);
        }
        cc.egui_ctx.set_fonts(fonts);

        let logo = logo_color_image().map(|ci| {
            cc.egui_ctx
                .load_texture("lapcare_logo", ci, egui::TextureOptions::LINEAR)
        });

        let screen = Arc::new(ScreenTracker::default());
        let screen_events = Arc::new(ScreenEvents::load(dir.join("screen-events.csv")));
        spawn_screen_monitor();
        spawn_screen_tracker(screen.clone(), screen_time_path(), screen_events.clone());

        let mut app = App {
            tab: Tab::Dashboard,
            logo,
            cpu_name: cpu_name(),
            autostart: autostart_enabled(),
            battery_live: None,
            log,
            charging,
            logging,
            log_version,
            log_dir: dir,
            log_path,
            screen,
            screen_events,
            sessions_cache: Vec::new(),
            screen_days_cache: Vec::new(),
            cache_ver: 0,
            last_days_load: Instant::now() - Duration::from_secs(60),
            last_ws_trim: Instant::now() - Duration::from_secs(60),
            mem: read_mem(),
            trim_msg: None,
            cats: default_categories(),
            scan_rx: None,
            clean_rx: None,
            scanning: false,
            cleaning: false,
            confirm_open: false,
            last_clean: None,
            show_all_samples: false,
            toast: None,
            start_minimized: std::env::args().any(|a| a == "--minimized"),
            hidden_to_tray: false,
            pending_trim: None,
            daily_wh_used: 0.0,
            daily_charging_secs: 0,
            daily_avg_w: 0.0,
            daily_lowest_pct: 0.0,
            hog_rx: None,
            hogs: None,
            hog_scanning: false,
            usage_cache: Vec::new(),
        };
        app.start_scan();
        app
    }

    fn toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    fn start_hogs(&mut self) {
        if self.hog_scanning {
            return;
        }
        self.hog_scanning = true;
        self.hogs = None;
        let (tx, rx) = channel();
        spawn_hog_scan(tx);
        self.hog_rx = Some(rx);
    }

    fn start_scan(&mut self) {
        if self.scanning {
            return;
        }
        self.scanning = true;
        let mut cats = self.cats.clone();
        let (tx, rx) = channel();
        thread::spawn(move || {
            for c in cats.iter_mut() {
                let (sz, n) = cat_size(c);
                c.size = sz;
                c.files = n;
            }
            let _ = tx.send(cats);
        });
        self.scan_rx = Some(rx);
    }

    fn start_clean(&mut self) {
        if self.cleaning {
            return;
        }
        let selected: Vec<Category> = self
            .cats
            .iter()
            .filter(|c| c.selected && c.size > 0)
            .cloned()
            .collect();
        if selected.is_empty() {
            return;
        }
        self.cleaning = true;
        let (tx, rx) = channel();
        thread::spawn(move || {
            let mut res = CleanResult::default();
            for c in selected {
                let (freed, deleted, failed, note) = clean_cat(&c);
                res.freed += freed;
                res.deleted += deleted;
                res.failed += failed;
                res.per.push((c.name.clone(), freed, deleted, failed));
                if let Some(n) = note {
                    res.notes.push(n);
                }
            }
            let _ = tx.send(res);
        });
        self.clean_rx = Some(rx);
    }

    fn do_trim(&mut self) {
        let before = read_mem();
        let (ok, tried) = trim_working_sets();
        thread::sleep(Duration::from_millis(350));
        let after = read_mem();
        let msg = format!(
            "Trimmed {}/{} processes. Available RAM: {:.2} GB -> {:.2} GB",
            ok,
            tried,
            before.avail as f64 / GB,
            after.avail as f64 / GB
        );
        self.trim_msg = Some(msg.clone());
        self.toast(msg);
    }

    // ------------------------------------------------------------ dashboard

    fn ui_dashboard(&mut self, ui: &mut egui::Ui) {
        let now = chrono::Local::now();
        let hour = chrono::Timelike::hour(&now);
        let greeting = if hour < 5 {
            "Good night"
        } else if hour < 12 {
            "Good morning"
        } else if hour < 17 {
            "Good afternoon"
        } else {
            "Good evening"
        };
        let date = format!(
            "{}, {} {}",
            now.format("%A"),
            chrono::Datelike::day(&now),
            now.format("%B")
        );

        let battery = self.battery_live;
        let today = self.screen.today_secs.load(Ordering::Relaxed);
        let sess = self.screen.session_secs.load(Ordering::Relaxed);
        let mem = self.mem;
        let (df, dt) = disk_c();
        let active = self.sessions_cache.last().filter(|s| s.active).cloned();
        let last_sess = self
            .sessions_cache
            .iter()
            .rev()
            .find(|s| s.duration() >= 120)
            .cloned();

        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(title_rt(greeting));
                ui.label(muted_rt(date));
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if accent_button(ui, "Scan & clean disk").clicked() {
                    self.tab = Tab::Cleaner;
                    self.start_scan();
                }
                if pill_button(ui, "Free up RAM").clicked() {
                    self.do_trim();
                }
                if pill_button(ui, "Open data folder").clicked() {
                    open_folder(&self.log_dir);
                }
            });
        });
        ui.add_space(14.0);

        let gap = 12.0;
        let total_w = (ui.available_width() - 4.0).max(500.0);
        let right_w = (total_w * 0.34).clamp(240.0, 340.0);
        let left_w = (total_w - gap - right_w).max(260.0);

        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            column(ui, left_w, 0.0, |ui| {
                    ui.label(card_title("Today so far"));
                    ui.add_space(12.0);

                    let tile_gap = 10.0;
                    let inner_w = ui.available_width();
                    let tile_w = ((inner_w - 2.0 * tile_gap) / 3.0).floor();
                    let (bat_val, bat_sub, bat_col) = match &battery {
                        Some(b) => (
                            format!("{:.0}%", b.percent),
                            if b.charging {
                                format!("Charging · {:.1} W", b.rate_mw as f32 / 1000.0)
                            } else if b.ac {
                                "Plugged in".to_string()
                            } else {
                                format!("On battery · {:.1} W", b.rate_mw as f32 / 1000.0)
                            },
                            if b.percent > 40.0 { ACCENT } else { AMBER },
                        ),
                        None => ("-".to_string(), "not available".to_string(), MUTED),
                    };
                    let (rt_val, rt_sub, rt_col) = match &battery {
                        Some(b) if b.discharging && b.rate_mw > 0 => (
                            fmt_hours(b.remaining_mwh as f32 / b.rate_mw as f32),
                            "left at this rate".to_string(),
                            TEAL,
                        ),
                        Some(b) if b.charging && b.rate_mw > 0 && b.max_mwh > b.remaining_mwh => (
                            fmt_hours((b.max_mwh - b.remaining_mwh) as f32 / b.rate_mw as f32),
                            "until full".to_string(),
                            TEAL,
                        ),
                        _ => ("-".to_string(), "not discharging".to_string(), MUTED),
                    };
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = tile_gap;
                        stat_tile(
                            ui,
                            tile_w,
                            "SCREEN ON TIME",
                            &fmt_dur(today),
                            &format!("today · session {}", fmt_dur(sess)),
                            PURPLE,
                        );
                        stat_tile(ui, tile_w, "BATTERY", &bat_val, &bat_sub, bat_col);
                        stat_tile(ui, tile_w, "RUNTIME LEFT", &rt_val, &rt_sub, rt_col);
                    });

                    ui.add_space(14.0);
                    let row_w = ui.available_width();
                    if let Some(b) = &battery {
                        let health = b.max_mwh as f32 / DESIGN_MWH;
                        usage_row(
                            ui,
                            row_w,
                            ACCENT,
                            "Battery health",
                            health,
                            &format!(
                                "{:.0}% · {:.1} Wh",
                                health * 100.0,
                                b.max_mwh as f32 / 1000.0
                            ),
                            ACCENT,
                        );
                        usage_row(
                            ui,
                            row_w,
                            BLUE,
                            "Charge level",
                            b.percent / 100.0,
                            &format!(
                                "{:.0}% · {:.1} Wh",
                                b.percent,
                                b.remaining_mwh as f32 / 1000.0
                            ),
                            BLUE,
                        );
                    }
                    usage_row(
                        ui,
                        row_w,
                        PURPLE,
                        "Screen on today",
                        (today as f32 / 28_800.0).clamp(0.0, 1.0),
                        &fmt_dur(today),
                        PURPLE,
                    );
                    let used = mem.total.saturating_sub(mem.avail);
                    usage_row(
                        ui,
                        row_w,
                        TEAL,
                        "Memory in use",
                        if mem.total > 0 {
                            used as f32 / mem.total as f32
                        } else {
                            0.0
                        },
                        &format!("{:.1} GB", used as f64 / GB),
                        TEAL,
                    );
            });

            ui.add_space(gap);
            let sess_to_show = active.as_ref().or(last_sess.as_ref());
            column(ui, right_w, 0.0, |ui| {
                    ui.label(card_title(if active.is_some() {
                        "Discharging now"
                    } else {
                        "Last session"
                    }));
                    if let Some(s) = sess_to_show {
                        ui.add_space(6.0);
                        ui.label(
                            egui::RichText::new(fmt_dur(s.duration()))
                                .family(bold_family())
                                .size(34.0)
                                .color(TEXT),
                        );
                        ui.label(muted_rt(format!(
                            "{:.0}% → {:.0}%   ·   started {}",
                            s.start_pct,
                            s.end_pct,
                            fmt_clock(s.start_ts)
                        )));
                        ui.add_space(12.0);
                        mini_stat(ui, "Average draw", &format!("{:.2} W", s.avg_w), TEXT);
                        mini_stat(ui, "Screen on", &fmt_dur(s.screen_on), PURPLE);
                        mini_stat(ui, "Projected runtime", &fmt_hours(s.full_runtime_h()), TEAL);
                        mini_stat(
                            ui,
                            if active.is_some() { "Remaining" } else { "End level" },
                            &if active.is_some() {
                                fmt_hours(s.remaining_h())
                            } else {
                                format!("{:.0}%", s.end_pct)
                            },
                            ACCENT,
                        );
                        ui.add_space(12.0);
                        if accent_button(ui, "Open battery log").clicked() {
                            self.tab = Tab::Battery;
                        }
                    } else {
                        ui.add_space(8.0);
                        ui.label(muted_rt(
                            "No discharge session yet. Unplug the charger and LapCare starts tracking automatically.",
                        ));
                        ui.add_space(10.0);
                        if accent_button(ui, "Open battery log").clicked() {
                            self.tab = Tab::Battery;
                        }
                    }
            });
        });

        ui.add_space(gap);

        // Daily summary, computed from already-logged samples (no extra logging).
        {
            let (wh, chg, avgw, low) = (
                self.daily_wh_used,
                self.daily_charging_secs,
                self.daily_avg_w,
                self.daily_lowest_pct,
            );
            card(ui, |ui| {
                ui.label(card_title("Today"));
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    let stats: [(&str, String, egui::Color32); 4] = [
                        ("ENERGY USED", format!("{:.1} Wh", wh), BLUE),
                        (
                            "CHARGING TIME",
                            if chg > 0 { fmt_dur(chg) } else { "-".to_string() },
                            ACCENT,
                        ),
                        (
                            "AVG DRAW",
                            if avgw > 0.0 {
                                format!("{:.2} W", avgw)
                            } else {
                                "-".to_string()
                            },
                            TEAL,
                        ),
                        (
                            "LOWEST BATTERY",
                            if low > 0.0 {
                                format!("{:.0}%", low)
                            } else {
                                "-".to_string()
                            },
                            AMBER,
                        ),
                    ];
                    for (label, value, color) in stats {
                        ui.vertical(|ui| {
                            ui.label(tiny_label(label));
                            ui.add_space(2.0);
                            ui.label(
                                egui::RichText::new(value)
                                    .family(bold_family())
                                    .size(20.0)
                                    .color(color),
                            );
                        });
                        ui.add_space(28.0);
                    }
                });
            });
        }

        ui.add_space(gap);

        let card_w = ((total_w - 2.0 * gap) / 3.0).floor();
        let used = mem.total.saturating_sub(mem.avail);
        let mem_frac = if mem.total > 0 {
            used as f32 / mem.total as f32
        } else {
            0.0
        };
        let disk_frac = if dt > 0 { df as f32 / dt as f32 } else { 0.0 };
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            column(ui, card_w, 226.0, |ui| {
                ui.label(card_title("What stands out"));
                    ui.add_space(8.0);
                    let mut rows: Vec<(egui::Color32, String)> = Vec::new();
                    if let Some(b) = &battery {
                        if b.percent <= 20.0 && !b.ac {
                            rows.push((
                                RED,
                                format!("Battery low — {:.0}% left, plug in soon", b.percent),
                            ));
                        } else if b.percent <= 40.0 && !b.ac {
                            rows.push((
                                AMBER,
                                format!("Battery at {:.0}% — keep an eye on it", b.percent),
                            ));
                        }
                        let health = b.max_mwh as f32 / DESIGN_MWH * 100.0;
                        if health >= 90.0 {
                            rows.push((
                                ACCENT,
                                format!("Battery health is good ({:.0}% of design)", health),
                            ));
                        } else if health < 80.0 {
                            rows.push((
                                AMBER,
                                format!("Battery health has dropped to {:.0}%", health),
                            ));
                        }
                        if b.discharging && b.rate_mw > 18_000 {
                            rows.push((
                                AMBER,
                                format!("High battery drain: {:.1} W", b.rate_mw as f32 / 1000.0),
                            ));
                        } else if b.discharging && b.rate_mw > 0 {
                            rows.push((
                                TEAL,
                                format!("Current drain is {:.1} W", b.rate_mw as f32 / 1000.0),
                            ));
                        }
                    }
                    if mem.load >= 85 {
                        rows.push((
                            AMBER,
                            format!("Memory is under pressure — {}% in use", mem.load),
                        ));
                    } else {
                        rows.push((
                            BLUE,
                            format!("Memory looks comfortable — {}% used", mem.load),
                        ));
                    }
                    if disk_frac < 0.10 {
                        rows.push((AMBER, format!("Low disk space — {:.0} GB free", df as f64 / GB)));
                    }
                    for (i, (col, txt)) in rows.iter().take(4).enumerate() {
                        if i > 0 {
                            ui.add_space(4.0);
                        }
                        ui.horizontal(|ui| {
                            let (r, _) =
                                ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                            ui.painter().rect_filled(r, 2.0, *col);
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(txt).size(12.5).color(TEXT),
                                )
                                .truncate(),
                            );
                        });
                    }
            });

            ui.add_space(gap);
            column(ui, card_w, 226.0, |ui| {
                ui.label(card_title("Memory"));
                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new(format!("{:.1} GB", used as f64 / GB))
                            .family(bold_family())
                            .size(26.0)
                            .color(BLUE),
                    );
                    ui.label(muted_rt(format!(
                        "of {:.1} GB in use · {}% load",
                        mem.total as f64 / GB,
                        mem.load
                    )));
                    ui.add_space(10.0);
                    bar(ui, ui.available_width(), mem_frac, BLUE, 8.0);
                    ui.add_space(8.0);
                    ui.label(muted_rt(format!("{:.1} GB available", mem.avail as f64 / GB)));
                    ui.add_space(6.0);
                    if pill_button(ui, "Free up RAM").clicked() {
                        self.do_trim();
                    }
            });

            ui.add_space(gap);
            column(ui, card_w, 226.0, |ui| {
                ui.label(card_title("Storage (C:)"));
                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new(format!("{:.0} GB", df as f64 / GB))
                            .family(bold_family())
                            .size(26.0)
                            .color(TEAL),
                    );
                    ui.label(muted_rt(format!(
                        "free of {:.0} GB · {}% used",
                        dt as f64 / GB,
                        ((1.0 - disk_frac) * 100.0).round() as i32
                    )));
                    ui.add_space(10.0);
                    bar(ui, ui.available_width(), disk_frac, TEAL, 8.0);
                    ui.add_space(8.0);
                    ui.label(muted_rt(format!(
                        "{:.0} GB used",
                        dt.saturating_sub(df) as f64 / GB
                    )));
                    ui.add_space(6.0);
                    if pill_button(ui, "Open disk cleaner").clicked() {
                        self.tab = Tab::Cleaner;
                    }
            });
        });
    }

    // ------------------------------------------------------------ cleaner

    fn ui_cleaner(&mut self, ui: &mut egui::Ui) {
        page_header(
            ui,
            "Disk Cleaner",
            "Only safe system locations. Desktop, Downloads, Documents, Pictures, Videos and Music are never touched.",
            |ui| {
                if pill_button(ui, "Re-scan").clicked() && !self.scanning && !self.cleaning {
                    self.start_scan();
                }
            },
        );

        card(ui, |ui| {
            egui::ScrollArea::vertical()
                .max_height(360.0)
                .show(ui, |ui| {
                    egui::Grid::new("cats")
                        .num_columns(5)
                        .striped(true)
                        .spacing([16.0, 9.0])
                        .show(ui, |ui| {
                            ui.label(tiny_label("CLEAN"));
                            ui.label(tiny_label("CATEGORY"));
                            ui.label(tiny_label("WHAT IT IS"));
                            ui.label(tiny_label("SIZE"));
                            ui.label(tiny_label("FILES"));
                            ui.end_row();
                            for c in self.cats.iter_mut() {
                                ui.checkbox(&mut c.selected, "");
                                ui.label(egui::RichText::new(&c.name).strong());
                                let desc = if c.requires_admin {
                                    format!("{} (may need admin)", c.desc)
                                } else {
                                    c.desc.clone()
                                };
                                ui.label(egui::RichText::new(desc).weak());
                                let sz = if self.scanning {
                                    "scanning...".to_string()
                                } else {
                                    fmt_bytes(c.size)
                                };
                                ui.label(sz);
                                ui.label(if c.files == 0 {
                                    "-".to_string()
                                } else {
                                    c.files.to_string()
                                });
                                ui.end_row();
                            }
                        });
                });

            ui.add_space(10.0);
            let sel_bytes: u64 = self.cats.iter().filter(|c| c.selected).map(|c| c.size).sum();
            let sel_count = self.cats.iter().filter(|c| c.selected).count();
            ui.horizontal(|ui| {
                let clean_btn = egui::Button::new(
                    egui::RichText::new(format!(
                        "Clean selected ({} items, {})",
                        sel_count,
                        fmt_bytes(sel_bytes)
                    ))
                    .family(bold_family())
                    .size(13.0)
                    .color(AMBER),
                )
                .fill(egui::Color32::from_rgb(40, 31, 20))
                .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(120, 92, 48)))
                .corner_radius(16.0);
                if ui
                    .add_enabled(!self.cleaning && !self.scanning && sel_count > 0, clean_btn)
                    .clicked()
                {
                    self.confirm_open = true;
                }
                if self.scanning {
                    ui.spinner();
                    ui.label("Scanning sizes...");
                }
                if self.cleaning {
                    ui.spinner();
                    ui.label("Cleaning...");
                }
            });
        });

        if let Some(r) = &self.last_clean {
            ui.add_space(10.0);
            card(ui, |ui| {
                ui.label(
                    egui::RichText::new(format!(
                        "Freed {}  ({} files deleted)",
                        fmt_bytes(r.freed),
                        r.deleted
                    ))
                    .strong()
                    .color(GREEN),
                );
                for (name, freed, deleted, failed) in &r.per {
                    let extra = if *failed > 0 {
                        format!(", {} skipped (in use / needs admin)", failed)
                    } else {
                        String::new()
                    };
                    ui.label(format!(
                        "{} - {} freed, {} files{}",
                        name,
                        fmt_bytes(*freed),
                        deleted,
                        extra
                    ));
                }
                for n in &r.notes {
                    ui.label(egui::RichText::new(n).color(AMBER));
                }
            });
        }
    }

    fn confirm_window(&mut self, ctx: &egui::Context) {
        let mut open = self.confirm_open;
        let mut do_clean = false;
        let mut do_cancel = false;
        egui::Window::new("Confirm cleanup")
            .collapsible(false)
            .resizable(false)
            .default_width(430.0)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .frame(
                egui::Frame::window(&ctx.style())
                    .fill(CARD)
                    .corner_radius(egui::CornerRadius::same(14))
                    .inner_margin(egui::Margin::same(18))
                    .stroke(egui::Stroke::new(1.0, STROKE)),
            )
            .open(&mut open)
            .show(ctx, |ui| {
                ui.label(
                    egui::RichText::new("These items will be PERMANENTLY deleted (not sent to Recycle Bin):")
                        .color(TEXT),
                );
                ui.add_space(4.0);
                let mut total = 0u64;
                for c in &self.cats {
                    if c.selected && c.size > 0 {
                        ui.label(format!("  - {}  ({})", c.name, fmt_bytes(c.size)));
                        total += c.size;
                    }
                }
                ui.add_space(4.0);
                ui.label(egui::RichText::new(format!("Total: {}", fmt_bytes(total))).strong());
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let del = egui::Button::new(
                        egui::RichText::new("Delete permanently").color(egui::Color32::WHITE),
                    )
                    .fill(egui::Color32::from_rgb(170, 45, 45));
                    if ui.add(del).clicked() {
                        do_clean = true;
                    }
                    if ui.button("Cancel").clicked() {
                        do_cancel = true;
                    }
                });
            });
        self.confirm_open = open && !do_cancel && !do_clean;
        if do_clean {
            self.confirm_open = false;
            self.start_clean();
        }
    }

    // ------------------------------------------------------------ memory

    fn ui_memory(&mut self, ui: &mut egui::Ui) {
        page_header(
            ui,
            "Memory",
            "Live RAM usage and working-set trim",
            |_ui| {},
        );
        let used = self.mem.total.saturating_sub(self.mem.avail);
        let total = self.mem.total.max(1);
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(tiny_label("AVAILABLE RAM"));
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(format!("{:.1} GB", self.mem.avail as f64 / GB))
                            .family(bold_family())
                            .size(36.0)
                            .color(ACCENT),
                    );
                });
                ui.add_space(18.0);
                ui.vertical(|ui| {
                    ui.add_space(16.0);
                    ui.label(
                        egui::RichText::new(format!("{:.1} GB of {:.1} GB in use", used as f64 / GB, self.mem.total as f64 / GB))
                            .color(TEXT),
                    );
                    ui.label(muted_rt(format!(
                        "{}% of physical memory in use in total",
                        self.mem.load
                    )));
                });
            });
            ui.add_space(12.0);
            let w = ui.available_width();
            bar(ui, w, used as f32 / total as f32, BLUE, 8.0);
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label(tiny_label(format!("USED {:.1} GB", used as f64 / GB)));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(tiny_label(format!("FREE {:.1} GB", self.mem.avail as f64 / GB)));
                });
            });
        });
        ui.add_space(12.0);
        card(ui, |ui| {
            ui.label(card_title("Free up RAM"));
            ui.add_space(4.0);
            ui.label(
                muted_rt(
                    "Trims the working set of every process - cached pages move to standby/pagefile and memory shows as free. Apps reload from disk when needed (first access slower). This is not a permanent speed-up; Windows manages memory on its own.",
                ),
            );
            ui.add_space(10.0);
            if accent_button(ui, "Free up RAM now").clicked() {
                self.do_trim();
            }
            if let Some(m) = &self.trim_msg {
                ui.add_space(8.0);
                ui.label(egui::RichText::new(m).color(ACCENT));
            }
        });
        ui.add_space(12.0);
        card(ui, |ui| {
            ui.label(card_title("Battery hogs"));
            ui.add_space(4.0);
            ui.label(muted_rt(
                "One-shot 5-second CPU sample, grouped by app. Nothing runs in the background between scans.",
            ));
            ui.add_space(10.0);
            ui.add_enabled_ui(!self.hog_scanning, |ui| {
                if accent_button(ui, "Find battery hogs (5s scan)").clicked() {
                    self.start_hogs();
                }
            });
            if self.hog_scanning {
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Scanning for 5 seconds...");
                });
            }
            if let Some(rows) = &self.hogs {
                ui.add_space(8.0);
                for (name, pct, ws) in rows {
                    mini_stat(
                        ui,
                        name,
                        &format!("{:.0}% of one core - {:.0} MB", pct, ws),
                        if *pct > 50.0 { AMBER } else { TEXT },
                    );
                }
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(
                        "Percent is CPU use during the sample (% of one core, can exceed 100%).",
                    )
                    .small()
                    .color(MUTED),
                );
            }
        });
    }

    // ------------------------------------------------------------ battery

    fn ui_battery(&mut self, ui: &mut egui::Ui) {
        page_header(
            ui,
            "Battery & log",
            "Live battery, charging and battery history",
            |_ui| {},
        );

        let sessions = self.sessions_cache.clone(); // small: one per discharge session
        let charging_list = self.charging.lock().map(|g| g.clone()).unwrap_or_default();
        let active = sessions.last().filter(|s| s.active).cloned();

        // live card
        if let Some(b) = &self.battery_live {
            let health = b.max_mwh as f32 / DESIGN_MWH * 100.0;
            card(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(tiny_label("BATTERY LEVEL"));
                        ui.label(
                            egui::RichText::new(format!("{:.0}%", b.percent))
                                .family(bold_family())
                                .size(46.0)
                                .color(if b.percent > 40.0 { ACCENT } else { AMBER }),
                        );
                        ui.label(
                            egui::RichText::new(if b.charging {
                                format!("Charging @ {:.1} W", b.rate_mw as f32 / 1000.0)
                            } else if b.ac {
                                "Plugged in".to_string()
                            } else {
                                format!("Discharging @ {:.1} W", b.rate_mw as f32 / 1000.0)
                            })
                            .strong(),
                        );
                    });
                    ui.add_space(24.0);
                    ui.vertical(|ui| {
                        ui.label(format!(
                            "Remaining {:.1} Wh  /  full {:.1} Wh",
                            b.remaining_mwh as f32 / 1000.0,
                            b.max_mwh as f32 / 1000.0
                        ));
                        ui.label(format!("Health {:.1}% of {:.1} Wh design", health, DESIGN_MWH / 1000.0));
                        bar(
                            ui,
                            ui.available_width().min(360.0),
                            (b.max_mwh as f32 / DESIGN_MWH).clamp(0.0, 1.0),
                            ACCENT,
                            8.0,
                        );
                        if b.discharging && b.rate_mw > 0 {
                            ui.label(format!("Time left at this rate: {}", fmt_hours(b.remaining_mwh as f32 / b.rate_mw as f32)));
                        } else if b.charging && b.rate_mw > 0 && b.max_mwh > b.remaining_mwh {
                            ui.label(format!("Full in {}", fmt_hours((b.max_mwh - b.remaining_mwh) as f32 / b.rate_mw as f32)));
                        }
                    });
                });
            });
        }

        // current / last session
        ui.add_space(10.0);
        card(ui, |ui| {
            ui.label(card_title("Current discharge session"));
            match &active {
                Some(s) => {
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(format!(
                            "From {:.0}% at {}  ->  {:.0}% now  ({})",
                            s.start_pct,
                            fmt_clock(s.start_ts),
                            s.end_pct,
                            fmt_dur(s.duration())
                        ))
                        .family(bold_family())
                        .size(17.0)
                        .color(TEXT),
                    );
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(format!("Avg draw: {:.2} W", s.avg_w));
                        ui.label(" | ");
                        ui.label(format!("Screen on: {}", fmt_dur(s.screen_on)));
                        ui.label(" | ");
                        ui.label(format!("Projected full runtime: {}", fmt_hours(s.full_runtime_h())));
                        ui.label(" | ");
                        ui.label(format!("Remaining: {}", fmt_hours(s.remaining_h())));
                    });
                    ui.add_space(6.0);
                    if let Ok(g) = self.log.lock() {
                        draw_battery_chart(ui, &g, s.start_ts, 150.0);
                    }
                }
                None => {
                    ui.label(
                        egui::RichText::new(
                            "No active discharge session. Unplug the charger and this starts tracking automatically from your current charge level.",
                        )
                        .weak(),
                    );
                    if let Some(last) = sessions.iter().rev().find(|s| s.duration() > 300) {
                        ui.add_space(4.0);
                        ui.label(format!(
                            "Last session: {:.0}% -> {:.0}% in {}  (avg {:.2} W, screen on {})",
                            last.start_pct,
                            last.end_pct,
                            fmt_dur(last.duration()),
                            last.avg_w,
                            fmt_dur(last.screen_on)
                        ));
                    }
                }
            }
        });

        // charging history
        ui.add_space(12.0);
        card(ui, |ui| {
            ui.label(card_title("Charging"));
            ui.add_space(4.0);
            if charging_list.is_empty() {
                ui.label(
                    egui::RichText::new(
                        "No charging sessions recorded yet. Plug in the charger and the start, end and duration will be tracked automatically.",
                    )
                    .weak(),
                );
            } else {
                let now_ts = chrono::Local::now().timestamp();
                let mut shown = 0;
                egui::ScrollArea::vertical()
                    .max_height(200.0)
                    .id_salt("charging_history")
                    .show(ui, |ui| {
                        egui::Grid::new("charging_sessions")
                            .num_columns(4)
                            .striped(true)
                            .spacing([16.0, 6.0])
                            .show(ui, |ui| {
                                for h in ["Started", "Ended", "Duration", "Level"] {
                                    ui.label(tiny_label(h));
                                }
                                ui.end_row();
                                for c in charging_list.iter().rev() {
                                    shown += 1;
                                    if shown > 30 {
                                        break;
                                    }
                                    ui.label(fmt_clock(c.start_ts));
                                    if c.active {
                                        ui.label(egui::RichText::new("charging now").color(ACCENT));
                                        ui.label(fmt_dur((now_ts - c.start_ts).max(0) as u64));
                                    } else {
                                        ui.label(fmt_clock(c.end_ts));
                                        ui.label(fmt_dur(c.duration()));
                                    }
                                    ui.label(format!("{:.0}% -> {:.0}%", c.start_pct, c.end_pct));
                                    ui.end_row();
                                }
                            });
                    });
            }
        });

        // discharge (battery) history
        ui.add_space(12.0);
        card(ui, |ui| {
            ui.label(card_title("Battery"));
            ui.add_space(4.0);
            let mut shown = 0;
            egui::ScrollArea::vertical()
                .max_height(200.0)
                .id_salt("session_history")
                .show(ui, |ui| {
                    egui::Grid::new("sessions")
                        .num_columns(6)
                        .striped(true)
                        .spacing([16.0, 6.0])
                        .show(ui, |ui| {
                            for h in ["Started", "From -> to", "Duration", "Avg draw", "Screen on", "Full runtime"] {
                                ui.label(tiny_label(h));
                            }
                            ui.end_row();
                            for s in sessions.iter().rev().filter(|s| s.duration() >= 120) {
                                shown += 1;
                                if shown > 30 {
                                    break;
                                }
                                ui.label(fmt_clock(s.start_ts));
                                ui.label(format!("{:.0}% -> {:.0}%", s.start_pct, s.end_pct));
                                ui.label(fmt_dur(s.duration()));
                                ui.label(format!("{:.2} W", s.avg_w));
                                ui.label(fmt_dur(s.screen_on));
                                ui.label(fmt_hours(s.full_runtime_h()));
                                ui.end_row();
                            }
                        });
                    if shown == 0 {
                        ui.label(egui::RichText::new("No sessions yet (need at least 2 min of discharge).").weak());
                    }
                });
        });

        // app usage history (foreground app sampled with each battery log)
        ui.add_space(12.0);
        card(ui, |ui| {
            ui.label(card_title("App usage - last 7 days"));
            ui.add_space(4.0);
            if self.usage_cache.is_empty() {
                ui.label(
                    egui::RichText::new(
                        "No app usage recorded yet. The foreground app is sampled with each battery log (every 5 min).",
                    )
                    .weak(),
                );
            } else {
                let max = self.usage_cache.first().map(|x| x.1).unwrap_or(1).max(1) as f32;
                let colors = [BLUE, PURPLE, TEAL, AMBER, ACCENT];
                for (i, (name, secs)) in self.usage_cache.iter().take(8).enumerate() {
                    let c = colors[i % colors.len()];
                    usage_row(
                        ui,
                        ui.available_width(),
                        c,
                        name,
                        *secs as f32 / max,
                        &fmt_dur(*secs),
                        c,
                    );
                }
            }
        });

        // screen time history
        ui.add_space(12.0);
        card(ui, |ui| {
            ui.label(card_title("Screen on - recent days"));
            ui.add_space(4.0);
            let mut days = self.screen_days_cache.clone();
            days.reverse();
            if days.is_empty() {
                ui.label(egui::RichText::new("No data yet.").weak());
            } else {
                ui.horizontal_wrapped(|ui| {
                    for (d, secs) in days.iter().take(10) {
                        ui.label(format!("{}: {}", d, fmt_dur(*secs)));
                        ui.label(" ");
                    }
                });
            }
        });

        // logging controls
        ui.add_space(12.0);
        card(ui, |ui| {
            ui.label(card_title("Logging"));
            ui.horizontal(|ui| {
                let mut on = self.logging.load(Ordering::Relaxed);
                if ui.checkbox(&mut on, "Log battery every 5 min").changed() {
                    self.logging.store(on, Ordering::Relaxed);
                }
                if ui.button("Open data folder").clicked() {
                    open_folder(&self.log_dir);
                }
            });
            let mut auto = self.autostart;
            if ui
                .checkbox(&mut auto, "Start LapCare with Windows (keeps logging)")
                .changed()
            {
                set_autostart(auto);
                self.autostart = autostart_enabled();
            }
            ui.label(
                egui::RichText::new(
                    "Starts with Windows hidden in the tray (clicking the icon does not open the window). Closing the window hides it back to the tray; run lapcare.exe when you want the window, or right-click the tray icon to Quit.",
                )
                .small()
                .color(MUTED),
            );
            let mut ka = KEEP_AWAKE.load(Ordering::Relaxed);
            if ui
                .checkbox(&mut ka, "Keep Windows awake (no sleep) while LapCare runs")
                .changed()
            {
                KEEP_AWAKE.store(ka, Ordering::Relaxed);
                apply_sleep_scheme(ka);
                let raw = TRAY_HWND.load(Ordering::Relaxed);
                if raw != 0 {
                    unsafe {
                        let _ = PostMessageW(
                            HWND(raw as *mut core::ffi::c_void),
                            WM_KEEP_AWAKE_MSG,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
            }
            ui.label(egui::RichText::new(self.log_path.display().to_string()).small().weak());
        });

        // full log
        ui.add_space(12.0);
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(card_title("Battery log"));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.checkbox(&mut self.show_all_samples, "Show all samples");
                });
            });
            ui.add_space(4.0);
            let log_arc = self.log.clone();
            let guard = log_arc.lock().ok();
            let total = guard.as_ref().map(|g| g.len()).unwrap_or(0);
            // Indices are built only for the visible session (a few thousand at most),
            // never cloning the whole sample vector per frame.
            let indices: Option<Vec<usize>> = if self.show_all_samples {
                None
            } else if let Some(s) = &active {
                Some(
                    guard
                        .as_ref()
                        .map(|g| {
                            g.iter()
                                .enumerate()
                                .rev()
                                .filter(|(_, x)| x.ts >= s.start_ts && x.ts <= s.end_ts)
                                .map(|(i, _)| i)
                                .collect::<Vec<usize>>()
                        })
                        .unwrap_or_default(),
                )
            } else {
                Some((0..total).rev().take(300).collect())
            };
            let row_count = indices.as_ref().map(|v| v.len()).unwrap_or(total);
            let row_h = 18.0;
            if let Some(g) = guard.as_ref() {
                egui::ScrollArea::vertical()
                    .max_height(260.0)
                    .id_salt("battery_log")
                    .show_rows(ui, row_h, row_count, |ui, range| {
                        for i in range {
                            let idx = match &indices {
                                Some(v) => v[i],
                                None => total - 1 - i,
                            };
                            let s = &g[idx];
                            ui.horizontal(|ui| {
                                ui.add_sized(
                                    [92.0, row_h],
                                    egui::Label::new(egui::RichText::new(fmt_ts_secs(s.ts)).small()),
                                );
                                ui.add_sized([52.0, row_h], egui::Label::new(format!("{:.1}%", s.percent)));
                                ui.add_sized(
                                    [62.0, row_h],
                                    egui::Label::new(format!("{:.2} W", s.rate_mw as f32 / 1000.0)),
                                );
                                let state = if s.charging {
                                    "charging"
                                } else if s.discharging {
                                    "discharging"
                                } else if s.ac {
                                    "AC idle"
                                } else {
                                    "-"
                                };
                                ui.add_sized([80.0, row_h], egui::Label::new(state));
                            });
                        }
                    });
            }
            ui.label(
                egui::RichText::new(format!(
                    "{} samples in memory (full history in battery-log.csv)",
                    total
                ))
                .small()
                .weak(),
            );
        });
    }
}

fn draw_battery_chart(ui: &mut egui::Ui, samples: &[BatterySample], start_ts: i64, height: f32) {
    let pts_data: Vec<&BatterySample> = samples.iter().filter(|s| s.ts >= start_ts).collect();
    let desired = egui::vec2(ui.available_width(), height);
    let (rect, _resp) = ui.allocate_exact_size(desired, egui::Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 10.0, egui::Color32::from_rgb(11, 11, 13));
    painter.rect_stroke(
        rect,
        10.0,
        egui::Stroke::new(1.0, STROKE),
        egui::StrokeKind::Inside,
    );
    if pts_data.len() < 2 {
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "Not enough data yet",
            egui::FontId::proportional(13.0),
            MUTED,
        );
        return;
    }
    let t0 = pts_data.first().unwrap().ts as f32;
    let t1 = pts_data.last().unwrap().ts as f32;
    let pmin = pts_data
        .iter()
        .map(|s| s.percent)
        .fold(100.0f32, f32::min);
    let pmax = pts_data
        .iter()
        .map(|s| s.percent)
        .fold(0.0f32, f32::max)
        .max(pmin + 1.0);
    let pad = 20.0;
    let x = |t: f32| {
        rect.left() + pad + ((t - t0) / (t1 - t0).max(1.0)) * (rect.width() - 2.0 * pad)
    };
    let y = |p: f32| {
        rect.bottom() - pad - ((p - pmin) / (pmax - pmin)) * (rect.height() - 2.0 * pad)
    };
    // subtle horizontal grid
    for i in 1..4 {
        let gy = rect.top() + rect.height() * i as f32 / 4.0;
        painter.line_segment(
            [
                egui::pos2(rect.left() + pad, gy),
                egui::pos2(rect.right() - pad, gy),
            ],
            egui::Stroke::new(1.0, egui::Color32::from_rgba_unmultiplied(255, 255, 255, 8)),
        );
    }
    let pts: Vec<egui::Pos2> = pts_data
        .iter()
        .map(|s| egui::pos2(x(s.ts as f32), y(s.percent)))
        .collect();
    // soft area under the curve (one convex trapezoid per segment)
    let base_y = rect.bottom() - pad + 4.0;
    for w in pts.windows(2) {
        let (p0, p1) = (w[0], w[1]);
        if (p1.x - p0.x).abs() < 0.01 {
            continue;
        }
        painter.add(egui::Shape::convex_polygon(
            vec![
                p0,
                p1,
                egui::pos2(p1.x, base_y),
                egui::pos2(p0.x, base_y),
            ],
            egui::Color32::from_rgba_unmultiplied(92, 226, 142, 22),
            egui::Stroke::NONE,
        ));
    }
    painter.add(egui::Shape::line(pts, egui::Stroke::new(2.0, ACCENT)));
    painter.text(
        egui::pos2(rect.left() + pad, rect.top() + 4.0),
        egui::Align2::LEFT_TOP,
        format!("{:.0}%", pmax),
        egui::FontId::proportional(11.0),
        MUTED,
    );
    painter.text(
        egui::pos2(rect.left() + pad, rect.bottom() - 4.0),
        egui::Align2::LEFT_BOTTOM,
        format!("{:.0}%", pmin),
        egui::FontId::proportional(11.0),
        MUTED,
    );
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // First frame of an autostart launch: stay minimized in the taskbar so
        // the login desktop is not interrupted and the UI is not rendered.
        if self.start_minimized {
            // Autostart login: stay completely hidden in the notification area
            // (no window, no taskbar button) and keep logging in the background.
            self.start_minimized = false;
            self.hidden_to_tray = true;
            // Trim the working set in this same frame: hidden windows do not
            // get timer repaints, so do not defer it.
            self.last_ws_trim = Instant::now() - Duration::from_secs(120);
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            // The window creation/paint can re-fault driver pages just after
            // the first trim; trim once more from a real timer thread.
            thread::spawn(|| {
                thread::sleep(Duration::from_millis(1800));
                unsafe {
                    let _ = EmptyWorkingSet(GetCurrentProcess());
                }
            });
        }

        if RESTORE_REQUESTED.swap(false, Ordering::SeqCst) {
            self.hidden_to_tray = false;
            ctx.request_repaint();
        }

        // X (close) hides the window to the notification area (tray) so battery
        // logging and screen-on tracking never stop. Quit from the tray menu.
        if ctx.input(|i| i.viewport().close_requested()) && !TRAY_QUIT.load(Ordering::SeqCst) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            // Park the window far off-screen instead of hiding/minimizing it:
            // eframe spins a 100% CPU repaint loop for hidden/minimized windows
            // after they have been shown, while an on-screen-state window just
            // idles. It is a tool window (no taskbar button) and invisible now.
            unsafe {
                if let Ok(hwnd) = FindWindowW(PCWSTR::null(), w!("LapCare")) {
                    if !hwnd.0.is_null() {
                        let _ = SetWindowPos(
                            hwnd,
                            HWND_TOP,
                            -32000,
                            -32000,
                            0,
                            0,
                            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                    }
                }
                let _ = EmptyWorkingSet(GetCurrentProcess());
            }
            self.hidden_to_tray = true;
            self.last_ws_trim = Instant::now();
        }

        // While hidden in the tray, do not build UI or schedule repaints: any
        // frame painted for an invisible window makes eframe loop at 100% CPU.
        // Background threads keep logging; request_restore() wakes this loop.
        if self.hidden_to_tray && !TRAY_QUIT.load(Ordering::SeqCst) {
            return;
        }

        // Battery-friendly repaint cadence. Never request a repaint while the
        // window is hidden or minimized: eframe keeps re-requesting frames for
        // an invisible window in a tight loop (100% of one core). Logging and
        // screen tracking run on their own threads, and a later launch / tray
        // Open wakes this loop via request_restore().
        let (minimized, focused) = ctx.input(|i| {
            let vp = i.viewport();
            (vp.minimized.unwrap_or(false), vp.focused.unwrap_or(true))
        });
        if !minimized && !self.hidden_to_tray {
            if focused {
                ctx.request_repaint_after(Duration::from_millis(2000));
            } else {
                ctx.request_repaint_after(Duration::from_millis(5000));
            }
        }

        self.battery_live = read_battery();
        self.mem = read_mem();

        // Recompute sessions / daily screen time only when new samples arrive (every 5 min),
        // never per frame.
        let ver = self.log_version.load(Ordering::Relaxed);
        if ver != self.cache_ver || self.last_days_load.elapsed().as_secs() >= 30 {
            let events = self.screen_events.snapshot();
            let (sessions, daily) = match self.log.lock() {
                Ok(g) => {
                    let s = compute_sessions(&g, &events);
                    let ch = self
                        .charging
                        .lock()
                        .map(|c| c.clone())
                        .unwrap_or_default();
                    let d = compute_daily(&g, &ch, chrono::Local::now().timestamp());
                    (s, d)
                }
                Err(_) => (Vec::new(), (0.0, 0, 0.0, 0.0)),
            };
            self.sessions_cache = sessions;
            self.daily_wh_used = daily.0;
            self.daily_charging_secs = daily.1;
            self.daily_avg_w = daily.2;
            self.daily_lowest_pct = daily.3;
            self.usage_cache = aggregate_usage(&self.log_dir.join("app-usage.csv"), 7);
            self.screen_days_cache = load_screen_days(&screen_time_path());
            self.cache_ver = ver;
            self.last_days_load = Instant::now();
        }

        // Keep our resident footprint tiny: release unused pages every 20 s
        // (and right after the minimized startup settles).
        let mut force_trim = false;
        if let Some(t) = self.pending_trim {
            if Instant::now() >= t {
                self.pending_trim = None;
                force_trim = true;
            }
        }
        if force_trim || self.last_ws_trim.elapsed().as_secs() >= 20 {
            unsafe {
                let _ = EmptyWorkingSet(GetCurrentProcess());
            }
            self.last_ws_trim = Instant::now();
        }

        let mut got_hogs: Option<Vec<HogRow>> = None;
        if let Some(rx) = &self.hog_rx {
            if let Ok(rows) = rx.try_recv() {
                got_hogs = Some(rows);
            }
        }
        if let Some(rows) = got_hogs {
            self.hogs = Some(rows);
            self.hog_rx = None;
            self.hog_scanning = false;
        }

        let mut got_scan: Option<Vec<Category>> = None;
        if let Some(rx) = &self.scan_rx {
            if let Ok(cats) = rx.try_recv() {
                got_scan = Some(cats);
            }
        }
        if let Some(mut cats) = got_scan {
            for c in cats.iter_mut() {
                if let Some(old) = self.cats.iter().find(|o| o.name == c.name) {
                    c.selected = old.selected;
                }
            }
            self.cats = cats;
            self.scan_rx = None;
            self.scanning = false;
        }

        let mut got_clean: Option<CleanResult> = None;
        if let Some(rx) = &self.clean_rx {
            if let Ok(r) = rx.try_recv() {
                got_clean = Some(r);
            }
        }
        if let Some(r) = got_clean {
            self.last_clean = Some(r);
            self.clean_rx = None;
            self.cleaning = false;
            self.start_scan();
        }

        egui::SidePanel::left("nav")
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(SIDEBAR_BG)
                    .inner_margin(egui::Margin {
                        left: 12,
                        right: 12,
                        top: 16,
                        bottom: 14,
                    }),
            )
            .exact_width(196.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let (r, _) =
                        ui.allocate_exact_size(egui::vec2(34.0, 34.0), egui::Sense::hover());
                    if let Some(tex) = &self.logo {
                        ui.put(
                            r,
                            egui::Image::new((tex.id(), egui::vec2(34.0, 34.0))),
                        );
                    } else {
                        ui.painter().rect_filled(
                            r,
                            egui::CornerRadius::same(8),
                            egui::Color32::from_rgba_unmultiplied(92, 226, 142, 28),
                        );
                        paint_nav_icon(
                            ui.painter(),
                            egui::Rect::from_center_size(r.center(), egui::vec2(18.0, 18.0)),
                            NavIcon::Battery,
                            ACCENT,
                        );
                    }
                    ui.add_space(4.0);
                    ui.vertical(|ui| {
                        ui.label(
                            egui::RichText::new("LapCare")
                                .family(bold_family())
                                .size(20.0)
                                .color(TEXT),
                        );
                        ui.label(
                            egui::RichText::new("battery-aware cleaner")
                                .size(10.5)
                                .color(MUTED),
                        );
                    });
                });

                nav_section(ui, "OVERVIEW");
                if nav_item(
                    ui,
                    self.tab == Tab::Dashboard,
                    NavIcon::Home,
                    "Dashboard",
                ) {
                    self.tab = Tab::Dashboard;
                }

                nav_section(ui, "TOOLS");
                if nav_item(
                    ui,
                    self.tab == Tab::Cleaner,
                    NavIcon::Disk,
                    "Disk Cleaner",
                ) {
                    self.tab = Tab::Cleaner;
                }
                if nav_item(ui, self.tab == Tab::Memory, NavIcon::Chip, "Memory") {
                    self.tab = Tab::Memory;
                }

                nav_section(ui, "BATTERY");
                if nav_item(
                    ui,
                    self.tab == Tab::Battery,
                    NavIcon::Battery,
                    "Battery & Log",
                ) {
                    self.tab = Tab::Battery;
                }

                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    // bottom-up: first added ends up at the very bottom
                    egui::Frame::new()
                        .fill(CARD)
                        .corner_radius(egui::CornerRadius::same(10))
                        .inner_margin(egui::Margin::same(10))
                        .stroke(egui::Stroke::new(1.0, STROKE))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                if let Some(b) = &self.battery_live {
                                    ui.label(
                                        egui::RichText::new(format!("{:.0}%", b.percent))
                                            .family(bold_family())
                                            .size(21.0)
                                            .color(if b.percent > 40.0 { ACCENT } else { AMBER }),
                                    );
                                    ui.vertical(|ui| {
                                        let status = if b.charging {
                                            "Charging"
                                        } else if b.ac {
                                            "Plugged in"
                                        } else {
                                            "On battery"
                                        };
                                        ui.label(
                                            egui::RichText::new(status).size(11.5).color(TEXT),
                                        );
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "{:.1} W",
                                                b.rate_mw as f32 / 1000.0
                                            ))
                                            .size(10.5)
                                            .color(MUTED),
                                        );
                                    });
                                } else {
                                    ui.label(muted_rt("Battery unavailable"));
                                }
                            });
                        });
                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(format!(
                            "Session  {}",
                            fmt_dur(self.screen.session_secs.load(Ordering::Relaxed))
                        ))
                        .size(11.5)
                        .color(MUTED),
                    );
                    ui.label(
                        egui::RichText::new(format!(
                            "Today  {}",
                            fmt_dur(self.screen.today_secs.load(Ordering::Relaxed))
                        ))
                        .size(11.5)
                        .color(MUTED),
                    );
                    let st = SCREEN_STATE.load(Ordering::Relaxed);
                    ui.horizontal(|ui| {
                        let (r, _) = ui.allocate_exact_size(
                            egui::vec2(8.0, 8.0),
                            egui::Sense::hover(),
                        );
                        ui.painter().circle_filled(
                            r.center(),
                            3.5,
                            if st == 0 { AMBER } else { ACCENT },
                        );
                        ui.label(
                            egui::RichText::new(if st == 0 {
                                "Screen off (sleep)"
                            } else if st == 2 {
                                "Screen dimmed"
                            } else {
                                "Screen on"
                            })
                            .size(11.5)
                            .color(TEXT),
                        );
                    });
                });
            });


        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(BG).inner_margin(egui::Margin {
                left: 22,
                right: 22,
                top: 18,
                bottom: 20,
            }))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("main_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| match self.tab {
                        Tab::Dashboard => self.ui_dashboard(ui),
                        Tab::Cleaner => self.ui_cleaner(ui),
                        Tab::Memory => self.ui_memory(ui),
                        Tab::Battery => self.ui_battery(ui),
                    });
            });

        if self.confirm_open {
            self.confirm_window(ctx);
        }

        if let Some((msg, when)) = self.toast.clone() {
            if when.elapsed().as_secs() > 6 {
                self.toast = None;
            } else {
                egui::Area::new(egui::Id::new("toast"))
                    .anchor(egui::Align2::CENTER_BOTTOM, [0.0, -18.0])
                    .show(ctx, |ui| {
                        egui::Frame::new()
                            .fill(TILE)
                            .corner_radius(egui::CornerRadius::same(18))
                            .inner_margin(egui::Margin::symmetric(16, 9))
                            .stroke(egui::Stroke::new(1.0, STROKE))
                            .show(ui, |ui| {
                                ui.label(bold_rt(&msg));
                            });
                    });
            }
        }
    }
}

// ---------------------------------------------------------------- selftest & main

fn run_selftest() {
    let mut out = String::new();
    out.push_str("=== LapCare selftest ===\n");
    match read_battery() {
        Some(b) => out.push_str(&format!(
            "battery: {:.1}% ac={} charging={} discharging={} rate_mw={} remaining_mwh={} max_mwh={}\n",
            b.percent, b.ac, b.charging, b.discharging, b.rate_mw, b.remaining_mwh, b.max_mwh
        )),
        None => out.push_str("battery: unavailable\n"),
    }
    let m = read_mem();
    out.push_str(&format!(
        "memory: total={:.2} GB avail={:.2} GB load={}%\n",
        m.total as f64 / GB,
        m.avail as f64 / GB,
        m.load
    ));
    let (df, dt) = disk_c();
    out.push_str(&format!(
        "disk: free={:.1} GB total={:.1} GB\n",
        df as f64 / GB,
        dt as f64 / GB
    ));
    out.push_str(&format!("cpu: {}\n", cpu_name()));

    let samples = load_csv(&base_dir().join("battery-log.csv"));
    let events = ScreenEvents::load(base_dir().join("screen-events.csv")).snapshot();
    let sessions = compute_sessions(&samples, &events);
    out.push_str(&format!(
        "log: {} samples, {} screen events, {} sessions\n",
        samples.len(),
        events.len(),
        sessions.len()
    ));
    if let Some(s) = sessions.last() {
        out.push_str(&format!(
            "last session: {:.0}% -> {:.0}% in {}s, avg {:.2} W, screen on {}s, active={}\n",
            s.start_pct, s.end_pct, s.duration(), s.avg_w, s.screen_on, s.active
        ));
    }
    for c in default_categories() {
        let (sz, n) = cat_size(&c);
        out.push_str(&format!(
            "category: {} = {} ({} files)\n",
            c.name,
            fmt_bytes(sz),
            n
        ));
    }
    let before = read_mem();
    let (ok, tried) = trim_working_sets();
    thread::sleep(Duration::from_millis(400));
    let after = read_mem();
    out.push_str(&format!(
        "trim: {}/{} processes, avail {:.2} -> {:.2} GB\n",
        ok,
        tried,
        before.avail as f64 / GB,
        after.avail as f64 / GB
    ));
    let dir = base_dir();
    let _ = fs::create_dir_all(&dir);
    let _ = fs::write(dir.join("selftest.txt"), out);
}

/// Default window size and position in egui logical points, fitted to the
/// monitor's usable work area (accounting for DPI scaling and taskbar) so the
/// whole window is visible on small, scaled laptop screens.
fn initial_window_geometry() -> ([f32; 2], [f32; 2]) {
    unsafe {
        // Must be DPI-aware before querying the work area / DPI, otherwise
        // Windows virtualizes the values for a 96-DPI process.
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let mut work = RECT::default();
        let ok = SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut work as *mut _ as *mut core::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok();
        if !ok || work.right <= work.left || work.bottom <= work.top {
            return ([820.0, 470.0], [20.0, 20.0]);
        }
        let scale = (GetDpiForSystem().max(96) as f32) / 96.0;
        let work_w = (work.right - work.left) as f32;
        let work_h = (work.bottom - work.top) as f32;
        // Leave a small margin; keep room for the title bar (~40 physical px).
        let inner_w_px = (work_w - 24.0).clamp(640.0 * scale, 1100.0 * scale).min(work_w);
        let inner_h_px = (work_h - 48.0).clamp(440.0 * scale, 740.0 * scale).min(work_h - 24.0);
        let outer_h = inner_h_px + 40.0;
        let x_px = work.left as f32 + ((work_w - inner_w_px) / 2.0).max(0.0);
        let y_px = work.top as f32 + ((work_h - outer_h) / 2.0).max(0.0);
        (
            [inner_w_px / scale, inner_h_px / scale],
            [x_px / scale, y_px / scale],
        )
    }
}

fn main() -> eframe::Result<()> {
    if std::env::args().any(|a| a == "--selftest") {
        run_selftest();
        return Ok(());
    }
    let (size, pos) = initial_window_geometry();
    let start_minimized = std::env::args().any(|a| a == "--minimized");
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size(size)
        .with_position(pos)
        .with_min_inner_size([600.0, 420.0])
        .with_taskbar(false)
        .with_visible(!start_minimized);
    if let Some((rgba, w, h)) = logo_rgba() {
        viewport = viewport.with_icon(std::sync::Arc::new(egui::IconData {
            rgba,
            width: w,
            height: h,
        }));
    }
    // Only one instance logs at a time: a second launch restores the existing
    // window instead of starting a duplicate logger.
    let single_instance = unsafe {
        match CreateMutexW(None, false, w!("Local\\LapCare_SingleInstance")) {
            Ok(handle) => {
                if GetLastError() == ERROR_ALREADY_EXISTS {
                    signal_existing_instance();
                    return Ok(());
                }
                spawn_restore_watcher();
                Some(handle)
            }
            Err(_) => None,
        }
    };
    // Run politely: below-normal priority keeps logging off the foreground's
    // CPU budget so LapCare never competes with the app the user is working in.
    unsafe {
        let _ = SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS);
    }
    spawn_tray_icon();
    let options = eframe::NativeOptions {
        viewport,
        multisampling: 0,
        depth_buffer: 0,
        stencil_buffer: 0,
        ..Default::default()
    };
    let result = eframe::run_native(
        "LapCare",
        options,
        Box::new(|cc| Ok(Box::new(App::new(cc)))),
    );
    drop(single_instance);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(ts: i64, percent: f32, charging: bool) -> BatterySample {
        BatterySample {
            ts,
            percent,
            charging,
            ..Default::default()
        }
    }

    #[test]
    fn charging_session_tracks_start_end_and_duration() {
        let v = vec![
            sample(0, 50.0, false),
            sample(15, 50.0, true),
            sample(30, 51.0, true),
            sample(45, 52.0, true),
            sample(60, 52.0, false),
        ];
        let cs = compute_charging_sessions(&v);
        assert_eq!(cs.len(), 1);
        assert_eq!(cs[0].start_ts, 15);
        assert_eq!(cs[0].end_ts, 45);
        assert_eq!(cs[0].duration(), 30);
        assert!(!cs[0].active);
        assert_eq!(cs[0].start_pct.round() as i32, 50);
        assert_eq!(cs[0].end_pct.round() as i32, 52);
    }

    #[test]
    fn ongoing_charging_session_stays_active() {
        let cs = compute_charging_sessions(&[sample(0, 40.0, true), sample(15, 41.0, true)]);
        assert_eq!(cs.len(), 1);
        assert!(cs[0].active);
        assert_eq!(cs[0].end_ts, 15);
    }

    #[test]
    fn separate_sessions_when_unplugged_between_charges() {
        let v = vec![
            sample(0, 40.0, true),
            sample(15, 45.0, true),
            sample(30, 45.0, false),
            sample(45, 44.0, false),
            sample(60, 44.0, true),
            sample(75, 46.0, true),
        ];
        let cs = compute_charging_sessions(&v);
        assert_eq!(cs.len(), 2);
        assert!(!cs[0].active);
        assert_eq!(cs[0].duration(), 15);
        assert!(cs[1].active);
        assert_eq!(cs[1].start_ts, 60);
    }

    #[test]
    fn session_resets_on_screen_on_edge_and_after_suspend() {
        let s1 = Duration::from_secs(1);
        assert!(!should_reset_session(1, 1, s1)); // still on
        assert!(!should_reset_session(1, 0, s1)); // turned off: keep last session frozen
        assert!(!should_reset_session(0, 0, s1)); // still off
        assert!(should_reset_session(0, 1, s1)); // turned back on: new session
        assert!(should_reset_session(0, 2, s1)); // dimmed counts as on
        assert!(should_reset_session(1, 1, Duration::from_secs(3600))); // was suspended
        assert!(should_reset_session(2, 1, Duration::from_secs(60))); // was suspended
    }

    fn discharging(ts: i64, percent: f32) -> BatterySample {
        BatterySample {
            ts,
            percent,
            discharging: true,
            rate_mw: 6000,
            ..Default::default()
        }
    }

    #[test]
    fn discharge_sessions_split_on_suspend_gap() {
        // Two awake bursts separated by a long suspend gap must stay separate;
        // durations/screen-on must not count the gap (sleep) time.
        let v = vec![
            discharging(0, 90.0),
            discharging(300, 89.0),
            discharging(600, 88.0),
            discharging(5000, 80.0),
            discharging(5300, 79.0),
            discharging(5600, 78.0),
        ];
        let ss = compute_sessions(&v, &[(0, 1)]);
        assert_eq!(ss.len(), 2);
        assert_eq!(ss[0].duration(), 600);
        assert_eq!(ss[0].screen_on, 600);
        assert!(!ss[0].active);
        assert_eq!(ss[1].duration(), 600);
        assert!(ss[1].active);
    }

    #[test]
    fn discharge_screen_on_counts_only_on_samples() {        // Screen off for the first interval, on for the second.
        let v = vec![
            discharging(0, 90.0),
            discharging(300, 89.0),
            discharging(600, 88.0),
        ];
        let ss = compute_sessions(&v, &[(0, 0), (300, 1)]);
        assert_eq!(ss.len(), 1);
        assert_eq!(ss[0].duration(), 600);
        assert_eq!(ss[0].screen_on, 300);
    }

    #[test]
    fn process_sampling_sees_running_processes() {
        // Hog finder relies on this enumeration; it must find processes (at
        // minimum the test host and explorer) with sane CPU/working-set data.
        let snap = sample_processes();
        assert!(!snap.is_empty());
        assert!(snap.values().all(|(_, cpu, ws)| *cpu >= 0.0 && *ws >= 0.0));
        assert!(snap.values().any(|(n, _, _)| !n.is_empty()));
    }

    #[test]
    fn usage_aggregation_sums_last_week_only() {
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        let old = (chrono::Local::now().date_naive() - chrono::TimeDelta::days(30))
            .format("%Y-%m-%d")
            .to_string();
        let path = std::env::temp_dir().join("lapcare_usage_test.csv");
        std::fs::write(
            &path,
            format!(
                "date,app,seconds\n{today},brave,600\n{old},brave,99999\n{today},Code,300\n"
            ),
        )
        .unwrap();
        let agg = aggregate_usage(&path, 7);
        let _ = std::fs::remove_file(&path);
        assert_eq!(agg.len(), 2);
        assert_eq!(agg[0].0, "brave");
        assert_eq!(agg[0].1, 600); // old row excluded
        assert_eq!(agg[1].0, "Code");
        assert_eq!(agg[1].1, 300);
    }
}