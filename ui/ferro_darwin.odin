package ferro_ui

// macOS FFI wake seam. The core's ferro_wait_handle is the read end of a pipe (as a rawptr-cast fd)
// the core writes one byte to whenever it queues an event. Windows waits on the handle in
// MsgWaitForMultipleObjects; macOS has no waitable event objects in its runloop, so this bridge
// thread blocks on read() and rings the doorbell — the same coalesced ApplicationDefined event
// every other wake source uses. One byte per wake, drained here; the pipe never fills up.

import posix "core:sys/posix"
import "core:thread"

core_wake_start :: proc() {
	if app.core.wait == nil {
		return
	}
	thread.create_and_start(core_wake_bridge, self_cleanup = true, name = "ferro-core-wake")
}

core_wake_bridge :: proc() {
	fd := posix.FD(uintptr(app.core.wait))
	buf: [64]u8
	for {
		n := posix.read(fd, &buf[0], len(buf))
		if n <= 0 {
			return // core closed the pipe while shutting down
		}
		ring_doorbell()
	}
}
