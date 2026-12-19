package ferro_ui

import "base:runtime"
import "core:testing"

// The timer registry lives across tests, so its backing store must not come from one test's allocator.
@(test)
test_timer_registry_uses_process_allocator :: proc(t: ^testing.T) {
	ui_timer_set(999999, 1000)
	defer ui_timer_kill(999999)

	heap := runtime.heap_allocator()
	testing.expect_value(t, mac_timers.allocator.procedure, heap.procedure)
	testing.expect_value(t, mac_timers.allocator.data, heap.data)
}
