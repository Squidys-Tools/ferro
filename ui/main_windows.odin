package ferro_ui

// Win32 windowing: the window procedure, message loop, tray icon, file dialogs, chrome hit-testing and
// everything else that is genuinely Windows-only. The shared app state lives in app.odin; small platform
// services used by shared code are in platform_windows.odin.

import "base:runtime"
import "core:strings"
import win "core:sys/windows"

TRAY_MESSAGE :: win.WM_APP + 1
DROP_TEST_MESSAGE :: win.WM_APP + 2
CONTROL_MESSAGE :: win.WM_APP + 3
WVR_VALIDRECTS :: 0x0400

// Shown under the version in Settings; the label is part of the platform because the port targets one OS each.
PLATFORM_LABEL :: "Windows"

app_hwnd :: proc() -> win.HWND {
	return win.HWND(app.hwnd)
}

gfx_target :: proc() -> rawptr {
	return app.hwnd
}

// ---------------------------------------------------------------------------------------------------------------
// File dialogs

// Modpacks to import: Modrinth .mrpack files and CurseForge .zip exports (manifest.json + overrides).
MODPACK_FILTER :: "Modpacks (*.mrpack, *.zip)\x00*.mrpack;*.zip\x00Modrinth modpack (*.mrpack)\x00*.mrpack\x00CurseForge modpack (*.zip)\x00*.zip\x00"

file_dialog :: proc(save: bool, default_name := "", filter := "Modrinth modpack (*.mrpack)\x00*.mrpack\x00", ext := "mrpack") -> (path: string, ok: bool) {
	buf: [1024]u16
	if save {
		name := win.utf8_to_utf16(default_name, context.temp_allocator)
		copy(buf[:len(buf) - 1], name)
	}
	filter_w := win.utf8_to_wstring(filter, context.temp_allocator)
	ofn := win.OPENFILENAMEW {
		lStructSize = size_of(win.OPENFILENAMEW),
		hwndOwner   = app_hwnd(),
		lpstrFilter = filter_w,
		lpstrFile   = &buf[0],
		nMaxFile    = len(buf),
		lpstrDefExt = win.utf8_to_wstring(ext, context.temp_allocator),
		Flags       = win.OFN_NOCHANGEDIR | (win.OFN_OVERWRITEPROMPT | win.OFN_PATHMUSTEXIST if save else win.OFN_FILEMUSTEXIST | win.OFN_PATHMUSTEXIST),
	}
	picked := win.GetSaveFileNameW(&ofn) if save else win.GetOpenFileNameW(&ofn)
	// The dialog swallows the mouse-up, so don't leave a widget pressed.
	ui.active, ui.mouse_down = 0, false
	if !picked {
		return "", false
	}
	n := 0
	for n < len(buf) && buf[n] != 0 {n += 1}
	text, err := win.utf16_to_utf8(buf[:n], context.temp_allocator)
	return text, err == nil
}

// Folder picker for importing an instance folder, an instances root, or a launcher root.
folder_dialog :: proc() -> (path: string, ok: bool) {
	display: [1024]u16
	title := win.utf8_to_wstring("Choose a launcher instance or instances folder", context.temp_allocator)
	info := win.BROWSEINFOW {
		hwndOwner = app_hwnd(),
		pszDisplayName = &display[0],
		lpszTitle = title,
		ulFlags = win.BIF_RETURNONLYFSDIRS | win.BIF_NEWDIALOGSTYLE,
	}
	pidl := win.SHBrowseForFolderW(&info)
	// The dialog swallows the mouse-up, so don't leave a widget pressed.
	ui.active, ui.mouse_down = 0, false
	if pidl == nil {return "", false}
	defer win.CoTaskMemFree(pidl)
	buf: [1024]u16
	if !win.SHGetPathFromIDListW(pidl, &buf[0]) {return "", false}
	n := 0
	for n < len(buf) && buf[n] != 0 {n += 1}
	text, err := win.utf16_to_utf8(buf[:n], context.temp_allocator)
	return text, err == nil
}

// ---------------------------------------------------------------------------------------------------------------
// Tray icon and game-mode hooks

app_icon :: proc(instance: win.HINSTANCE, cx, cy: win.INT) -> win.HICON {
	return win.HICON(win.LoadImageW(instance, cstring16(win.MAKEINTRESOURCEW(101)), win.IMAGE_ICON, cx, cy, win.LR_DEFAULTCOLOR | win.LR_SHARED))
}

tray_icon :: proc(add: bool) {
	instance := win.HINSTANCE(win.GetModuleHandleW(nil))
	nid := win.NOTIFYICONDATAW {
		cbSize           = size_of(win.NOTIFYICONDATAW),
		hWnd             = app_hwnd(),
		uID              = 1,
		uFlags           = win.NIF_MESSAGE | win.NIF_ICON | win.NIF_TIP,
		uCallbackMessage = TRAY_MESSAGE,
		hIcon            = app_icon(instance, win.GetSystemMetrics(win.SM_CXSMICON), win.GetSystemMetrics(win.SM_CYSMICON)),
	}
	tip := win.utf8_to_utf16("ferro - game running (click to open)", context.temp_allocator)
	copy(nid.szTip[:len(nid.szTip) - 1], tip)
	win.Shell_NotifyIconW(win.NIM_ADD if add else win.NIM_DELETE, &nid)
}

platform_game_mode_enter :: proc() {
	win.ShowWindow(app_hwnd(), win.SW_HIDE)
	tray_icon(true)
	// Hand the now-unused pages back to Windows right away.
	win.SetProcessWorkingSetSizeEx(win.GetCurrentProcess(), ~uint(0), ~uint(0), 0)
}

// Called by the shared leave_game_mode once the GPU device and fonts are back.
platform_game_mode_show :: proc() {
	tray_icon(false)
	rc: win.RECT
	win.GetClientRect(app_hwnd(), &rc)
	gfx_resize(&app.gfx, u32(rc.right - rc.left), u32(rc.bottom - rc.top))
	win.ShowWindow(app_hwnd(), win.SW_SHOW)
	win.SetForegroundWindow(app_hwnd())
}

// Thickness of the invisible resize frame (also how far a maximised window hangs off-screen).
frame_thickness :: proc(hwnd: win.HWND) -> i32 {
	dpi := win.GetDpiForWindow(hwnd)
	return win.GetSystemMetricsForDpi(win.SM_CYFRAME, dpi) + win.GetSystemMetricsForDpi(win.SM_CXPADDEDBORDER, dpi)
}

// ---------------------------------------------------------------------------------------------------------------
// Window

wnd_proc :: proc "system" (hwnd: win.HWND, msg: win.UINT, wparam: win.WPARAM, lparam: win.LPARAM) -> win.LRESULT {
	context = runtime.default_context()
	switch msg {
	case win.WM_NCCALCSIZE:
		// Keep the side and bottom resize frame but drop the caption; the top bar draws it instead.
		if wparam == 0 {
			break
		}
		params := (^win.NCCALCSIZE_PARAMS)(uintptr(lparam))
		top := params.rgrc[0].top
		win.DefWindowProcW(hwnd, msg, wparam, lparam)
		params.rgrc[0].top = top
		// A maximised window extends past the screen by the frame thickness.
		if win.IsZoomed(hwnd) {params.rgrc[0].top += frame_thickness(hwnd)}
		// Direct3D repaints the whole client area on WM_SIZE, so none of the old bits are worth copying.
		params.rgrc[1] = {}
		params.rgrc[2] = {}
		return WVR_VALIDRECTS
	case win.WM_NCHITTEST:
		hit := win.DefWindowProcW(hwnd, msg, wparam, lparam)
		if hit != win.HTCLIENT {
			return hit
		}
		pt := win.POINT{win.GET_X_LPARAM(lparam), win.GET_Y_LPARAM(lparam)}
		win.ScreenToClient(hwnd, &pt)
		if !win.IsZoomed(hwnd) && pt.y < frame_thickness(hwnd) {
			rc: win.RECT
			win.GetClientRect(hwnd, &rc)
			corner := frame_thickness(hwnd) * 2
			if pt.x < corner {return win.HTTOPLEFT}
			if pt.x > rc.right - corner {return win.HTTOPRIGHT}
			return win.HTTOP
		}
		p := [2]f32{f32(pt.x), f32(pt.y)}
		if p.y < app.topbar_h && !app.game_mode {
			for r in app.chrome_hot {
				if contains(r, p) {return win.HTCLIENT}
			}
			return win.HTCAPTION
		}
		return win.HTCLIENT
	case win.WM_GETMINMAXINFO:
		info := (^win.MINMAXINFO)(uintptr(lparam))
		info.ptMinTrackSize = {i32(900 * ui.scale), i32(620 * ui.scale)}
		return 0
	case win.WM_SIZE:
		width, height := u32(win.LOWORD(lparam)), u32(win.HIWORD(lparam))
		gfx_resize(&app.gfx, width, height)
		if width != 0 && height != 0 {
			app.dirty = true
			if app.gfx.rtv != nil {
				app.dirty = false
				frame(0) // keep painting during interactive resize without waiting for a vblank
			}
		}
		return 0
	case win.WM_MOUSEMOVE:
		ui.mouse = {f32(win.GET_X_LPARAM(lparam)), f32(win.GET_Y_LPARAM(lparam))}
		app.dirty = true
		// Ask for WM_MOUSELEAVE so hover states clear when the pointer leaves the window. Only while the real
		// pointer is over us: otherwise Windows reports a leave straight away, undoing synthetic input.
		cursor: win.POINT
		if !app.tracking_mouse && win.GetCursorPos(&cursor) && win.WindowFromPoint(cursor) == hwnd {
			tme := win.TRACKMOUSEEVENT{cbSize = size_of(win.TRACKMOUSEEVENT), dwFlags = win.TME_LEAVE, hwndTrack = hwnd}
			app.tracking_mouse = bool(win.TrackMouseEvent(&tme))
		}
	case win.WM_MOUSELEAVE:
		app.tracking_mouse = false
		if !ui.mouse_down {ui.mouse = {-1e6, -1e6}}
		app.dirty = true
	case win.WM_DROPFILES:
		on_wm_dropfiles(win.HDROP(wparam))
		return 0
	case CONTROL_MESSAGE:
		control_receive()
		return 0
	case DROP_TEST_MESSAGE:
		run_drop_test_hook()
		return 0
	case win.WM_TIMER:
		timer_fired(u64(wparam))
		return 0
	case win.WM_LBUTTONDOWN, win.WM_LBUTTONDBLCLK:
		win.SetCapture(hwnd)
		ui.mouse_down, ui.mouse_pressed = true, true
		ui.focus_visible = false
		ui.double = msg == win.WM_LBUTTONDBLCLK
		app.dirty = true
	case win.WM_LBUTTONUP:
		win.ReleaseCapture()
		ui.mouse_down, ui.mouse_released = false, true
		app.dirty = true
	case win.WM_MOUSEWHEEL:
		ui.wheel += f32(win.GET_WHEEL_DELTA_WPARAM(wparam)) / win.WHEEL_DELTA
		app.dirty = true
		return 0
	case win.WM_KILLFOCUS:
		keyboard_focus_lost()
		return 0
	case win.WM_ACTIVATE:
		if win.LOWORD(wparam) == win.WA_INACTIVE {
			keyboard_focus_lost()
			return 0
		}
	case win.WM_CHAR:
		append(&ui.typed, rune(wparam))
		app.dirty = true
	case win.WM_SETCURSOR:
		if win.LOWORD(lparam) == win.HTCLIENT {
			cursor := win.IDC_ARROW
			switch ui.cursor {
			case .Hand: cursor = win.IDC_HAND
			case .Text: cursor = win.IDC_IBEAM
			case .Arrow:
			}
			win.SetCursor(win.LoadCursorA(nil, cursor))
			return 1
		}
	case win.WM_DPICHANGED:
		ui.scale = f32(win.HIWORD(wparam)) / 96
		suggested := (^win.RECT)(uintptr(lparam))
		win.SetWindowPos(hwnd, nil, suggested.left, suggested.top, suggested.right - suggested.left, suggested.bottom - suggested.top, win.SWP_NOZORDER | win.SWP_NOACTIVATE)
		rebake_fonts()
		icons_reset()
		thumbs_reset()
		skin_art_reset()
		app.dirty = true
		return 0
	case win.WM_SYSKEYDOWN:
		keyboard_key(u32(wparam), true)
		// Ctrl+Alt+A always gets back to the built-in theme, whatever a custom theme did.
		if wparam == 'A' && (ui.ctrl_down || win.GetKeyState(win.VK_CONTROL) < 0) {
			choose_theme(DEFAULT_THEME_ID)
			return 0
		}
	case win.WM_KEYDOWN:
		keyboard_key(u32(wparam), true)
	case win.WM_KEYUP, win.WM_SYSKEYUP:
		keyboard_key(u32(wparam), false)
	case TRAY_MESSAGE:
		switch win.LOWORD(lparam) {
		case win.WM_LBUTTONUP, win.WM_LBUTTONDBLCLK, win.WM_RBUTTONUP:
			leave_game_mode()
		}
		return 0
	case win.WM_ERASEBKGND:
		return 1
	case win.WM_PAINT:
		// The swapchain owns the pixels, so paint messages only validate the region; every real state change
		// already marks the next frame dirty.
		ps: win.PAINTSTRUCT
		win.BeginPaint(hwnd, &ps)
		win.EndPaint(hwnd, &ps)
		return 0
	case win.WM_DESTROY:
		if app.game_mode {tray_icon(false)}
		win.PostQuitMessage(0)
		return 0
	}
	return win.DefWindowProcW(hwnd, msg, wparam, lparam)
}

main :: proc() {
	update_probe()
	perf_init()
	perf_event("main")
	win.SetProcessDpiAwarenessContext(win.DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
	instance := win.HINSTANCE(win.GetModuleHandleW(nil))
	class_name: cstring16 = "FerroWindow"
	wc := win.WNDCLASSEXW {
		cbSize        = size_of(win.WNDCLASSEXW),
		style         = win.CS_HREDRAW | win.CS_VREDRAW | win.CS_DBLCLKS,
		lpfnWndProc   = wnd_proc,
		hInstance     = instance,
		hIcon         = app_icon(instance, win.GetSystemMetrics(win.SM_CXICON), win.GetSystemMetrics(win.SM_CYICON)),
		hCursor       = win.LoadCursorA(nil, win.IDC_ARROW),
		lpszClassName = class_name,
		hIconSm       = app_icon(instance, win.GetSystemMetrics(win.SM_CXSMICON), win.GetSystemMetrics(win.SM_CYSMICON)),
	}
	win.RegisterClassExW(&wc)
	hwnd := win.CreateWindowExW(0, class_name, win.L("ferro"), win.WS_OVERLAPPEDWINDOW, win.CW_USEDEFAULT, win.CW_USEDEFAULT, 1100, 720, nil, nil, instance, nil)
	app.hwnd = rawptr(hwnd)
	perf_event("window_created")
	win.DragAcceptFiles(hwnd, true)
	control_start()
	ui.scale = f32(win.GetDpiForWindow(hwnd)) / 96
	ui.clip = NO_CLIP_RECT
	// SWP_FRAMECHANGED makes Windows ask WM_NCCALCSIZE again, which removes the system title bar.
	win.SetWindowPos(hwnd, nil, 0, 0, i32(1200 * ui.scale), i32(800 * ui.scale), win.SWP_NOMOVE | win.SWP_NOZORDER | win.SWP_FRAMECHANGED)

	if !gfx_init(&app.gfx, app.hwnd) {
		win.MessageBoxW(nil, win.L("Direct3D 11 initialisation failed."), win.L("ferro"), win.MB_ICONERROR)
		return
	}
	perf_event("gfx_ready")
	app.motion = motion_allowed()
	app.theme = default_theme()
	replace(&app.theme_file, DEFAULT_THEME_ID)
	rebake_fonts()
	perf_event("fonts_ready")
	icons_reset()
	thumbs_reset()
	skin_art_reset()
	apply_title_bar()
	update_handoff_load()

	app.export_configs = true
	app.export_local = true
	if err, ok := core_open(&app.core); ok {
		refresh_all()
	} else {
		app.core_error = err
	}
	perf_event("core_started")
	if app.core.api.version != nil {
		replace(&app.version, strings.clone_from_cstring(app.core.api.version()))
	}

	app.dirty = true
	show := win.SW_SHOWDEFAULT
	if app.update.handoff_clicked != 0 {show = win.SW_SHOWMAXIMIZED if app.update.show_maximized else win.SW_SHOWNORMAL}
	win.ShowWindow(hwnd, show)
	// Idle costs nothing: the loop sleeps until input, a core event or a theme file change.
	for {
		msg: win.MSG
		for win.PeekMessageW(&msg, nil, 0, 0, win.PM_REMOVE) {
			if msg.message == win.WM_QUIT {
				core_close(&app.core)
				return
			}
			win.TranslateMessage(&msg)
			win.DispatchMessageW(&msg)
		}
		for event in core_poll(&app.core) {
			handle_event(event)
			app.dirty = true
		}
		if app.dirty && !app.game_mode {
			app.dirty = false
			frame()
			free_all(context.temp_allocator)
			continue
		}
		free_all(context.temp_allocator)
		// The theme folder watch only exists once the core has told us where it is.
		handles: [2]win.HANDLE
		count: u32
		if app.core.wait != nil {handles[count] = win.HANDLE(app.core.wait); count += 1}
		watch_index := count
		if app.theme_watch != nil {handles[count] = win.HANDLE(app.theme_watch); count += 1}
		wait := win.MsgWaitForMultipleObjects(count, &handles[0], false, win.INFINITE, win.QS_ALLINPUT)
		if app.theme_watch != nil && wait == win.WAIT_OBJECT_0 + watch_index {
			win.FindNextChangeNotification(win.HANDLE(app.theme_watch))
			theme_files_changed()
		}
	}
}
