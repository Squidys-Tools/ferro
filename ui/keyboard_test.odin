package ferro_ui

import "core:sync"
import "core:testing"

keyboard_test_lock: sync.Mutex

@(test)
test_tab_reaches_offscreen_scroll_item_and_reveals_it :: proc(t: ^testing.T) {
	sync.mutex_lock(&keyboard_test_lock)
	defer sync.mutex_unlock(&keyboard_test_lock)
	defer {
		delete(ui.focus_order)
		ui.focus_order = nil
		delete(ui.scroll)
		ui.scroll = nil
		ui.focus = 0
		ui.focus_visible = false
		ui.clicked = false
	}

	ui.scale = 1
	first, second := u64(101), u64(102)
	key := u64(0xFE00)
	clip := Rect{0, 0, 200, 100}
	ui.scroll[key] = 0
	first_r := Rect{0, 10, 100, 20}
	second_r := Rect{0, 180, 100, 30}
	append(&ui.focus_order, Focus_Item{wid = first, r = first_r, clip = clip, layer = 0, scroll_key = key})
	append(&ui.focus_order, Focus_Item{wid = second, r = second_r, clip = clip, layer = 0, scroll_key = key})
	ui.focus = first

	testing.expect(t, move_focus(1, 0), "focus should move")
	testing.expect(t, ui.focus == second, "Tab must reach a control clipped out by its scroll area")
	testing.expect(t, ui.scroll[key] != 0, "focusing an offscreen control should scroll it")
	revealed_bottom := second_r.y + ui.scroll[key] + second_r.h
	testing.expectf(t, revealed_bottom <= clip.y + clip.h, "focused control bottom %.1f should be inside %.1f", revealed_bottom, clip.y + clip.h)
}

@(test)
test_focus_loss_clears_modifiers_and_pending_keys :: proc(t: ^testing.T) {
	sync.mutex_lock(&keyboard_test_lock)
	defer sync.mutex_unlock(&keyboard_test_lock)
	defer {
		delete(ui.keys)
		ui.keys = nil
		ui.ctrl_down = false
		ui.shift_down = false
	}

	// Focus loss reaches the UI as WM_KILLFOCUS/WM_ACTIVATE on Windows and as the resign handlers on
	// macOS; both funnel into keyboard_focus_lost. Exercise it twice, once per Windows message shape.
	for round in 0 ..< 2 {
		ui.ctrl_down = true
		ui.shift_down = true
		append(&ui.keys, Key_Event{VK_TAB, true, true, false})
		keyboard_focus_lost()
		testing.expectf(t, !ui.ctrl_down && !ui.shift_down && len(ui.keys) == 0, "round %d left stale keyboard state", round)
		clear(&ui.keys)
	}
}

@(test)
test_undrawn_buttons_stay_in_focus_order :: proc(t: ^testing.T) {
	sync.mutex_lock(&keyboard_test_lock)
	defer sync.mutex_unlock(&keyboard_test_lock)
	defer {
		delete(ui.focus_items)
		ui.focus_items = nil
		delete(ui.scroll_stack)
		ui.scroll_stack = nil
		delete(ui.keys)
		ui.keys = nil
		ui.focus = 0
		ui.focus_visible = false
		ui.clicked = false
		ui.clip = NO_CLIP_RECT
		ui.layer = 0
	}

	ui.scale = 1
	ui.clip = Rect{0, 0, 100, 100}
	scroll_key := u64(0xFE01)
	append(&ui.scroll_stack, scroll_key)
	offscreen := Rect{0, 180, 80, 30}
	icon_wid := id("icon:hidden-icon")
	ui.focus = icon_wid
	append(&ui.keys, Key_Event{VK_RETURN, false, false, false})

	icon_clicked := icon_button(.Delete, offscreen, "hidden-icon", framed = false, draw = false)
	testing.expect(t, icon_clicked, "an undrawn focused button must still activate")
	button(&app.gfx, &app.fonts, &app.theme, "Back up", offscreen, .Secondary, "hidden-world", icon = Icon.Copy, draw = false)

	testing.expectf(t, len(ui.focus_items) == 2, "undrawn controls registered %d focus items, want 2", len(ui.focus_items))
	if len(ui.focus_items) == 2 {
		testing.expect(t, ui.focus_items[0].wid == icon_wid, "icon button registered its keyboard id")
		testing.expect(t, ui.focus_items[0].scroll_key == scroll_key, "offscreen button keeps its scroll area")
		button_wid := id(concat({"button:", "Back up", "hidden-world"}))
		testing.expect(t, ui.focus_items[1].wid == button_wid, "button registered its keyboard id")
		testing.expect(t, ui.focus_items[1].scroll_key == scroll_key, "offscreen button keeps its scroll area")
	}
}

@(test)
test_screenshot_card_activation_opens_and_delete_wins :: proc(t: ^testing.T) {
	testing.expect(t, shot_action(false, false, true) == .Open, "card activation opens even when the mouse is elsewhere")
	testing.expect(t, shot_action(false, true, true) == .Delete, "delete keeps precedence over opening")
	testing.expect(t, shot_action(true, false, true) == .Copy, "copy keeps precedence over opening")
	testing.expect(t, shot_action(false, false, false) == .None, "no control activation means no screenshot action")
}
