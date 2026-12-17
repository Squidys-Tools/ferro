package ferro_ui

// Small platform services the shared UI code calls, Windows implementation. The interface is defined
// by usage: every proc here also exists in platform_darwin.odin with the same signature and semantics.

import "core:strings"
import win "core:sys/windows"

// The window has no system title bar (the top bar replaces it); the frame border follows the theme.
apply_title_bar :: proc() {
	dark := win.BOOL(true)
	win.DwmSetWindowAttribute(app_hwnd(), 20, &dark, size_of(dark)) // DWMWA_USE_IMMERSIVE_DARK_MODE
	border := colorref(app.theme.colors.border)
	win.DwmSetWindowAttribute(app_hwnd(), 34, &border, size_of(border)) // DWMWA_BORDER_COLOR
}

colorref :: proc(c: Color) -> u32 {
	return u32(c.r * 255) | u32(c.g * 255) << 8 | u32(c.b * 255) << 16
}

// OS-level animation setting (Windows "show animations"); page transitions are skipped when it's off.
motion_allowed :: proc() -> bool {
	enabled: win.BOOL = true
	win.SystemParametersInfoW(0x1042, 0, &enabled, 0) // SPI_GETCLIENTAREAANIMATION
	return bool(enabled)
}

// ---------------------------------------------------------------------------------------------------------------
// Timers. ui_timer_set arms `id` to fire `timer_fired(id)` after ms milliseconds (repeating if re-armed);
// the shared housekeeping decides which ids repeat. Windows uses real WM_TIMER messages.

ui_timer_set :: proc(id: u64, ms: u32) {
	win.SetTimer(app_hwnd(), uintptr(id), ms, nil)
}

ui_timer_kill :: proc(id: u64) {
	win.KillTimer(app_hwnd(), uintptr(id))
}

// ---------------------------------------------------------------------------------------------------------------
// Window commands behind the top bar's chrome buttons and the update handoff.

platform_window_command :: proc(cmd: Window_Command) {
	#partial switch cmd {
	case .Minimize: win.ShowWindow(app_hwnd(), win.SW_MINIMIZE)
	case .Maximize: win.ShowWindow(app_hwnd(), win.SW_MAXIMIZE)
	case .Restore:  win.ShowWindow(app_hwnd(), win.SW_RESTORE)
	case .Close:    win.PostMessageW(app_hwnd(), win.WM_CLOSE, 0, 0)
	}
}

platform_window_zoomed :: proc() -> bool {
	return bool(win.IsZoomed(app_hwnd()))
}

// Hides the window and closes it immediately; the update restart uses this to vanish without a visible gap.
platform_window_close_now :: proc() {
	win.ShowWindow(app_hwnd(), win.SW_HIDE)
	win.DestroyWindow(app_hwnd())
}

// Normal (un-maximised) position, size and maximised state for the update handoff.
platform_window_placement :: proc() -> (x, y, w, h: i32, maximized: bool, ok: bool) {
	wp := win.WINDOWPLACEMENT{length = size_of(win.WINDOWPLACEMENT)}
	if win.GetWindowPlacement(app_hwnd(), &wp) {
		r := wp.rcNormalPosition
		return r.left, r.top, r.right - r.left, r.bottom - r.top, bool(win.IsZoomed(app_hwnd())), true
	}
	return 0, 0, 0, 0, false, false
}

platform_window_set_placement :: proc(x, y, w, h: i32) {
	wp := win.WINDOWPLACEMENT{length = size_of(win.WINDOWPLACEMENT), showCmd = u32(win.SW_HIDE)}
	wp.rcNormalPosition = {x, y, x + w, y + h}
	win.SetWindowPlacement(app_hwnd(), &wp)
}

// ---------------------------------------------------------------------------------------------------------------
// Misc

platform_open_path :: proc(path: string) {
	win.ShellExecuteW(nil, win.L("open"), win.utf8_to_wstring(path, context.temp_allocator), nil, nil, win.SW_SHOWNORMAL)
}

platform_copy_file :: proc(src, dst: string) -> bool {
	return bool(win.CopyFileW(win.utf8_to_wstring(src, context.temp_allocator), win.utf8_to_wstring(dst, context.temp_allocator), false))
}

platform_exit :: proc() {
	win.PostQuitMessage(0)
}

// Windows watches the theme directory itself (see the message loop); there is nothing to poll.
theme_watch_poll :: proc() {
}

// The theme folder watch: one directory change notification handle the message loop waits on.
theme_watch_start :: proc() {
	if app.theme_watch != nil || app.themes_dir == "" {return}
	dir := strings.clone(app.themes_dir, context.temp_allocator)
	app.theme_watch = rawptr(win.FindFirstChangeNotificationW((^u16)(rawptr(win.utf8_to_wstring(dir))), false, win.FILE_NOTIFY_CHANGE_LAST_WRITE | win.FILE_NOTIFY_CHANGE_FILE_NAME))
	if win.HANDLE(app.theme_watch) == win.INVALID_HANDLE_VALUE {app.theme_watch = nil}
}
