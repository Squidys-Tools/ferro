package ferro_ui

import "core:sync"
import "core:testing"

reset_blocked_test_state :: proc() {
	close_dialog()
	delete(app.blocked.files)
	app.blocked.files = nil
	delete(app.blocked.folders)
	app.blocked.folders = nil
	app.blocked.request = 0
	app.blocked.cancel = 0
	app.op.request = 0
	replace(&app.status, "")
	replace(&app.error, "")
	delete(ui.scroll)
	ui.scroll = nil
}

@(test)
test_blocked_files_event_opens_the_download_dialog :: proc(t: ^testing.T) {
	// Dialog state is global immediate-mode UI state, shared with the keyboard/control tests.
	sync.mutex_lock(&keyboard_test_lock)
	defer sync.mutex_unlock(&keyboard_test_lock)
	reset_blocked_test_state()
	defer reset_blocked_test_state()
	app.op.request = 7

	handle_event(test_event(`{"type":"blocked_files","request":7,"files":[{"project_id":"cf:1","file_id":"cf:2","title":"Hand Delivered","file_name":"hand-delivered-1.0.jar","size":2048,"page_url":"https://www.curseforge.com/minecraft/mc-mods/hand-delivered/files/2","found":false}],"folders":["C:\\Users\\me\\Downloads"]}`, t))

	testing.expect_value(t, app.dialog.kind, Dialog_Kind.Blocked)
	testing.expect_value(t, app.blocked.request, u64(7))
	testing.expect_value(t, len(app.blocked.files), 1)
	testing.expect_value(t, app.blocked.files[0].file_name, "hand-delivered-1.0.jar")
	testing.expect_value(t, app.blocked.files[0].size, u64(2048))
	testing.expect_value(t, app.blocked.folders[0], "C:\\Users\\me\\Downloads")
	testing.expect_value(t, blocked_missing(), 1)

	// The core reports the file as found; the list updates in place and the dialog stays until the operation ends.
	handle_event(test_event(`{"type":"blocked_files","request":7,"files":[{"title":"Hand Delivered","file_name":"hand-delivered-1.0.jar","size":2048,"page_url":"x","found":true}],"folders":[]}`, t))
	testing.expect_value(t, app.dialog.kind, Dialog_Kind.Blocked)
	testing.expect_value(t, blocked_missing(), 0)
}

@(test)
test_cancelled_blocked_wait_is_a_status_not_an_error :: proc(t: ^testing.T) {
	sync.mutex_lock(&keyboard_test_lock)
	defer sync.mutex_unlock(&keyboard_test_lock)
	reset_blocked_test_state()
	defer reset_blocked_test_state()
	app.op.request = 9

	handle_event(test_event(`{"type":"blocked_files","request":9,"files":[{"title":"Hand Delivered","file_name":"a.jar","size":1,"page_url":"x","found":false}],"folders":[]}`, t))
	testing.expect_value(t, app.dialog.kind, Dialog_Kind.Blocked)

	handle_event(test_event(`{"type":"error","request":9,"message":"cancelled while waiting for manually downloaded files; nothing was installed"}`, t))
	testing.expect_value(t, app.error, "")
	testing.expect_value(t, app.status, "Cancelled. Nothing was installed.")
	testing.expect_value(t, app.op.request, u64(0))
	testing.expect_value(t, app.blocked.request, u64(0))
	testing.expect_value(t, app.dialog.kind, Dialog_Kind.None)

	// Any other failure of the same operation is still an error.
	app.op.request = 10
	handle_event(test_event(`{"type":"blocked_files","request":10,"files":[{"title":"B","file_name":"b.jar","size":1,"page_url":"x","found":false}],"folders":[]}`, t))
	handle_event(test_event(`{"type":"error","request":10,"message":"disk full"}`, t))
	testing.expect_value(t, app.error, "disk full")
}
