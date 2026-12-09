package ferro_ui

// Opt-in timing marks for scripts/perf.ps1. With FERRO_PERF_LOG unset this is one environment lookup at startup.

import "core:fmt"
import "core:os"
import win "core:sys/windows"

perf_path: string
perf_seen_config: bool
perf_seen_instances: bool
perf_seen_accounts: bool
perf_first_present: bool
perf_home_drawn: bool

perf_init :: proc() {
	path, ok := os.lookup_env("FERRO_PERF_LOG", context.allocator)
	if ok {
		perf_path = path
	}
}

// System time as a FILETIME (100 ns ticks); perf marks and the update restart time use the same clock.
filetime_now :: proc() -> u64 {
	ft: win.FILETIME
	win.GetSystemTimePreciseAsFileTime(&ft)
	return u64(ft.dwLowDateTime) | u64(ft.dwHighDateTime) << 32
}

perf_event :: proc(name: string) {
	if perf_path == "" {
		return
	}
	f, err := os.open(perf_path, {.Write, .Create, .Append}, os.Permissions_Default_File)
	if err != nil {
		return
	}
	os.write_string(f, fmt.tprintf("%s %d\n", name, filetime_now()))
	os.close(f)
}

perf_core_event :: proc(kind: string) {
	switch kind {
	case "config": perf_seen_config = true
	case "instances": perf_seen_instances = true
	case "accounts": perf_seen_accounts = true
	}
}

perf_font_baked :: proc(size: int) {
	perf_event(fmt.tprintf("font_atlas_%d", size))
}

// Called after every presented frame. "home_drawn" means the first Home frame after the startup instance,
// account and config events, with every icon requested so far either loaded or failed.
perf_presented :: proc() {
	if !perf_first_present {
		perf_first_present = true
		perf_event("first_present")
	}
	if !perf_home_drawn && app.page == .Home && perf_seen_config && perf_seen_instances && perf_seen_accounts && len(app.icons.pending) == 0 && len(app.icons.queue) == 0 {
		perf_home_drawn = true
		perf_event("home_drawn")
	}
}
