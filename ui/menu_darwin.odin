package ferro_ui

// The macOS application menu bar, plus the control socket's platform test seams (`menu` and `oskey` ops).
//
// What a macOS menu bar is FOR here (decisions documented in spike/reports/phase3-macos-polish.md):
//   * user-visible platform conformance: About/Hide/Quit/Settings in the application menu, Minimize/Zoom
//     in the Window menu — all zero-cost native objects, no per-frame cost;
//   * the key equivalents. macOS dispatches Cmd+key to a menu item's key equivalent BEFORE the key window's
//     view ever sees it, so a shortcut that only exists in ferro's internal keyboard handling dies in the
//     menu unless a menu item claims it. Items that exist for their keystroke therefore PERFORM the action
//     themselves rather than decorating it: the Edit menu's Paste and the app menu's Settings inject the
//     same ferro key event a real Cmd+V / Ctrl+4 reaching the view would produce, so menu and keyboard can
//     never diverge. Cut/Copy/Select All/Undo are deliberately absent: ferro's text fields are append-only
//     and have no selection or undo model, so those items could only ever sit disabled (see the report).
//   * Quit does NOT call NSApplication terminate:. Termination quits the process synchronously after
//     applicationWillTerminate:, which abandons the manual runloop mid-event and leaves the control socket
//     file behind; instead Quit takes the same path as closing the window (should_quit -> clean loop exit,
//     control_stop and core_close in the epilogue) — matching Windows, where both WM_CLOSE and closing the
//     launcher exit the process without a confirmation, game or no game. External quit requests (Dock menu,
//     AppleScript) do go through terminate:, so applicationShouldTerminate: redirects them onto the same
//     clean path, and applicationWillTerminate: remains as the belt-and-braces cleanup for hard exits.

import "base:intrinsics"
import "base:runtime"
import "core:strings"
import "core:unicode/utf8"
import ObjC "core:sys/darwin/ObjectiveC"
import NS "vendor:darwin/AppKit"

// The shared end of every quit path: the runloop notices should_quit, exits cleanly, and its epilogue
// closes the core and unlinks the control socket. No confirmation anywhere, matching Windows' close.
request_quit :: proc() {
	should_quit = true
	ring_doorbell()
}

// Settings… (Cmd+,) and Paste (Cmd+V) are performed by injecting the ferro key event the same keystroke
// would have produced had it reached the view — the exact meaning of the internal shortcuts, with no
// duplicated action logic. (Cmd+, mirrors Ctrl+4, the shared "Settings" nav shortcut.)
menu_perform_settings :: proc() {
	control_key("4", true, false)
	app.dirty = true
}

menu_perform_paste :: proc() {
	control_key("v", true, false)
	app.dirty = true
}

// Runs one named menu action without the menu bar, for the control socket's "menu" op. The actions are
// the same procs the menu items target, so testing this seam tests the real wiring. Returns false for
// names the menu doesn't have (the op fails the request rather than silently doing nothing).
platform_menu_action :: proc(name: string) -> bool {
	nsapp := NS.Application.sharedApplication()
	switch name {
	case "about":
		nsapp->orderFrontStandardAboutPanel(nil)
	case "settings":
		menu_perform_settings()
	case "paste":
		menu_perform_paste()
	case "hide":
		nsapp->hide(nil)
	case "hide_others":
		nsapp->hideOtherApplications(nil)
	case "unhide_all":
		nsapp->unhideAllApplications(nil)
	case "quit":
		request_quit()
	case "minimize":
		if app.hwnd == nil {return false}
		darwin_window()->performMiniaturize(nil)
	case "zoom":
		if app.hwnd == nil {return false}
		darwin_window()->performZoom(nil)
	case:
		return false
	}
	return true
}

// The NSObject subclass menu items target. One instance lives for the process lifetime.
menu_actions_object: ObjC.id

menu_actions_class :: proc() -> ObjC.Class {
	if cls := ObjC.objc_lookUpClass("FerroMenuActions"); cls != nil {
		return cls
	}
	cls := ObjC.objc_allocateClassPair(intrinsics.objc_find_class("NSObject"), "FerroMenuActions", 0)

	imp_about :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, sender: ObjC.id) {
		context = runtime.default_context()
		platform_menu_action("about")
	}
	imp_settings :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, sender: ObjC.id) {
		context = runtime.default_context()
		platform_menu_action("settings")
	}
	imp_paste :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, sender: ObjC.id) {
		context = runtime.default_context()
		platform_menu_action("paste")
	}
	imp_quit :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, sender: ObjC.id) {
		context = runtime.default_context()
		platform_menu_action("quit")
	}
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("ferroAbout:"), auto_cast imp_about, "v@:@")
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("ferroSettings:"), auto_cast imp_settings, "v@:@")
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("ferroPaste:"), auto_cast imp_paste, "v@:@")
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("ferroQuit:"), auto_cast imp_quit, "v@:@")
	ObjC.objc_registerClassPair(cls)
	return cls
}

// Adds one item to a menu and returns it so key equivalents and targets can be adjusted.
menu_add :: proc(menu: ^NS.Menu, title, key: string, action: ObjC.SEL, target: ObjC.id) -> ^NS.MenuItem {
	item := menu->addItemWithTitle(ns_str(title), action, ns_str(key))
	item->setTarget(target)
	return item
}

// Builds the full menu bar. Menus and items are retained by their parents (and the bar by NSApp);
// the menus are released after being handed to their items, like the original minimal menu did.
menu_install :: proc() {
	if menu_actions_object == nil {
		menu_actions_object = ObjC.class_createInstance(menu_actions_class(), 0)
	}
	actions := menu_actions_object
	nsapp := NS.Application.sharedApplication()
	nsapp_id := cast(ObjC.id)nsapp

	menu_bar := NS.Menu.alloc()->initWithTitle(NS.AT("ferro"))

	// The application menu. The top-level item's title is ignored (the system shows the app name).
	app_item := menu_bar->addItemWithTitle(NS.AT(""), nil, NS.AT(""))
	app_menu := NS.Menu.alloc()->initWithTitle(NS.AT("ferro"))
	menu_add(app_menu, "About ferro", "", intrinsics.objc_find_selector("ferroAbout:"), actions)
	app_menu->addItem(NS.MenuItem.separatorItem())
	menu_add(app_menu, "Settings…", ",", intrinsics.objc_find_selector("ferroSettings:"), actions)
	app_menu->addItem(NS.MenuItem.separatorItem())
	menu_add(app_menu, "Hide ferro", "h", intrinsics.objc_find_selector("hide:"), nsapp_id)
	hide_others := menu_add(app_menu, "Hide Others", "h", intrinsics.objc_find_selector("hideOtherApplications:"), nsapp_id)
	hide_others->setKeyEquivalentModifierMask({.Command, .Option})
	menu_add(app_menu, "Show All", "", intrinsics.objc_find_selector("unhideAllApplications:"), nsapp_id)
	app_menu->addItem(NS.MenuItem.separatorItem())
	menu_add(app_menu, "Quit ferro", "q", intrinsics.objc_find_selector("ferroQuit:"), actions)
	app_item->setSubmenu(app_menu)
	app_menu->release()

	// The Edit menu. ferro's fields have no selection or undo model, so Paste is the only editing
	// shortcut with a meaning; its key equivalent is the point of the menu (see the file header).
	edit_item := menu_bar->addItemWithTitle(NS.AT(""), nil, NS.AT(""))
	edit_menu := NS.Menu.alloc()->initWithTitle(NS.AT("Edit"))
	menu_add(edit_menu, "Paste", "v", intrinsics.objc_find_selector("ferroPaste:"), actions)
	edit_item->setSubmenu(edit_menu)
	edit_menu->release()

	// The Window menu. Minimize/Zoom are the window's own methods; a nil target would walk the responder
	// chain to it, but an explicit target is immune to focus quirks while a dialog is open. No Close item:
	// closing ferro's only window quits the launcher, so a Cmd+W "close" would just be a second, weaker
	// Cmd+Q — macOS single-window apps that terminate with their window omit it.
	window_item := menu_bar->addItemWithTitle(NS.AT(""), nil, NS.AT(""))
	window_menu := NS.Menu.alloc()->initWithTitle(NS.AT("Window"))
	window_menu->setTitle(NS.AT("Window")) // the system takes ownership of the "Window" menu title
	if app.hwnd != nil {
		menu_add(window_menu, "Minimize", "m", intrinsics.objc_find_selector("performMiniaturize:"), cast(ObjC.id)darwin_window())
		menu_add(window_menu, "Zoom", "", intrinsics.objc_find_selector("performZoom:"), cast(ObjC.id)darwin_window())
	}
	window_item->setSubmenu(window_menu)
	window_menu->release()

	nsapp->setMainMenu(menu_bar)
	menu_bar->release()
}

// ---------------------------------------------------------------------------------------------------------------
// OS-level key event seam (the control socket's "oskey" op). Synthesizes a real NSEvent keyDown+keyUp pair
// and posts it into the app's own event queue, so it travels the exact dispatch path a hardware keystroke
// takes — including the menu key-equivalent interception that decides whether the view ever sees it. This
// is what makes Cmd+Q/Cmd+,/Cmd+V testable: the control pipe's ordinary "key" op injects below AppKit and
// can never exercise menu equivalents. `ctrl` maps to Command (menu equivalents are Command chords, and
// ferro's Ctrl on macOS is the Command muscle memory). There is currently no use case for bare-Control
// chords, so the op has no separate control-modifier bit.

// ANSI hardware keycodes, the reverse direction of mac_keycode_to_vk/mac_event_vk in main_darwin.odin.
mac_vk_to_keycode :: proc(vk: u32) -> (u16, bool) {
	switch vk {
	case 'A': return 0x00, true
	case 'S': return 0x01, true
	case 'D': return 0x02, true
	case 'F': return 0x03, true
	case 'H': return 0x04, true
	case 'G': return 0x05, true
	case 'Z': return 0x06, true
	case 'X': return 0x07, true
	case 'C': return 0x08, true
	case 'V': return 0x09, true
	case 'B': return 0x0B, true
	case 'Q': return 0x0C, true
	case 'W': return 0x0D, true
	case 'E': return 0x0E, true
	case 'R': return 0x0F, true
	case 'Y': return 0x10, true
	case 'T': return 0x11, true
	case '1': return 0x12, true
	case '2': return 0x13, true
	case '3': return 0x14, true
	case '4': return 0x15, true
	case '6': return 0x16, true
	case '5': return 0x17, true
	case '9': return 0x19, true
	case '7': return 0x18, true
	case '8': return 0x1C, true
	case '0': return 0x1D, true
	case 'O': return 0x1F, true
	case 'U': return 0x20, true
	case 'I': return 0x22, true
	case 'P': return 0x23, true
	case 'L': return 0x25, true
	case 'J': return 0x26, true
	case 'K': return 0x28, true
	case ',': return 0x2B, true
	case 'N': return 0x2D, true
	case 'M': return 0x2E, true
	case VK_BACK: return 0x33, true
	case VK_TAB: return 0x30, true
	case VK_RETURN: return 0x24, true
	case VK_ESCAPE: return 0x35, true
	case VK_SPACE: return 0x31, true
	case VK_LEFT: return 0x7B, true
	case VK_DOWN: return 0x7D, true
	case VK_RIGHT: return 0x7C, true
	case VK_UP: return 0x7E, true
	case VK_F5: return 0x7A, true
	}
	return 0, false
}

// Names overlap the control_key table; the comma is added because Cmd+, needs it. The return is a VK for
// characters (and the character for the NSEvent), plus the hardware keycode.
oskey_lookup :: proc(key: string) -> (keycode: u16, char: rune, ok: bool) {
	vk: u32
	if len(key) == 1 {
		c := key[0]
		if c >= 'a' && c <= 'z' {c -= 32}
		if (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9') || c == ',' {
			vk = u32(c)
		} else {
			return 0, 0, false
		}
	} else {
		switch strings.to_lower(key, context.temp_allocator) {
		case "escape", "esc": vk = VK_ESCAPE
		case "enter", "return": vk = VK_RETURN
		case "space": vk = VK_SPACE
		case "backspace": vk = VK_BACK
		case "tab": vk = VK_TAB
		case "left": vk = VK_LEFT
		case "right": vk = VK_RIGHT
		case "up": vk = VK_UP
		case "down": vk = VK_DOWN
		case "f5": vk = VK_F5
		case: return 0, 0, false
		}
	}
	kc, known := mac_vk_to_keycode(vk)
	if !known {
		return 0, 0, false
	}
	// Characters for letters/digits mirror what a keyboard produces (lowercase, shift-corrected is not
	// needed for control-chord testing); named keys carry the characters macOS assigns them.
	ch := rune(0)
	switch vk {
	case VK_SPACE: ch = ' '
	case VK_RETURN: ch = '\r'
	case VK_BACK: ch = 0x7f
	case VK_TAB: ch = '\t'
	case VK_ESCAPE: ch = 0x1b
	case VK_LEFT, VK_RIGHT, VK_UP, VK_DOWN, VK_F5: ch = 0 // private-use characters, irrelevant for tests
	case:
		if vk >= 'A' && vk <= 'Z' {
			ch = rune(vk + 32)
		} else if vk >= '0' && vk <= '9' {
			ch = rune(vk)
		} else if vk == ',' {
			ch = ','
		}
	}
	return kc, ch, true
}

platform_post_key_event :: proc(key: string, ctrl, shift: bool) -> bool {
	keycode, ch, ok := oskey_lookup(key)
	if !ok {
		return false
	}
	flags: NS.EventModifierFlags
	if ctrl {flags += {.Command}}
	if shift {flags += {.Shift}}
	wnum := NS.Integer(0)
	if app.hwnd != nil {
		wnum = darwin_window()->windowNumber()
	}
	text := ""
	if ch != 0 {
		buf, n := utf8.encode_rune(ch)
		text = string(buf[:n])
	}
	chars := ns_str(text)
	nsapp := NS.Application.sharedApplication()
	down := NS.Event.keyEventWithType(.KeyDown, {0, 0}, flags, 0, wnum, nil, chars, chars, false, keycode)
	if down != nil {
		nsapp->postEvent(down, false)
	}
	up := NS.Event.keyEventWithType(.KeyUp, {0, 0}, flags, 0, wnum, nil, chars, chars, false, keycode)
	if up != nil {
		nsapp->postEvent(up, false)
	}
	return true
}
