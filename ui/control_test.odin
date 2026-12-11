package ferro_ui

import "core:strings"
import "core:sync"
import "core:testing"

control_test_reset :: proc() {
	delete(control.items)
	delete(control.reply)
	delete(ui.focus_items)
	control = {}
	ui.focus_items = nil
	ui.modal, ui.in_modal, ui.focus, ui.clicked = false, false, 0, false
}

control_test_frame :: proc() -> (launch: bool) {
	launch = button(nil, nil, nil, "Launch", {10, 10, 80, 30}, draw = false)
	control_end_frame()
	return
}

@(test)
test_control_click_activates_widget_by_name :: proc(t: ^testing.T) {
	sync.mutex_lock(&keyboard_test_lock)
	defer sync.mutex_unlock(&keyboard_test_lock)
	defer control_test_reset()

	control.req = {op = strings.clone("click"), name = strings.clone("button:Launch")}
	control.raw = strings.clone("{}")
	control.stage = .Lookup
	testing.expect(t, !control_test_frame(), "the lookup frame must not click yet")
	testing.expect(t, control.stage == .Activate, "a named widget on screen should be queued for activation")
	testing.expect(t, control_test_frame(), "the next frame should click it through interact")
	testing.expect(t, control.stage == .Idle, "the request should be answered")
	testing.expect_value(t, control.reply, `{"ok":true}`)
}

@(test)
test_control_cannot_click_behind_a_dialog :: proc(t: ^testing.T) {
	sync.mutex_lock(&keyboard_test_lock)
	defer sync.mutex_unlock(&keyboard_test_lock)
	defer control_test_reset()

	ui.modal = true // a dialog is open and this button is drawn underneath it
	control.req = {op = strings.clone("click"), name = strings.clone("button:Launch")}
	control.raw = strings.clone("{}")
	control.stage = .Lookup
	testing.expect(t, !control_test_frame(), "a covered button must not activate")
	testing.expect(t, control.stage == .Idle, "the request should be answered")
	testing.expect(t, strings.contains(control.reply, "blocked by an open dialog"), control.reply)
}

@(test)
test_control_button_automation_id_stays_stable_when_label_changes :: proc(t: ^testing.T) {
	sync.mutex_lock(&keyboard_test_lock)
	defer sync.mutex_unlock(&keyboard_test_lock)
	defer control_test_reset()

	control.req = {op = strings.clone("click"), name = strings.clone("button:Import selected")}
	control.raw = strings.clone("{}")
	control.stage = .Lookup
	button(nil, nil, nil, "Import (0)", {10, 10, 100, 30}, draw = false, automation = "button:Import selected")
	control_end_frame()
	testing.expect(t, control.stage == .Activate, "the stable automation id should be found")
	button(nil, nil, nil, "Import (3)", {10, 10, 100, 30}, draw = false, automation = "button:Import selected")
	control_end_frame()
	testing.expect(t, control.stage == .Idle, "the request should be answered even after the visible count changes")
	testing.expect_value(t, control.reply, `{"ok":true}`)
}

// The control pipe's `state.operation` kept saying "Installing" after the install finished, because finishing an
// operation only clears its request id and keeps the label.
@(test)
test_control_state_reports_only_a_running_operation :: proc(t: ^testing.T) {
	sync.mutex_lock(&keyboard_test_lock)
	defer sync.mutex_unlock(&keyboard_test_lock)
	old := app.op
	defer app.op = old

	app.op = {request = 12, label = "Installing"}
	running := control_state()
	defer delete(running)
	testing.expect(t, strings.contains(running, `"operation":"Installing"`), running)

	app.op.request = 0
	finished := control_state()
	defer delete(finished)
	testing.expect(t, strings.contains(finished, `"operation":""`), finished)
}
