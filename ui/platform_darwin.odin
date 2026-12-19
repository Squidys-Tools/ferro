package ferro_ui

// Small platform services the shared UI code calls, macOS implementation; the interface is defined
// by usage and every proc here mirrors one in platform_windows.odin. Includes the file dialogs and
// the timer registry, which on Windows live in main_windows.odin but are services rather than
// windowing on macOS (timers are main-loop deadlines, not messages).

import "base:runtime"
import "core:fmt"
import "core:os"
import "core:path/filepath"
import "core:strings"
import "core:sync"
import "core:time"
import "core:thread"
import "core:sys/kqueue"
import posix "core:sys/posix"
import ObjC "core:sys/darwin/ObjectiveC"
import NS "vendor:darwin/AppKit"

// macOS has no window title-bar theming: the top bar IS the chrome, so there is nothing to apply.
apply_title_bar :: proc() {
}

// OS-level animation setting. macOS has no "show animations" switch; nothing disables transitions.
motion_allowed :: proc() -> bool {
	return true
}

// ---------------------------------------------------------------------------------------------------------------
// Timers: a deadline registry the runloop polls. ui_timer_set arms `id` to fire `timer_fired(id)` after
// ms milliseconds. Entries repeat until killed (Windows' one-shot behaviour comes from timer_fired
// killing non-repeating ids, which unschedules them here too).

Timer_Entry :: struct {
	interval_ms: u32,
	deadline:    time.Tick,
}

mac_timers: map[u64]Timer_Entry

ui_timer_set :: proc(id: u64, ms: u32) {
	// The registry is process-global, so its backing store must outlive any one caller's context
	// (Odin's test runner reclaims a test's allocator when that test finishes).
	if mac_timers == nil {mac_timers = make(map[u64]Timer_Entry, runtime.heap_allocator())}
	mac_timers[id] = Timer_Entry{ms, time.tick_add(time.tick_now(), time.Duration(ms) * time.Millisecond)}
}

ui_timer_kill :: proc(id: u64) {
	delete_key(&mac_timers, id)
}

// Fires every timer whose deadline passed; repeating entries are re-armed first, so timer_fired's
// kill of one-shot ids is what stops them (and never fires them twice in a row).
ui_timer_poll :: proc() {
	now := time.tick_now()
	fired := make([dynamic]u64, context.temp_allocator)
	for id, entry in mac_timers {
		if time.tick_diff(entry.deadline, now) >= 0 {
			append(&fired, id)
		}
	}
	for id in fired {
		entry := mac_timers[id]
		mac_timers[id] = Timer_Entry{entry.interval_ms, time.tick_add(now, time.Duration(entry.interval_ms) * time.Millisecond)}
		timer_fired(id)
	}
}

// Milliseconds until the nearest deadline, for the blocking wait; ok = false means no timers.
ui_timer_soonest :: proc() -> (ms: f64, ok: bool) {
	now := time.tick_now()
	best := time.Duration(0)
	found := false
	for _, entry in mac_timers {
		remaining := time.tick_diff(now, entry.deadline)
		if remaining < 0 {
			remaining = 0
		}
		if !found || remaining < best {
			best = remaining
			found = true
		}
	}
	return time.duration_milliseconds(best), found
}

// ---------------------------------------------------------------------------------------------------------------
// Window commands behind the top bar's chrome buttons and the update handoff.

platform_window_command :: proc(cmd: Window_Command) {
	if app.hwnd == nil {return}
	window := darwin_window()
	#partial switch cmd {
	case .Minimize: window->performMiniaturize(nil)
	case .Maximize: window->performZoom(nil)
	case .Restore:  window->performZoom(nil) // zoom toggles: the same click restores a zoomed window
	case .Close:    window->performClose(nil)
	}
}

platform_window_zoomed :: proc() -> bool {
	if app.hwnd == nil {return false}
	return darwin_window()->isZoomed()
}

// Hides the window and closes it immediately; the update restart uses this to vanish without a visible gap.
platform_window_close_now :: proc() {
	if app.hwnd == nil {return}
	darwin_window()->orderOut(nil)
	should_quit = true
	ring_doorbell()
}

// Window position, size and zoom state for the update handoff. macOS frames are bottom-left origin,
// but the values only ever round-trip through platform_window_set_placement, so no conversion is needed.
platform_window_placement :: proc() -> (x, y, w, h: i32, maximized: bool, ok: bool) {
	if app.hwnd == nil {
		return 0, 0, 0, 0, false, false
	}
	f := darwin_window()->frame()
	return i32(f.origin.x), i32(f.origin.y), i32(f.size.width), i32(f.size.height), darwin_window()->isZoomed(), true
}

platform_window_set_placement :: proc(x, y, w, h: i32) {
	if app.hwnd == nil {return}
	darwin_window()->setFrame_display(NS.Rect{{f64(x), f64(y)}, {f64(w), f64(h)}}, false)
}

// ---------------------------------------------------------------------------------------------------------------
// Game mode hooks: while the game runs the window is ordered out and re-shown by the shared shell.

platform_game_mode_enter :: proc() {
	if app.hwnd != nil {
		darwin_window()->orderOut(nil)
	}
	// No working-set trim equivalent that matters here; memory pressure handling is the system's job.
}

// Called by the shared leave_game_mode once the GPU device and fonts are back.
platform_game_mode_show :: proc() {
	if app.hwnd == nil {return}
	window := darwin_window()
	bounds := main_view->bounds()
	scale := f32(window->backingScaleFactor())
	gfx_resize(&app.gfx, u32(bounds.size.width * f64(scale) + 0.5), u32(bounds.size.height * f64(scale) + 0.5))
	window->makeKeyAndOrderFront(nil)
	NS.Application.sharedApplication()->activateIgnoringOtherApps(true)
}

// ---------------------------------------------------------------------------------------------------------------
// File dialogs. The interface is Windows-shaped (double-NUL filter strings with a `*.ext` pattern in
// parens); the macOS side parses the extensions out of that format and offers them to the panels.

// Modpacks to import: Modrinth .mrpack files and CurseForge .zip exports (manifest.json + overrides).
MODPACK_FILTER :: "Modpacks (*.mrpack, *.zip)\x00*.mrpack;*.zip\x00Modrinth modpack (*.mrpack)\x00*.mrpack\x00CurseForge modpack (*.zip)\x00*.zip\x00"

// Extracts the unique lowercase extensions out of a Windows-style filter string ("*.mrpack;*.zip").
dialog_extensions :: proc(filter: string) -> [dynamic]string {
	exts := make([dynamic]string, context.temp_allocator)
	parts := strings.split(filter, "\x00", context.temp_allocator)
	for part in parts {
		if !strings.has_prefix(part, "*.") {
			continue
		}
		for piece in strings.split(part[1:], ";", context.temp_allocator) {
			ext := strings.to_lower(strings.trim_prefix(strings.trim_space(piece), "*."), context.temp_allocator)
			if ext == "" {
				continue
			}
			seen := false
			for e in exts {
				if e == ext {seen = true; break}
			}
			if !seen {
				append(&exts, strings.clone(ext))
			}
		}
	}
	return exts
}

// Runtime Odin string as an autoreleased NSString (NS.AT only accepts compile-time constants).
ns_str :: proc(s: string) -> ^NS.String {
	return NS.String.alloc()->initWithOdinString(s)->autorelease()
}

extensions_array :: proc(exts: []string) -> ^NS.Array {
	objects := make([]ObjC.id, len(exts), context.temp_allocator)
	for ext, i in exts {
		objects[i] = cast(ObjC.id)ns_str(ext)
	}
	return NS.Array.alloc()->initWithObjects_count(raw_data(objects), NS.UInteger(len(exts)))
}

file_dialog :: proc(save: bool, default_name := "", filter := "Modrinth modpack (*.mrpack)\x00*.mrpack\x00", ext := "mrpack") -> (path: string, ok: bool) {
	pool := NS.AutoreleasePool.alloc()->init()
	defer pool->drain()
	if save {
		panel := NS.SavePanel.savePanel()
		if default_name != "" {
			panel->setNameFieldStringValue(ns_str(default_name))
		}
		if exts := dialog_extensions(filter); len(exts) > 0 {
			types := extensions_array(exts[:])
			panel->setAllowedFileTypes(types)
			types->release()
		}
		if panel->runModal() != NS.ModalResponseOK {
			ui.active, ui.mouse_down = 0, false
			return "", false
		}
		ui.active, ui.mouse_down = 0, false // the dialog swallows the mouse-up, like on Windows
		url := panel->URL()
		if url == nil {
			return "", false
		}
		p := url->path()
		if p == nil {
			return "", false
		}
		return strings.clone(p->odinString(), context.temp_allocator), true
	}
	panel := NS.OpenPanel.openPanel()
	panel->setCanChooseFiles(true)
	panel->setCanChooseDirectories(false)
	panel->setAllowsMultipleSelection(false)
	if exts := dialog_extensions(filter); len(exts) > 0 {
		types := extensions_array(exts[:])
		panel->setAllowedFileTypes(types)
		types->release()
	}
	if panel->runModal() != NS.ModalResponseOK {
		ui.active, ui.mouse_down = 0, false
		return "", false
	}
	ui.active, ui.mouse_down = 0, false
	urls := panel->URLs()
	if urls == nil || urls->count() == 0 {
		return "", false
	}
	url := cast(^NS.URL)urls->objectAtIndex(0)
	p := url->path()
	if p == nil {
		return "", false
	}
	return strings.clone(p->odinString(), context.temp_allocator), true
}

// Folder picker for importing an instance folder, an instances root, or a launcher root.
folder_dialog :: proc() -> (path: string, ok: bool) {
	pool := NS.AutoreleasePool.alloc()->init()
	defer pool->drain()
	panel := NS.OpenPanel.openPanel()
	panel->setCanChooseFiles(false)
	panel->setCanChooseDirectories(true)
	panel->setAllowsMultipleSelection(false)
	panel->setPrompt(NS.AT("Choose"))
	if panel->runModal() != NS.ModalResponseOK {
		ui.active, ui.mouse_down = 0, false
		return "", false
	}
	ui.active, ui.mouse_down = 0, false
	urls := panel->URLs()
	if urls == nil || urls->count() == 0 {
		return "", false
	}
	url := cast(^NS.URL)urls->objectAtIndex(0)
	p := url->path()
	if p == nil {
		return "", false
	}
	return strings.clone(p->odinString(), context.temp_allocator), true
}

// ---------------------------------------------------------------------------------------------------------------
// Misc

platform_open_path :: proc(path: string) {
	pool := NS.AutoreleasePool.alloc()->init()
	defer pool->drain()
	url: ^NS.URL
	if strings.has_prefix(path, "http://") || strings.has_prefix(path, "https://") {
		// Callers hand this proc both folder paths and web addresses (sign-in fallbacks, CurseForge
		// project pages): fileURLWithPath mangles https://… into a file reference NSWorkspace silently
		// fails to open, so URLs take URLWithString instead.
		url = NS.URL.URLWithString_(ns_str(path))
	} else {
		url = NS.URL.fileURLWithPath_isDirectory(ns_str(path), false)
	}
	if url != nil {
		NS.Workspace.sharedWorkspace()->openURL_(url)
	}
}

platform_copy_file :: proc(src, dst: string) -> bool {
	data, err := os.read_entire_file(src, context.temp_allocator)
	if err != nil {
		return false
	}
	return os.write_entire_file(dst, data) == nil
}

platform_exit :: proc() {
	should_quit = true
	ring_doorbell()
}

// ---------------------------------------------------------------------------------------------------------------
// Theme folder watch. Windows waits on a change-notification handle inside the message loop's wait;
// macOS has no runloop wake handles, so a dedicated thread watches the folder and its files with a
// kqueue vnode filter (zero idle cost — the thread is parked in kevent) and rings the doorbell.
// Files are watched individually because a vnode filter on the directory misses in-place writes.

// Non-zero when the watch thread saw a change and rang the doorbell; the runloop applies it on the
// main thread, where theme_files_changed is safe to call.
theme_changed_wake: u32

// Registers one fd with the vnode filter (edge-triggered, re-arms itself).
theme_watch_register :: proc(kq: kqueue.KQ, fd: posix.FD) -> bool {
	change := [1]kqueue.KEvent{{uintptr(fd), .VNode, {.Add, .Clear}, {vnode = {.Write, .Delete, .Rename, .Extend}}, 0, nil}}
	n, err := kqueue.kevent(kq, change[:], nil, nil)
	return err == .NONE
}

// Opens the themes folder and every regular file in it, and registers them all. Succeeding for zero
// files is fine (the folder alone still reports creations); a folder that doesn't open ends the watch.
theme_watch_register_all :: proc(kq: kqueue.KQ, dir: string, open_fds: ^[dynamic]posix.FD) -> bool {
	for fd in open_fds {
		posix.close(fd)
	}
	clear(open_fds)
	cdir := strings.clone_to_cstring(dir, context.temp_allocator)
	dfd := posix.open(cdir, {})
	if dfd == posix.FD(-1) {
		return false
	}
	append(open_fds, dfd)
	if !theme_watch_register(kq, dfd) {
		return false
	}
	entries, err := os.read_directory_by_path(dir, -1, context.temp_allocator)
	if err != nil {
		return true // folder watched, files unknown yet: next folder change retries
	}
	for entry in entries {
		if entry.type != .Regular {
			continue
		}
		cpath := strings.clone_to_cstring(entry.fullpath, context.temp_allocator)
		fd := posix.open(cpath, {})
		if fd == posix.FD(-1) {
			continue
		}
		append(open_fds, fd)
		theme_watch_register(kq, fd)
	}
	return true
}

theme_watch_thread :: proc(data: rawptr) {
	// The directory string is cloned once for the thread and never freed: the watch lives as long
	// as the process (same lifetime as the Windows change-notification handle).
	watched_dir := string(cast(cstring)data)
	kq, err := kqueue.kqueue()
	if err != .NONE {
		return
	}
	open_fds: [dynamic]posix.FD
	if !theme_watch_register_all(kq, watched_dir, &open_fds) {
		return
	}
	events: [16]kqueue.KEvent
	for {
		n, kerr := kqueue.kevent(kq, nil, events[:], nil)
		if kerr != .NONE || n == 0 {
			continue
		}
		// Editors save in bursts (write temp + rename, or truncate + write): settle briefly, then
		// re-register everything (new files appear, replaced inodes change) and wake once.
		time.sleep(150 * time.Millisecond)
		for n > 0 {
			n, kerr = kqueue.kevent(kq, nil, events[:], &posix.timespec{})
		}
		theme_watch_register_all(kq, watched_dir, &open_fds)
		if sync.atomic_exchange(&theme_changed_wake, 1) == 0 {
			ring_doorbell()
		}
	}
}

theme_watch_started := false

theme_watch_start :: proc() {
	if app.themes_dir == "" || theme_watch_started {
		return
	}
	theme_watch_started = true
	// The watched directory is fixed at start, like the Windows change-notification handle.
	// The directory string crosses to the thread as a clone it reads as a cstring; it is valid
	// because themes_dir is NUL-free (a path) and clone allocations outlive the thread.
	clone := strings.clone_to_cstring(app.themes_dir)
	thread.create_and_start_with_data(rawptr(clone), theme_watch_thread, self_cleanup = true, name = "ferro-theme-watch")
}

// The deadline-poll variant of the theme watch is unused on macOS (the kqueue thread replaced it);
// it stays defined because timer_fired references it for the shared THEME_WATCH_TIMER id.
theme_watch_poll :: proc() {
}
