package ferro_ui

import "base:runtime"
import "core:strings"
import "core:sync"

// Records commands instead of sending them to ferro.dll, so tests can see what the UI asked the core to do.
fake_sent: [dynamic]string
fake_next: u64
// Only the test that installed the fake records: tests without the dialog lock run on other threads meanwhile.
fake_thread: int

fake_send :: proc "c" (k: rawptr, command: cstring) -> u64 {
	context = runtime.default_context()
	if sync.current_thread_id() != fake_thread {return 0}
	append(&fake_sent, strings.clone_from_cstring(command))
	fake_next += 1
	return 1000 + fake_next
}

with_fake_core :: proc() -> (saved: Core) {
	saved = app.core
	for s in fake_sent {delete(s)}
	clear(&fake_sent)
	fake_thread = sync.current_thread_id()
	app.core.handle = rawptr(uintptr(1))
	app.core.api.send = fake_send
	return
}

restore_core :: proc(saved: Core) {
	app.core = saved
	// fake_send allocates from the heap (it runs without the test's context).
	context.allocator = runtime.heap_allocator()
	for s in fake_sent {delete(s)}
	delete(fake_sent)
	fake_sent = nil
}

// Commands with this op recorded so far. Tests that don't take the dialog lock may send unrelated commands meanwhile.
sent :: proc(op: string) -> (n: int, last: string) {
	needle := strings.concatenate({`"op":"`, op, `"`}, context.temp_allocator)
	for c in fake_sent {
		if strings.contains(c, needle) {n += 1; last = c}
	}
	return
}

sent_count :: proc(op: string) -> int {
	n, _ := sent(op)
	return n
}
