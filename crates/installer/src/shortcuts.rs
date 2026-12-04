use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use anyhow::{Context, Result, bail};
use windows_sys::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize,
};
use windows_sys::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Programs, KF_FLAG_DEFAULT, SHGetKnownFolderPath, ShellLink,
};
use windows_sys::core::{BOOL, GUID, HRESULT, PCWSTR};

use crate::util::{string_from_wide, wide_path};

const IID_ISHELLLINKW: GUID = GUID::from_u128(0x000214f9_0000_0000_c000_000000000046);
const IID_IPERSISTFILE: GUID = GUID::from_u128(0x0000010b_0000_0000_c000_000000000046);

#[repr(C)]
struct IShellLinkW {
    vtable: *const IShellLinkWVtable,
}

#[repr(C)]
struct IShellLinkWVtable {
    query_interface:
        unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    get_path: usize,
    get_id_list: usize,
    set_id_list: usize,
    get_description: usize,
    set_description: usize,
    get_working_directory: usize,
    set_working_directory: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HRESULT,
    get_arguments: usize,
    set_arguments: usize,
    get_hotkey: usize,
    set_hotkey: usize,
    get_show_cmd: usize,
    set_show_cmd: usize,
    get_icon_location: usize,
    set_icon_location: unsafe extern "system" fn(*mut c_void, PCWSTR, i32) -> HRESULT,
    set_relative_path: usize,
    resolve: usize,
    set_path: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HRESULT,
}

#[repr(C)]
struct IPersistFile {
    vtable: *const IPersistFileVtable,
}

#[repr(C)]
struct IPersistFileVtable {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    get_class_id: usize,
    is_dirty: usize,
    load: usize,
    save: unsafe extern "system" fn(*mut c_void, PCWSTR, BOOL) -> HRESULT,
    save_completed: usize,
    get_cur_file: usize,
}

struct ComInit;

impl ComInit {
    fn new() -> Result<Self> {
        let hr = unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };
        if hr < 0 {
            bail!(
                "couldn't initialize COM for shortcut creation (HRESULT 0x{:08x})",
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

fn check(hr: HRESULT, action: &str) -> Result<()> {
    if hr < 0 {
        bail!("{action} failed (HRESULT 0x{:08x})", hr as u32);
    }
    Ok(())
}

pub fn start_menu_shortcut() -> Result<PathBuf> {
    Ok(known_folder(&FOLDERID_Programs)?
        .join("Ferro")
        .join("Ferro.lnk"))
}

pub fn desktop_shortcut() -> Result<PathBuf> {
    Ok(known_folder(&FOLDERID_Desktop)?.join("Ferro.lnk"))
}

fn known_folder(id: &GUID) -> Result<PathBuf> {
    let mut raw = null_mut();
    let hr = unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT as u32, null_mut(), &mut raw) };
    if hr < 0 {
        bail!(
            "couldn't find a known shell folder (HRESULT 0x{:08x})",
            hr as u32
        );
    }
    let text = unsafe { string_from_wide(raw) };
    unsafe { CoTaskMemFree(raw.cast()) };
    Ok(PathBuf::from(text))
}

pub fn create_shortcuts(target: &Path, desktop: bool) -> Result<()> {
    let start = start_menu_shortcut()?;
    if let Some(parent) = start.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("couldn't create Start menu folder {}", parent.display()))?;
    }
    create_shortcut(&start, target)?;
    if desktop {
        create_shortcut(&desktop_shortcut()?, target)?;
    }
    Ok(())
}

pub fn remove_shortcuts() -> Result<()> {
    let mut errors = Vec::new();
    for path in [start_menu_shortcut(), desktop_shortcut()] {
        match path {
            Ok(path) if path.is_file() => {
                if let Err(error) = std::fs::remove_file(&path) {
                    errors.push(format!("couldn't remove {}: {error:#}", path.display()));
                }
            }
            Err(error) => errors.push(format!("couldn't locate a shortcut folder: {error:#}")),
            _ => {}
        }
    }
    if let Ok(start) = start_menu_shortcut()
        && let Some(parent) = start.parent()
    {
        let _ = std::fs::remove_dir(parent);
    }
    if errors.is_empty() {
        Ok(())
    } else {
        bail!(errors.join("\n"))
    }
}

fn create_shortcut(path: &Path, target: &Path) -> Result<()> {
    let _com = ComInit::new()?;
    let mut object: *mut c_void = null_mut();
    let hr = unsafe {
        CoCreateInstance(
            &ShellLink,
            null_mut(),
            CLSCTX_INPROC_SERVER,
            &IID_ISHELLLINKW,
            &mut object,
        )
    };
    check(hr, "creating the ShellLink object")?;
    let link = object.cast::<IShellLinkW>();
    let link_vtable = unsafe { &*(*link).vtable };

    let result = (|| {
        let exe = wide_path(&target.join("ferro-ui.exe"));
        let working_dir = wide_path(target);
        check(
            unsafe { (link_vtable.set_path)(object, exe.as_ptr()) },
            "setting the shortcut target",
        )?;
        check(
            unsafe { (link_vtable.set_working_directory)(object, working_dir.as_ptr()) },
            "setting the shortcut working directory",
        )?;
        check(
            unsafe { (link_vtable.set_icon_location)(object, exe.as_ptr(), 0) },
            "setting the shortcut icon",
        )?;

        let mut persist_object: *mut c_void = null_mut();
        check(
            unsafe {
                (link_vtable.query_interface)(object, &IID_IPERSISTFILE, &mut persist_object)
            },
            "querying IPersistFile",
        )?;
        let persist = persist_object.cast::<IPersistFile>();
        let persist_vtable = unsafe { &*(*persist).vtable };
        let save_result = {
            let shortcut = wide_path(path);
            check(
                unsafe { (persist_vtable.save)(persist_object, shortcut.as_ptr(), 1) },
                "saving the shortcut",
            )
        };
        unsafe { (persist_vtable.release)(persist_object) };
        save_result
    })();
    unsafe { (link_vtable.release)(object) };
    result
}
