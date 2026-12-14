package ferro_ui

import "base:runtime"
import "core:path/filepath"
import "core:strings"
import win "core:sys/windows"
import "core:time"

App :: struct {
	hwnd:            win.HWND,
	gfx:             Gfx,
	fonts:           Fonts,
	theme:           Theme,
	themes_dir:      string,
	theme_names:     []string,
	theme_watch:     win.HANDLE,
	theme_file:      string,
	core:            Core,
	core_error:      string,
	dirty:           bool,
	page:            Page,
	history:         [dynamic]Page,
	tab:             Tab,
	menu:            Menu,
	menu_anchor:     Rect,
	section:         Section,
	status:          string,
	status_queue:    [dynamic]Queued_Status,
	status_warning:  bool, // the current status toast is a warning (something partly failed), not a success
	status_at:       time.Tick,
	error:           string,
	error_log:       string, // instance whose crash the error toast is about ("View log")
	logs:            Log_View,
	saves:           Saves_View,
	servers:         Servers_View,
	server_name:     Text_Field,
	server_address:  Text_Field,
	thumbs:          Thumbs,
	root_dir:        string,
	version:         string,
	demo:            bool, // the core runs on generated demo data (`ferro demo`)
	curseforge:      bool, // this build (or config) has a CurseForge API key, or runs on demo data
	check_updates:   bool,
	update:          Update_View,
	// window chrome: the top bar doubles as the title bar, except over these rects
	chrome_hot:      [dynamic]Rect,
	topbar_h:        f32,
	tracking_mouse:  bool,
	// instances and accounts
	instances:       [dynamic]Instance,
	instances_store: Store,
	selected:        int,
	pending_select:  string,
	accounts:        [dynamic]Account,
	accounts_store:  Store,
	default_account: string,
	versions:        [dynamic]string,
	versions_store:  Store,
	launch:          Launch,
	// new instance dialog and the instances page
	new_name:        Text_Field,
	version_index:   int,
	loader_index:    int,
	new_step:        int,
	new_type:        New_Type,
	instances_filter: int,
	instances_group: string,
	instances_sort: Instance_Sort,
	instances_search: Text_Field,
	content_search:  Text_Field,
	import_path:     string,
	import_candidates: [dynamic]Import_Candidate,
	import_store:    Store,
	import_request:  u64,
	import_loading:  bool,
	import_extra:    string,
	duplicate_worlds: bool,
	// settings page
	offline_name:    Text_Field,
	skins:           Skins_View,
	skin_art:        Skin_Art,
	skin_name:       Text_Field,
	skin_account:    string,
	device_code:     string,
	device_uri:      string,
	msa_request:     u64,
	msa_cancel:      u64,
	msa:             bool, // this build/config has a Microsoft application id (demo data uses a fake one)
	offline_allowed: bool, // a currently stored Microsoft account has verified Minecraft ownership
	on_launch:       On_Launch,
	config_loaded:   bool,
	// content and Modrinth
	content:         [dynamic]Content_Entry,
	content_store:   Store,
	content_for:     string,
	updates:         [dynamic]Update_Info,
	updates_store:   Store,
	updates_checked: bool,
	modpack_update:  Modpack_Update,
	modpack_store:   Store,
	modpack_checked: bool,
	modpack_for:     string,
	export_configs:  bool,
	export_local:    bool,
	hits:            [dynamic]Hit,
	hits_store:      Store,
	hits_total:      int,
	search_field:    Text_Field,
	browse_kind:     int,
	browse_source:   int, // index into BROWSE_SOURCES
	browse_target:   string,
	search_req:      u64,
	search_key:      string,
	search_loading:  bool,
	op:              Operation,
	op_label:        string,
	op_project:      string,
	op_stage:        string,
	icons:           Icons,
	dialog:          Dialog,
	blocked:         Blocked_Files,
	diag:            Diagnostics_View,
	clean_result:    string,
	form:            Instance_Form,
	// Java runtimes and detected installations
	java_runtimes:   [dynamic]Java_Runtime,
	java_installs:   [dynamic]Java_Install,
	java_store:      Store,
	java_loaded:     bool,
	java_request:    u64,
	// game mode
	game_mode:       bool,
	images:          Images,
	editor:          Editor,
	animation_ms:    int,
	motion:          bool, // Windows "show animations" setting
	transition:      Transition,
}

app: App


TRAY_MESSAGE :: win.WM_APP + 1
WVR_VALIDRECTS :: 0x0400

replace :: proc(dst: ^string, src: string) {
	delete(dst^)
	dst^ = strings.clone(src)
}

// ---------------------------------------------------------------------------------------------------------------
// Theme

// Switches to a theme by id: the built-in `ferro-dark`, or `<themes_dir>/<id>.json`. A file that can't be read
// keeps the current theme (editors often save in several partial writes).
apply_theme :: proc(name: string) -> bool {
	theme: Theme
	if name == "" || name == DEFAULT_THEME_ID {
		theme = default_theme()
	} else {
		path, _ := filepath.join({app.themes_dir, concat({name, ".json"})}, context.temp_allocator)
		loaded, ok := theme_load(path)
		if !ok {
			return false
		}
		theme = loaded
	}
	set_theme(theme)
	id := name if name != "" else DEFAULT_THEME_ID
	if id != app.theme_file {replace(&app.theme_file, id)}
	app.dirty = true
	return true
}

// Swaps in a built theme. Fonts are rebaked only when they changed (the editor rebuilds on every edit).
set_theme :: proc(theme: Theme) {
	fonts_changed := theme.font_family != app.theme.font_family || theme.title_family != app.theme.title_family || theme.mono_family != app.theme.mono_family || theme.font_size != app.theme.font_size || theme.title_size != app.theme.title_size || app.fonts.body.height == 0
	images_changed := false
	for st, slot in theme.slots {
		if st.image != app.theme.slots[slot].image {images_changed = true}
	}
	theme_destroy(&app.theme)
	app.theme = theme
	if fonts_changed {rebake_fonts()}
	if images_changed {images_reset()}
	apply_title_bar()
	app.dirty = true
}

// Applies and remembers a theme the user picked.
choose_theme :: proc(id: string) {
	if apply_theme(id) {
		send(struct {op, theme: string} {"set_config", app.theme_file})
	} else {
		replace(&app.error, concat({"Theme `", id, "` couldn't be read; keeping ", app.theme.name}))
	}
}

// The window has no system title bar (the top bar replaces it); the frame border follows the theme.
apply_title_bar :: proc() {
	dark := win.BOOL(true)
	win.DwmSetWindowAttribute(app.hwnd, 20, &dark, size_of(dark)) // DWMWA_USE_IMMERSIVE_DARK_MODE
	border := colorref(app.theme.colors.border)
	win.DwmSetWindowAttribute(app.hwnd, 34, &border, size_of(border)) // DWMWA_BORDER_COLOR
}

// Thickness of the invisible resize frame (also how far a maximised window hangs off-screen).
frame_thickness :: proc(hwnd: win.HWND) -> i32 {
	dpi := win.GetDpiForWindow(hwnd)
	return win.GetSystemMetricsForDpi(win.SM_CYFRAME, dpi) + win.GetSystemMetricsForDpi(win.SM_CXPADDEDBORDER, dpi)
}

colorref :: proc(c: Color) -> u32 {
	return u32(c.r * 255) | u32(c.g * 255) << 8 | u32(c.b * 255) << 16
}

// Called when the core says where theme files live: list them and watch the folder for edits.
set_themes_dir :: proc(dir: string) {
	if dir == app.themes_dir {
		return
	}
	replace(&app.themes_dir, dir)
	refresh_theme_list()
	if app.theme_watch == nil {
		app.theme_watch = win.FindFirstChangeNotificationW((^u16)(rawptr(win.utf8_to_wstring(dir))), false, win.FILE_NOTIFY_CHANGE_LAST_WRITE | win.FILE_NOTIFY_CHANGE_FILE_NAME)
		if app.theme_watch == win.INVALID_HANDLE_VALUE {app.theme_watch = nil}
	}
}

refresh_theme_list :: proc() {
	for n in app.theme_names {delete(n)}
	delete(app.theme_names)
	app.theme_names = theme_list(app.themes_dir)
}

// Bakes the font atlas and uploads it; the CPU copy is freed straight away since only the GPU needs it.
rebake_fonts :: proc() {
	if app.gfx.device == nil {
		return
	}
	fonts, ok := fonts_bake(app.theme, ui.scale)
	if !ok {
		return
	}
	gfx_set_atlas(&app.gfx, fonts.pixels, u32(fonts.atlas_size), u32(fonts.atlas_size))
	delete(fonts.pixels)
	fonts.pixels = nil
	app.fonts = fonts
	perf_font_baked(fonts.atlas_size)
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
		hwndOwner   = app.hwnd,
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
		hwndOwner = app.hwnd,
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
// Game mode: while the game runs, the launcher gives back its window, GPU device and caches, keeping only the
// core (to notice the game exiting) and a tray icon.

app_icon :: proc(instance: win.HINSTANCE, cx, cy: win.INT) -> win.HICON {
	return win.HICON(win.LoadImageW(instance, cstring16(win.MAKEINTRESOURCEW(101)), win.IMAGE_ICON, cx, cy, win.LR_DEFAULTCOLOR | win.LR_SHARED))
}

tray_icon :: proc(add: bool) {
	instance := win.HINSTANCE(win.GetModuleHandleW(nil))
	nid := win.NOTIFYICONDATAW {
		cbSize           = size_of(win.NOTIFYICONDATAW),
		hWnd             = app.hwnd,
		uID              = 1,
		uFlags           = win.NIF_MESSAGE | win.NIF_ICON | win.NIF_TIP,
		uCallbackMessage = TRAY_MESSAGE,
		hIcon            = app_icon(instance, win.GetSystemMetrics(win.SM_CXSMICON), win.GetSystemMetrics(win.SM_CYSMICON)),
	}
	tip := win.utf8_to_utf16("ferro - game running (click to open)", context.temp_allocator)
	copy(nid.szTip[:len(nid.szTip) - 1], tip)
	win.Shell_NotifyIconW(win.NIM_ADD if add else win.NIM_DELETE, &nid)
}

enter_game_mode :: proc() {
	if app.game_mode {
		return
	}
	app.game_mode = true
	// No frames run while hidden, so a request waiting on one would never be answered.
	if control.stage != .Idle {control_fail("the window was hidden because the game started")}
	win.ShowWindow(app.hwnd, win.SW_HIDE)
	gfx_shutdown(&app.gfx)
	icons_reset()
	thumbs_reset()
	skin_art_reset()
	images_reset()
	tray_icon(true)
	free_all(context.temp_allocator)
	// Hand the now-unused pages back to Windows right away.
	win.SetProcessWorkingSetSizeEx(win.GetCurrentProcess(), ~uint(0), ~uint(0), 0)
}

leave_game_mode :: proc() {
	if !app.game_mode {
		return
	}
	app.game_mode = false
	tray_icon(false)
	if !gfx_init(&app.gfx, app.hwnd) {
		replace(&app.core_error, "Direct3D 11 could not be restarted")
	}
	rc: win.RECT
	win.GetClientRect(app.hwnd, &rc)
	gfx_resize(&app.gfx, u32(rc.right - rc.left), u32(rc.bottom - rc.top))
	rebake_fonts()
	win.ShowWindow(app.hwnd, win.SW_SHOW)
	win.SetForegroundWindow(app.hwnd)
	app.dirty = true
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
		// The status-toast timer fires once; the log poll timer repeats until the Logs tab stops it.
		if wparam != LOG_POLL_TIMER {win.KillTimer(hwnd, uintptr(wparam))}
		advance_status_queue()
		app.dirty = true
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
		keyboard_key(wparam, true)
		// Ctrl+Alt+A always gets back to the built-in theme, whatever a custom theme did.
		if wparam == 'A' && (ui.ctrl_down || win.GetKeyState(win.VK_CONTROL) < 0) {
			choose_theme(DEFAULT_THEME_ID)
			return 0
		}
	case win.WM_KEYDOWN:
		keyboard_key(wparam, true)
	case win.WM_KEYUP, win.WM_SYSKEYUP:
		keyboard_key(wparam, false)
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
	app.hwnd = win.CreateWindowExW(0, class_name, win.L("ferro"), win.WS_OVERLAPPEDWINDOW, win.CW_USEDEFAULT, win.CW_USEDEFAULT, 1100, 720, nil, nil, instance, nil)
	perf_event("window_created")
	win.DragAcceptFiles(app.hwnd, true)
	control_start()
	ui.scale = f32(win.GetDpiForWindow(app.hwnd)) / 96
	ui.clip = NO_CLIP_RECT
	// SWP_FRAMECHANGED makes Windows ask WM_NCCALCSIZE again, which removes the system title bar.
	win.SetWindowPos(app.hwnd, nil, 0, 0, i32(1200 * ui.scale), i32(800 * ui.scale), win.SWP_NOMOVE | win.SWP_NOZORDER | win.SWP_FRAMECHANGED)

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
	win.ShowWindow(app.hwnd, show)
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
		if app.core.wait != nil {handles[count] = app.core.wait; count += 1}
		watch_index := count
		if app.theme_watch != nil {handles[count] = app.theme_watch; count += 1}
		wait := win.MsgWaitForMultipleObjects(count, &handles[0], false, win.INFINITE, win.QS_ALLINPUT)
		if app.theme_watch != nil && wait == win.WAIT_OBJECT_0 + watch_index {
			win.FindNextChangeNotification(app.theme_watch)
			refresh_theme_list()
			if !app.game_mode {apply_theme(strings.clone(app.theme_file, context.temp_allocator))}
		}
	}
}
