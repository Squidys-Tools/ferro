package ferro_ui

// WM_DROPFILES -> paths. The shared drop logic (handle_drop_paths) is in drop.odin.

import win "core:sys/windows"

on_wm_dropfiles :: proc(drop: win.HDROP) {
	count := win.DragQueryFileW(drop, 0xFFFFFFFF, nil, 0)
	paths := make([dynamic]string, context.temp_allocator)
	for i in 0..<count {
		n := win.DragQueryFileW(drop, i, nil, 0)
		if n == 0 {continue}
		buf := make([]u16, int(n) + 1, context.temp_allocator)
		if win.DragQueryFileW(drop, i, &buf[0], n + 1) == 0 {continue}
		path, _ := win.utf16_to_utf8(buf[:n], context.temp_allocator)
		append(&paths, path)
	}
	win.DragFinish(drop)
	handle_drop_paths(paths[:])
}
