package ferro_ui

// Windows stubs for the menu bar and OS-level key event seams: the macOS menu bar
// (menu_darwin.odin) is platform-only, and Windows drives its UI tests through the window
// message hooks it already has (ui-shot.ps1/verify.ps1). The shared control op handlers
// reference these procs on both targets; failing here is exactly what the ops report.

platform_menu_action :: proc(name: string) -> bool {
	return false
}

platform_post_key_event :: proc(key: string, ctrl, shift: bool) -> bool {
	return false
}
