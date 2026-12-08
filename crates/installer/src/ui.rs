use std::path::PathBuf;
use std::ptr::{null, null_mut};

use anyhow::{Context, Result, bail};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    COLOR_WINDOW, DEFAULT_GUI_FONT, GetStockObject, UpdateWindow,
};
use windows_sys::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{
    BST_CHECKED, ICC_PROGRESS_CLASS, INITCOMMONCONTROLSEX, InitCommonControlsEx, PBM_SETPOS,
    PBM_SETRANGE32, PROGRESS_CLASSW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows_sys::Win32::UI::Shell::{
    BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS, BROWSEINFOW, SHBrowseForFolderW, SHGetPathFromIDListW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BN_CLICKED, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, BS_PUSHBUTTON,
    CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    ES_AUTOHSCROLL, GWLP_USERDATA, GetMessageW, GetSystemMetrics, GetWindowLongPtrW,
    GetWindowTextW, IDC_ARROW, IsDialogMessageW, LoadCursorW, LoadIconW, MB_ICONERROR, MB_OK, MSG,
    MessageBoxW, PostQuitMessage, RegisterClassExW, SM_CXSCREEN, SM_CYSCREEN, SW_HIDE, SW_SHOW,
    SendMessageW, SetWindowLongPtrW, SetWindowTextW, ShowWindow, TranslateMessage, WM_CLOSE,
    WM_COMMAND, WM_CREATE, WM_DESTROY, WM_SETFONT, WNDCLASSEXW, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};
use windows_sys::core::PCWSTR;

use crate::install::{install_now, uninstall_now};
use crate::paths::validate_install_dir;
use crate::util::{wide, wide_path};
use crate::{payload_entries, version};

const ID_LOCATION: i32 = 101;
const ID_BROWSE: i32 = 102;
const ID_DESKTOP: i32 = 103;
const ID_ACTION: i32 = 104;
const ID_CANCEL: i32 = 105;
const ID_PROGRESS: i32 = 106;
const ID_STATUS: i32 = 107;
const ID_LAUNCH: i32 = 108;
const ID_DELETE_DATA: i32 = 109;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Install,
    Uninstall,
}

struct WindowState {
    mode: Mode,
    target: PathBuf,
    hwnd: HWND,
    location: HWND,
    browse: HWND,
    desktop: HWND,
    action: HWND,
    cancel: HWND,
    progress: HWND,
    status: HWND,
    launch: HWND,
    delete_data: HWND,
    finished: bool,
    installed_target: Option<PathBuf>,
}

pub fn run_install(target: PathBuf) -> Result<()> {
    run_window(Mode::Install, target)
}

pub fn run_uninstall(target: PathBuf) -> Result<()> {
    run_window(Mode::Uninstall, target)
}

struct ComInit;

impl ComInit {
    fn new() -> Result<Self> {
        let hr = unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };
        if hr < 0 {
            bail!(
                "couldn't initialize COM for the installer UI (HRESULT 0x{:08x})",
                hr as u32
            );
        }
        Ok(Self)
    }
}

impl Drop for ComInit {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn run_window(mode: Mode, target: PathBuf) -> Result<()> {
    let _com = ComInit::new()?;
    unsafe {
        let controls = INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_PROGRESS_CLASS,
        };
        InitCommonControlsEx(&controls);

        let instance = GetModuleHandleW(null());
        if instance.is_null() {
            return Err(std::io::Error::last_os_error())
                .context("couldn't get the installer module handle");
        }
        let class_name = wide("FerroSetupWindow");
        let icon = LoadIconW(instance, 101u16 as PCWSTR);
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(window_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: instance,
            hIcon: icon,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: ((COLOR_WINDOW + 1) as usize) as _,
            lpszMenuName: null(),
            lpszClassName: class_name.as_ptr(),
            hIconSm: icon,
        };
        if RegisterClassExW(&class) == 0 {
            return Err(std::io::Error::last_os_error())
                .context("couldn't register the installer window class");
        }

        let state = Box::new(WindowState {
            mode,
            target,
            hwnd: null_mut(),
            location: null_mut(),
            browse: null_mut(),
            desktop: null_mut(),
            action: null_mut(),
            cancel: null_mut(),
            progress: null_mut(),
            status: null_mut(),
            launch: null_mut(),
            delete_data: null_mut(),
            finished: false,
            installed_target: None,
        });
        let state = Box::into_raw(state);
        let title = wide(match mode {
            Mode::Install => "Ferro Setup",
            Mode::Uninstall => "Uninstall Ferro",
        });
        let width = 580;
        let height = 360;
        let x = (GetSystemMetrics(SM_CXSCREEN) - width) / 2;
        let y = (GetSystemMetrics(SM_CYSCREEN) - height) / 3;
        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
            x.max(0),
            y.max(0),
            width,
            height,
            null_mut(),
            null_mut(),
            instance,
            state.cast(),
        );
        if hwnd.is_null() {
            drop(Box::from_raw(state));
            return Err(std::io::Error::last_os_error())
                .context("couldn't create the installer window");
        }

        ShowWindow(hwnd, SW_SHOW);
        UpdateWindow(hwnd);
        let mut message = MSG::default();
        while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
            if IsDialogMessageW(hwnd, &message) == 0 {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
    Ok(())
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_CREATE => {
            let create = unsafe { &*(lparam as *const CREATESTRUCTW) };
            let state = create.lpCreateParams.cast::<WindowState>();
            unsafe {
                (*state).hwnd = hwnd;
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize);
                create_controls(hwnd, state);
            }
            0
        }
        WM_COMMAND => {
            let state = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowState };
            if !state.is_null() {
                let id = (wparam & 0xffff) as i32;
                let notification = ((wparam >> 16) & 0xffff) as u32;
                if notification == BN_CLICKED {
                    unsafe { command_clicked(hwnd, state, id) };
                }
            }
            0
        }
        WM_CLOSE => {
            unsafe { DestroyWindow(hwnd) };
            0
        }
        WM_DESTROY => {
            let state = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowState };
            if !state.is_null() {
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    drop(Box::from_raw(state));
                }
            }
            unsafe { PostQuitMessage(0) };
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

unsafe fn create_controls(hwnd: HWND, state: *mut WindowState) {
    let state_ref = unsafe { &mut *state };
    let install = state_ref.mode == Mode::Install;
    let heading = if install {
        format!("Install Ferro {}", version())
    } else {
        format!("Uninstall Ferro {}", version())
    };
    control(
        hwnd,
        "STATIC",
        &heading,
        visible_style(),
        20,
        16,
        510,
        24,
        0,
    );
    if install {
        control(
            hwnd,
            "STATIC",
            "Install location:",
            visible_style(),
            20,
            52,
            200,
            18,
            0,
        );
        state_ref.location = control(
            hwnd,
            "EDIT",
            "",
            visible_style() | WS_BORDER | WS_TABSTOP | ES_AUTOHSCROLL as u32,
            20,
            74,
            440,
            23,
            ID_LOCATION,
        );
        state_ref.browse = control(
            hwnd,
            "BUTTON",
            "Browse...",
            visible_style() | WS_TABSTOP | BS_PUSHBUTTON as u32,
            468,
            74,
            70,
            23,
            ID_BROWSE,
        );
        state_ref.desktop = control(
            hwnd,
            "BUTTON",
            "Create a desktop shortcut",
            visible_style() | WS_TABSTOP | BS_AUTOCHECKBOX as u32,
            20,
            112,
            260,
            20,
            ID_DESKTOP,
        );
        control(
            hwnd,
            "STATIC",
            "Ferro is installed for the current user only. No administrator rights are required.",
            visible_style(),
            20,
            143,
            510,
            34,
            0,
        );
    } else {
        control(
            hwnd,
            "STATIC",
            "This removes Ferro program files, shortcuts and its Windows Apps entry. Your instances, worlds and settings are kept unless you choose to delete them below.",
            visible_style(),
            20,
            52,
            510,
            52,
            0,
        );
        state_ref.delete_data = control(
            hwnd,
            "BUTTON",
            "Also delete my instances, worlds and settings",
            visible_style() | WS_TABSTOP | BS_AUTOCHECKBOX as u32,
            20,
            112,
            330,
            20,
            ID_DELETE_DATA,
        );
    }

    state_ref.status = control(
        hwnd,
        "STATIC",
        "",
        visible_style(),
        20,
        183,
        510,
        18,
        ID_STATUS,
    );
    state_ref.progress = control(
        hwnd,
        "PROGRESS",
        "",
        visible_style(),
        20,
        207,
        510,
        16,
        ID_PROGRESS,
    );
    state_ref.launch = control(
        hwnd,
        "BUTTON",
        "Launch Ferro when setup finishes",
        visible_style() | WS_TABSTOP | BS_AUTOCHECKBOX as u32,
        20,
        238,
        280,
        20,
        ID_LAUNCH,
    );
    let action_text = if install { "Install" } else { "Uninstall" };
    state_ref.action = control(
        hwnd,
        "BUTTON",
        action_text,
        visible_style() | WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
        330,
        280,
        95,
        26,
        ID_ACTION,
    );
    state_ref.cancel = control(
        hwnd,
        "BUTTON",
        "Cancel",
        visible_style() | WS_TABSTOP | BS_PUSHBUTTON as u32,
        435,
        280,
        95,
        26,
        ID_CANCEL,
    );

    unsafe {
        ShowWindow(state_ref.progress, SW_HIDE);
        ShowWindow(state_ref.launch, SW_HIDE);
        if install {
            let target = wide_path(&state_ref.target);
            SetWindowTextW(state_ref.location, target.as_ptr());
            SendMessageW(state_ref.launch, BM_SETCHECK, BST_CHECKED as usize, 0);
            SetFocus(state_ref.action);
        }
        SendMessageW(state_ref.progress, PBM_SETRANGE32, 0, 100);
    }
}

fn visible_style() -> u32 {
    WS_CHILD | WS_VISIBLE
}

#[allow(clippy::too_many_arguments)]
fn control(
    parent: HWND,
    class: &str,
    text: &str,
    style: u32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    id: i32,
) -> HWND {
    let class_storage;
    let class = if class == "PROGRESS" {
        PROGRESS_CLASSW
    } else {
        class_storage = wide(class);
        class_storage.as_ptr()
    };
    let text = wide(text);
    let instance = unsafe { GetModuleHandleW(null()) };
    let control = unsafe {
        CreateWindowExW(
            0,
            class,
            text.as_ptr(),
            style,
            x,
            y,
            width,
            height,
            parent,
            id as usize as _,
            instance,
            null(),
        )
    };
    if !control.is_null() {
        let font = unsafe { GetStockObject(DEFAULT_GUI_FONT) };
        unsafe { SendMessageW(control, WM_SETFONT, font as usize, 1) };
    }
    control
}

unsafe fn command_clicked(hwnd: HWND, state: *mut WindowState, id: i32) {
    match id {
        ID_BROWSE => unsafe { browse_for_folder(hwnd, state) },
        ID_CANCEL => {
            unsafe { DestroyWindow(hwnd) };
        }
        ID_ACTION => unsafe { action_clicked(hwnd, state) },
        _ => {}
    }
}

unsafe fn action_clicked(hwnd: HWND, state: *mut WindowState) {
    let state_ref = unsafe { &mut *state };
    if state_ref.finished {
        unsafe { finish(hwnd, state) };
    } else if state_ref.mode == Mode::Install {
        unsafe { install_clicked(hwnd, state) };
    } else {
        unsafe { uninstall_clicked(hwnd, state) };
    }
}

unsafe fn install_clicked(hwnd: HWND, state: *mut WindowState) {
    let state_ref = unsafe { &mut *state };
    let target_text = window_text(state_ref.location);
    let target = PathBuf::from(target_text);
    if let Err(error) = validate_install_dir(&target) {
        message(hwnd, &format!("{error:#}"), "Ferro Setup");
        return;
    }
    let desktop = checked(state_ref.desktop);
    set_busy(state, true);
    set_status(state, "Installing Ferro...");
    unsafe {
        ShowWindow(state_ref.progress, SW_SHOW);
    }

    let progress_control = state_ref.progress;
    let status_control = state_ref.status;
    let mut progress = |label: &str, done: usize, total: usize| unsafe {
        if total != 0 {
            SendMessageW(
                progress_control,
                PBM_SETPOS,
                (done * 100).checked_div(total).unwrap_or(0),
                0,
            );
        }
        let text = wide(label);
        SetWindowTextW(status_control, text.as_ptr());
        UpdateWindow(progress_control);
        UpdateWindow(status_control);
    };
    let result = payload_entries()
        .and_then(|payload| install_now(&payload, &target, desktop, version(), &mut progress));
    match result {
        Ok(outcome) => {
            let state_ref = unsafe { &mut *state };
            state_ref.finished = true;
            state_ref.installed_target = Some(outcome.target.clone());
            let text = if outcome.upgraded_from.is_some() {
                "Upgrade complete.".to_string()
            } else {
                "Installation complete.".to_string()
            };
            let text = if outcome.warnings.is_empty() {
                text
            } else {
                format!(
                    "{text} Some temporary installer files are still in use and will be removed by a later setup run."
                )
            };
            set_status(state, &text);
            unsafe {
                SendMessageW(state_ref.progress, PBM_SETPOS, 100, 0);
                SetWindowTextW(state_ref.action, wide("Finish").as_ptr());
                ShowWindow(state_ref.cancel, SW_HIDE);
                ShowWindow(state_ref.launch, SW_SHOW);
                EnableWindow(state_ref.action, 1);
            }
        }
        Err(error) => {
            set_status(state, "Installation failed.");
            unsafe { ShowWindow(state_ref.progress, SW_HIDE) };
            set_busy(state, false);
            message(hwnd, &format!("{error:#}"), "Ferro Setup");
        }
    }
}

unsafe fn uninstall_clicked(hwnd: HWND, state: *mut WindowState) {
    let state_ref = unsafe { &mut *state };
    let target = state_ref.target.clone();
    let delete_data = checked(state_ref.delete_data);
    set_busy(state, true);
    set_status(state, "Uninstalling Ferro...");
    unsafe { ShowWindow(state_ref.progress, SW_SHOW) };

    let progress_control = state_ref.progress;
    let status_control = state_ref.status;
    let mut progress = |label: &str, done: usize, total: usize| unsafe {
        if total != 0 {
            SendMessageW(
                progress_control,
                PBM_SETPOS,
                (done * 100).checked_div(total).unwrap_or(0),
                0,
            );
        }
        let text = wide(label);
        SetWindowTextW(status_control, text.as_ptr());
        UpdateWindow(progress_control);
        UpdateWindow(status_control);
    };
    match uninstall_now(&target, delete_data, &mut progress) {
        Ok(()) => {
            let state_ref = unsafe { &mut *state };
            state_ref.finished = true;
            set_status(state, "Uninstall complete.");
            unsafe {
                SendMessageW(state_ref.progress, PBM_SETPOS, 100, 0);
                SetWindowTextW(state_ref.action, wide("Finish").as_ptr());
                ShowWindow(state_ref.cancel, SW_HIDE);
                ShowWindow(state_ref.delete_data, SW_HIDE);
                EnableWindow(state_ref.action, 1);
            }
        }
        Err(error) => {
            set_status(state, "Uninstall failed.");
            unsafe { ShowWindow(state_ref.progress, SW_HIDE) };
            set_busy(state, false);
            message(hwnd, &format!("{error:#}"), "Uninstall Ferro");
        }
    }
}

unsafe fn finish(hwnd: HWND, state: *mut WindowState) {
    let state_ref = unsafe { &mut *state };
    if state_ref.mode == Mode::Install
        && checked(state_ref.launch)
        && let Some(target) = &state_ref.installed_target
    {
        let exe = target.join("ferro-ui.exe");
        if let Err(error) = std::process::Command::new(&exe).current_dir(target).spawn() {
            message(
                hwnd,
                &format!("Ferro was installed, but couldn't be launched: {error:#}"),
                "Ferro Setup",
            );
            return;
        }
    }
    unsafe { DestroyWindow(hwnd) };
}

fn set_busy(state: *mut WindowState, busy: bool) {
    let state = unsafe { &mut *state };
    let enable = if busy { 0 } else { 1 };
    unsafe {
        EnableWindow(state.action, enable);
        EnableWindow(state.cancel, enable);
        if !state.location.is_null() {
            EnableWindow(state.location, enable);
            EnableWindow(state.browse, enable);
            EnableWindow(state.desktop, enable);
        }
        if !state.delete_data.is_null() {
            EnableWindow(state.delete_data, enable);
        }
    }
}

fn set_status(state: *mut WindowState, text: &str) {
    unsafe {
        let text = wide(text);
        SetWindowTextW((*state).status, text.as_ptr());
    }
}

fn checked(control: HWND) -> bool {
    unsafe { SendMessageW(control, BM_GETCHECK, 0, 0) == BST_CHECKED as isize }
}

fn window_text(control: HWND) -> String {
    let mut buffer = vec![0u16; 1024];
    let len = unsafe { GetWindowTextW(control, buffer.as_mut_ptr(), buffer.len() as i32) };
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buffer[..len as usize])
}

fn message(parent: HWND, text: &str, caption: &str) {
    let text = wide(text);
    let caption = wide(caption);
    unsafe {
        MessageBoxW(
            parent,
            text.as_ptr(),
            caption.as_ptr(),
            MB_OK | MB_ICONERROR,
        )
    };
}

unsafe fn browse_for_folder(hwnd: HWND, state: *mut WindowState) {
    let title = wide("Choose where Ferro should be installed");
    let mut display = vec![0u16; 1024];
    let info = BROWSEINFOW {
        hwndOwner: hwnd,
        pidlRoot: null_mut(),
        pszDisplayName: display.as_mut_ptr(),
        lpszTitle: title.as_ptr(),
        ulFlags: BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE,
        lpfn: None,
        lParam: 0,
        iImage: 0,
    };
    let pidl = unsafe { SHBrowseForFolderW(&info) };
    if pidl.is_null() {
        return;
    }
    let mut path = vec![0u16; 1024];
    if unsafe { SHGetPathFromIDListW(pidl, path.as_mut_ptr()) } != 0 {
        unsafe { SetWindowTextW((*state).location, path.as_ptr()) };
    }
    unsafe { CoTaskMemFree(pidl.cast()) };
}
