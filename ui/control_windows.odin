package ferro_ui

// Control transport for Windows: the named pipe `\\.\pipe\ferro-ui-<pid>` (local clients only).
// One client at a time, requests answered in order. control_call (shared) hands lines over; replies
// come back through control.reply.

import "core:fmt"
import "core:strings"
import win "core:sys/windows"
import "core:thread"

control_start :: proc() {
	thread.create_and_start(control_serve, self_cleanup = true, name = "ferro-ui-control")
}

control_notify :: proc() {
	win.PostMessageW(app_hwnd(), CONTROL_MESSAGE, 0, 0)
}

// Pipe thread: one client at a time, requests answered in order.
control_serve :: proc() {
	name := win.utf8_to_wstring(fmt.tprintf(`\\.\pipe\ferro-ui-%d`, win.GetCurrentProcessId()))
	for {
		pipe := win.CreateNamedPipeW(name, win.PIPE_ACCESS_DUPLEX, win.PIPE_TYPE_BYTE | win.PIPE_READMODE_BYTE | win.PIPE_WAIT | win.PIPE_REJECT_REMOTE_CLIENTS, 1, 1 << 16, 1 << 16, 0, nil)
		if pipe == win.INVALID_HANDLE_VALUE {
			return
		}
		if win.ConnectNamedPipe(pipe, nil) || win.GetLastError() == win.ERROR_PIPE_CONNECTED {
			control_session(pipe)
		}
		win.DisconnectNamedPipe(pipe)
		win.CloseHandle(pipe)
	}
}

control_session :: proc(pipe: win.HANDLE) {
	pending: [dynamic]u8
	defer delete(pending)
	buf: [4096]u8
	for {
		n: u32
		if !win.ReadFile(pipe, &buf[0], len(buf), &n, nil) || n == 0 {
			return
		}
		append(&pending, ..buf[:n])
		for {
			end := -1
			for b, i in pending {
				if b == '\n' {end = i; break}
			}
			if end < 0 {break}
			line := strings.trim_space(string(pending[:end]))
			reply := control_call(line) if line != "" else ""
			remove_range(&pending, 0, end + 1)
			if reply == "" {continue}
			out := strings.concatenate({reply, "\n"})
			delete(reply)
			written: u32
			ok := win.WriteFile(pipe, raw_data(out), u32(len(out)), &written, nil)
			delete(out)
			if !ok {return}
		}
	}
}
