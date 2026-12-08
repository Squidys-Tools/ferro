#![windows_subsystem = "windows"]

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result};
use ferro_installer::args::{self, Args};
use ferro_installer::install::{UPGRADE_JOURNAL_WAIT_MESSAGE, install_now, uninstall_now};
use ferro_installer::paths::{
    choose_install_target, choose_uninstall_target, default_target, same_process_path,
    validate_install_dir,
};
use ferro_installer::registry;
use ferro_installer::ui;
use ferro_installer::util::wide;
use ferro_installer::{payload_entries, version};
use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};

fn main() {
    std::process::exit(real_main());
}

fn real_main() -> i32 {
    match run() {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("ferro setup: {error:#}");
            let silent = std::env::args()
                .skip(1)
                .any(|arg| arg.eq_ignore_ascii_case("/s") || arg.eq_ignore_ascii_case("-s"));
            if !silent {
                error_box(&format!("{error:#}"));
            }
            1
        }
    }
}

fn run() -> Result<()> {
    let raw = std::env::args().skip(1).collect::<Vec<_>>();
    let args = args::parse(&raw).map_err(anyhow::Error::msg)?;
    let current_exe =
        std::env::current_exe().context("couldn't locate the running setup executable")?;
    let registered = registry::registered_install_location();
    let default = default_target()?;

    if args.uninstall {
        let target =
            choose_uninstall_target(args.target.clone(), registered, &current_exe, default);
        let target = validate_install_dir(&target)?;
        if relaunch_uninstaller_copy(&args, &target, &current_exe)? {
            return Ok(());
        }
        if args.silent {
            let mut wait_reported = false;
            let mut progress = |label: &str, _: usize, _: usize| {
                if label == UPGRADE_JOURNAL_WAIT_MESSAGE && !wait_reported {
                    eprintln!("Waiting for antivirus to release installer files...");
                    wait_reported = true;
                }
            };
            uninstall_now(&target, args.delete_data, &mut progress)?;
        } else {
            ui::run_uninstall(target)?;
        }
        if args.copied_uninstaller {
            schedule_copied_uninstaller_cleanup()?;
        }
        return Ok(());
    }

    let target = choose_install_target(args.target.clone(), registered, default);
    let target = validate_install_dir(&target)?;
    if args.silent {
        let payload = payload_entries()?;
        let mut progress = |_: &str, _: usize, _: usize| {};
        let outcome = install_now(
            &payload,
            &target,
            args.desktop_shortcut,
            version(),
            &mut progress,
        )?;
        for warning in &outcome.warnings {
            eprintln!("ferro setup warning: {warning}");
        }
    } else {
        ui::run_install(target)?;
    }
    Ok(())
}

/// Windows locks a running executable. When uninstall.exe starts from the install folder it copies itself to TEMP,
/// exits, and the copy performs the actual removal so the real uninstall.exe can be deleted.
fn relaunch_uninstaller_copy(args: &Args, target: &Path, current_exe: &Path) -> Result<bool> {
    if args.copied_uninstaller || !same_process_path(current_exe, &target.join("uninstall.exe")) {
        return Ok(false);
    }
    let unique = format!(
        "ferro-uninstall-{}-{}.exe",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let temp_dir = std::env::temp_dir();
    let copy = temp_dir.join(unique);
    std::fs::copy(current_exe, &copy)
        .with_context(|| format!("couldn't copy the uninstaller to {}", copy.display()))?;

    let mut command = Command::new(&copy);
    command
        .current_dir(&temp_dir)
        .arg("/uninstall")
        .arg("/copied")
        .arg(format!("/D={}", target.display()));
    if args.silent {
        command.arg("/S");
    }
    if args.delete_data {
        command.arg("/delete-data");
    }
    command
        .spawn()
        .context("couldn't start the temporary uninstaller copy")?;
    Ok(true)
}

fn schedule_copied_uninstaller_cleanup() -> Result<()> {
    use std::os::windows::process::CommandExt;

    let exe = std::env::current_exe().context("couldn't locate the temporary uninstaller")?;
    if !exe
        .file_name()
        .is_some_and(|name| name.to_string_lossy().starts_with("ferro-uninstall-"))
    {
        return Ok(());
    }
    let command = format!("ping 127.0.0.1 -n 2 >nul & del /f /q \"{}\"", exe.display());
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    Command::new("cmd.exe")
        .arg("/C")
        .raw_arg(command)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .context("couldn't schedule temporary uninstaller cleanup")?;
    Ok(())
}

fn error_box(text: &str) {
    let text = wide(text);
    let caption = wide("Ferro Setup");
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            caption.as_ptr(),
            MB_OK | MB_ICONERROR,
        )
    };
}
