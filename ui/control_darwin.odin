package ferro_ui

// Control transport for macOS: a unix domain socket at $TMPDIR/ferro-ui-<pid>.sock (the pid makes
// it unique per instance, like the Windows named pipe; TMPDIR is per-user and cleaned by the system).
// One client at a time, requests answered in order — same shape as control_windows.odin.
// control_call (shared) hands lines over; control_notify rings the main loop's doorbell.
// Every accepted connection is peer-verified per the control contract (crates/cli/tests/ui_harness):
// LOCAL_PEERCRED's uid must match ours, and a non-matching peer is closed before a byte is read.

import "core:c"
import "core:fmt"
import "core:os"
import "core:strings"
import "core:sync"
import posix "core:sys/posix"
import "core:thread"

// Set non-zero by control_notify (which also rings the doorbell); the runloop drains without
// touching the control mutex every iteration.
control_wake: u32

control_notify :: proc() {
	sync.atomic_store(&control_wake, 1)
	ring_doorbell()
}

control_socket_path :: proc(allocator := context.temp_allocator) -> string {
	tmp := os.get_env("TMPDIR", allocator)
	if tmp == "" {
		tmp = "/tmp"
	}
	tmp = strings.trim_suffix(tmp, "/")
	return fmt.tprintf("%s/ferro-ui-%d.sock", tmp, posix.getpid())
}

control_start :: proc() {
	thread.create_and_start(control_serve, self_cleanup = true, name = "ferro-ui-control")
}

// Socket files don't unlink themselves; a process killed mid-listen would otherwise block the next one.
control_stop :: proc() {
	posix.unlink(strings.clone_to_cstring(control_socket_path(), context.temp_allocator))
}

control_serve :: proc() {
	path := control_socket_path(context.allocator)
	defer delete(path)
	cpath := strings.clone_to_cstring(path, context.allocator)
	if len(path) + 1 > 104 { // sockaddr_un.sun_path is 104 bytes on darwin
		return
	}
	posix.unlink(cpath) // a previous instance that died without control_stop leaves the file behind

	listener := posix.socket(.UNIX, .STREAM)
	if listener == posix.FD(-1) {
		return
	}
	addr: posix.sockaddr_un
	addr.sun_family = .UNIX
	copy(addr.sun_path[:], path)
	addr.sun_len = u8(size_of(posix.sockaddr_un))
	if posix.bind(listener, cast(^posix.sockaddr)&addr, posix.socklen_t(size_of(posix.sockaddr_un))) != .OK {
		posix.close(listener)
		return
	}
	if posix.listen(listener, 4) != .OK {
		posix.close(listener)
		return
	}
	for {
		client := posix.accept(listener, nil, nil)
		if client == posix.FD(-1) {
			continue
		}
		if !peer_uid_matches(client) {
			posix.close(client)
			continue
		}
		control_session(client)
		posix.close(client)
	}
}

// LOCAL_PEERCRED fills an xucred: cr_version (u32) then cr_uid at offset 4. SOL_LOCAL is 0 and
// LOCAL_PEERCRED is 1 on darwin — not in the posix bindings' Sock_Option enum, hence the raw casts.
// A failed query refuses the connection: better a broken test harness than an unverified peer.
peer_uid_matches :: proc(client: posix.FD) -> bool {
	LOCAL_PEERCRED :: posix.Sock_Option(0x001)
	SOL_LOCAL :: c.int(0)
	cred: [64]u8
	len := posix.socklen_t(len(cred))
	if posix.getsockopt(client, SOL_LOCAL, LOCAL_PEERCRED, &cred[0], &len) != .OK {
		return false
	}
	uid := u32(cred[4]) | u32(cred[5]) << 8 | u32(cred[6]) << 16 | u32(cred[7]) << 24
	return uid == u32(posix.getuid())
}

control_session :: proc(client: posix.FD) {
	pending: [dynamic]u8
	defer delete(pending)
	buf: [4096]u8
	for {
		n := posix.read(client, &buf[0], len(buf))
		if n <= 0 {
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
			written := posix.write(client, raw_data(out), len(out))
			delete(out)
			if written <= 0 {return}
		}
	}
}
