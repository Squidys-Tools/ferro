package ferro_ui

import "base:runtime"
import "core:strings"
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
	app.blocked.hidden = false
	app.op.request = 0
	// op_start's strings belong to the test that set them; free them here rather than in the next test.
	for str in ([]^string{&app.op_label, &app.op_project, &app.op_stage}) {
		delete(str^)
		str^ = ""
	}
	app.op.label = ""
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

// Records commands instead of sending them to ferro.dll, so tests can see what the UI asked the core to do.
@(private = "file")
fake_sent: [dynamic]string
@(private = "file")
fake_next: u64
// Only the test that installed the fake records: tests without the dialog lock run on other threads meanwhile.
@(private = "file")
fake_thread: int

@(private = "file")
fake_send :: proc "c" (k: rawptr, command: cstring) -> u64 {
	context = runtime.default_context()
	if sync.current_thread_id() != fake_thread {return 0}
	append(&fake_sent, strings.clone_from_cstring(command))
	fake_next += 1
	return 1000 + fake_next
}

@(private = "file")
with_fake_core :: proc() -> (saved: Core) {
	saved = app.core
	for s in fake_sent {delete(s)}
	clear(&fake_sent)
	fake_thread = sync.current_thread_id()
	app.core.handle = rawptr(uintptr(1))
	app.core.api.send = fake_send
	return
}

@(private = "file")
restore_core :: proc(saved: Core) {
	app.core = saved
	// fake_send allocates from the heap (it runs without the test's context).
	context.allocator = runtime.heap_allocator()
	for s in fake_sent {delete(s)}
	delete(fake_sent)
	fake_sent = nil
}

// Commands with this op recorded so far. Tests that don't take the dialog lock may send unrelated commands meanwhile.
@(private = "file")
sent :: proc(op: string) -> (n: int, last: string) {
	needle := strings.concatenate({`"op":"`, op, `"`}, context.temp_allocator)
	for c in fake_sent {
		if strings.contains(c, needle) {n += 1; last = c}
	}
	return
}

@(private = "file")
sent_count :: proc(op: string) -> int {
	n, _ := sent(op)
	return n
}

@(private = "file")
open_blocked_dialog_for :: proc(request: u64, t: ^testing.T) {
	app.op.request = request
	handle_event(test_event(`{"type":"blocked_files","request":7,"files":[{"title":"Hand Delivered","file_name":"a.jar","size":1,"page_url":"x","found":false}],"folders":[]}`, t))
}

@(test)
test_drops_never_take_over_a_waiting_curseforge_install :: proc(t: ^testing.T) {
	sync.mutex_lock(&keyboard_test_lock)
	defer sync.mutex_unlock(&keyboard_test_lock)
	// The account tests change app.status and requests under their own lock.
	sync.mutex_lock(&microsoft_test_lock)
	defer sync.mutex_unlock(&microsoft_test_lock)
	reset_blocked_test_state()
	defer reset_blocked_test_state()
	saved := with_fake_core()
	defer restore_core(saved)
	page := app.page
	defer app.page = page

	open_blocked_dialog_for(7, t)
	testing.expect_value(t, app.dialog.kind, Dialog_Kind.Blocked)
	// A modpack outside an instance would open New instance; content on an instance page would start an install.
	app.page = .Home
	handle_drop_paths({`C:\packs\pack.mrpack`, `C:\packs\cf.zip`})
	app.page = .Instance
	handle_drop_paths({`C:\mods\other.jar`})
	testing.expect_value(t, app.dialog.kind, Dialog_Kind.Blocked)
	testing.expect_value(t, app.op.request, u64(7))
	testing.expect_value(t, app.blocked.request, u64(7))
	testing.expect_value(t, sent_count("import_modpack") + sent_count("install_local_content") + sent_count("import_detect"), 0)
	testing.expect(t, strings.has_prefix(app.status, "Download the CurseForge files or cancel"), app.status)
	testing.expect(t, app.status_warning, "a refused drop is a warning")

	// While any other operation runs, a drop is refused the same way instead of replacing it.
	reset_blocked_test_state()
	op_start(42, "Updating")
	app.page = .Home
	handle_drop_paths({`C:\packs\pack.mrpack`})
	testing.expect_value(t, app.dialog.kind, Dialog_Kind.None)
	testing.expect_value(t, app.op.request, u64(42))
	testing.expect_value(t, sent_count("import_modpack"), 0)
	testing.expect_value(t, app.status, "Updating: wait for it to finish before dropping files")
}

@(test)
test_modpack_import_waits_for_the_running_operation :: proc(t: ^testing.T) {
	sync.mutex_lock(&keyboard_test_lock)
	defer sync.mutex_unlock(&keyboard_test_lock)
	// The account tests change app.status and requests under their own lock.
	sync.mutex_lock(&microsoft_test_lock)
	defer sync.mutex_unlock(&microsoft_test_lock)
	reset_blocked_test_state()
	defer reset_blocked_test_state()
	saved := with_fake_core()
	defer restore_core(saved)
	defer replace(&app.import_path, "")

	op_start(42, "Installing")
	app.new_type = .Import
	replace(&app.import_path, `C:\packs\pack.mrpack`)
	new_instance_next()
	testing.expect_value(t, app.op.request, u64(42))
	testing.expect_value(t, sent_count("import_modpack"), 0)

	// Once it is done the same import goes ahead.
	app.op.request = 0
	new_instance_next()
	n, last := sent("import_modpack")
	testing.expect_value(t, n, 1)
	testing.expect(t, strings.contains(last, `pack.mrpack`), last)
	testing.expect(t, app.op.request != 0 && app.op.request != 42)
}

@(test)
test_blocked_dialog_closed_by_a_takeover_cancels_the_wait :: proc(t: ^testing.T) {
	sync.mutex_lock(&keyboard_test_lock)
	defer sync.mutex_unlock(&keyboard_test_lock)
	// The account tests change app.status and requests under their own lock.
	sync.mutex_lock(&microsoft_test_lock)
	defer sync.mutex_unlock(&microsoft_test_lock)
	reset_blocked_test_state()
	defer reset_blocked_test_state()
	saved := with_fake_core()
	defer restore_core(saved)

	// Something replaced app.op while the core still waits: the dialog closes and the wait is cancelled once.
	open_blocked_dialog_for(7, t)
	app.op.request = 8
	draw_dialog(800, 600)
	testing.expect_value(t, app.dialog.kind, Dialog_Kind.None)
	n, last := sent("cancel_blocked")
	testing.expect_value(t, n, 1)
	testing.expect(t, strings.contains(last, `"target":7`), last)
	open_blocked_dialog_for(7, t)
	app.op.request = 8
	draw_dialog(800, 600)
	testing.expect_value(t, sent_count("cancel_blocked"), 1)

	// The operation finishing normally (no wait left) closes the dialog without cancelling anything.
	reset_blocked_test_state()
	open_blocked_dialog_for(7, t)
	app.blocked.request = 0
	draw_dialog(800, 600)
	testing.expect_value(t, app.dialog.kind, Dialog_Kind.None)
	testing.expect_value(t, sent_count("cancel_blocked"), 1)
}

@(test)
test_a_source_that_could_not_be_checked_is_a_warning_next_to_the_other_sources_updates :: proc(t: ^testing.T) {
	sync.mutex_lock(&keyboard_test_lock)
	defer sync.mutex_unlock(&keyboard_test_lock)
	sync.mutex_lock(&microsoft_test_lock)
	defer sync.mutex_unlock(&microsoft_test_lock)
	reset_blocked_test_state()
	defer reset_blocked_test_state()
	replace(&app.content_for, "mixed")
	defer replace(&app.content_for, "")
	defer {
		delete(app.updates)
		app.updates = nil
		store_reset(&app.updates_store)
		app.updates_checked = false
		app.status_warning = false
	}

	handle_event(test_event(`{"type":"updates","instance":"mixed","updates":[{"file_name":"sodium.jar","kind":"mod","project_id":"AANobbMI","new_version_id":"v2","new_version_number":"0.7"}],"warnings":["Couldn't check CurseForge for updates: CurseForge returned 503"]}`, t))
	testing.expect_value(t, len(app.updates), 1)
	testing.expect_value(t, app.status, "Couldn't check CurseForge for updates: CurseForge returned 503")
	testing.expect(t, app.status_warning, "shown as a warning, not a success")
	testing.expect(t, !app.updates_checked, "the button offers to check again instead of saying Up to date")

	// Every source answered: an ordinary "Up to date" state with no warning.
	reset_blocked_test_state()
	handle_event(test_event(`{"type":"updates","instance":"mixed","updates":[]}`, t))
	testing.expect(t, app.updates_checked)
	testing.expect_value(t, app.status, "")
}

@(test)
test_blocked_dialog_can_wait_in_the_background :: proc(t: ^testing.T) {
	sync.mutex_lock(&keyboard_test_lock)
	defer sync.mutex_unlock(&keyboard_test_lock)
	sync.mutex_lock(&microsoft_test_lock)
	defer sync.mutex_unlock(&microsoft_test_lock)
	reset_blocked_test_state()
	defer reset_blocked_test_state()
	saved := with_fake_core()
	defer restore_core(saved)
	page := app.page
	defer app.page = page

	open_blocked_dialog_for(7, t)
	hide_blocked()
	testing.expect_value(t, app.dialog.kind, Dialog_Kind.None)
	testing.expect(t, blocked_waiting(), "the operation still waits")
	testing.expect_value(t, sent_count("cancel_blocked"), 0)
	// Another report for the same operation doesn't pop the dialog back over whatever the user is doing.
	handle_event(test_event(`{"type":"blocked_files","request":7,"files":[{"title":"Hand Delivered","file_name":"a.jar","size":1,"page_url":"x","found":false},{"title":"B","file_name":"b.jar","size":1,"page_url":"y","found":true}],"folders":[]}`, t))
	testing.expect_value(t, app.dialog.kind, Dialog_Kind.None)

	// The drop and import guards still hold while it waits in the background.
	app.page = .Home
	handle_drop_paths({`C:\packs\pack.mrpack`})
	testing.expect_value(t, sent_count("import_modpack"), 0)
	testing.expect(t, strings.has_prefix(app.status, "Download the CurseForge files or cancel"), app.status)
	testing.expect_value(t, app.op.request, u64(7))

	// Escape in the dialog hides it too; the toast's Show files brings it back.
	show_blocked()
	testing.expect_value(t, app.dialog.kind, Dialog_Kind.Blocked)
	ui.escape = true
	draw_dialog(800, 600)
	ui.escape = false
	testing.expect_value(t, app.dialog.kind, Dialog_Kind.None)
	testing.expect_value(t, sent_count("cancel_blocked"), 0)

	// Cancel still works from the background.
	cancel_blocked()
	n, last := sent("cancel_blocked")
	testing.expect_value(t, n, 1)
	testing.expect(t, strings.contains(last, `"target":7`), last)
	handle_event(test_event(`{"type":"error","request":7,"message":"cancelled while waiting for manually downloaded files; nothing was installed"}`, t))
	testing.expect(t, !blocked_waiting())
	testing.expect(t, !app.blocked.hidden)

	// A new operation that needs files opens the dialog again.
	app.op.request = 9
	handle_event(test_event(`{"type":"blocked_files","request":9,"files":[{"title":"C","file_name":"c.jar","size":1,"page_url":"z","found":false}],"folders":[]}`, t))
	testing.expect_value(t, app.dialog.kind, Dialog_Kind.Blocked)
}

@(test)
test_small_file_sizes_show_bytes :: proc(t: ^testing.T) {
	testing.expect_value(t, format_bytes(0), "0 B")
	testing.expect_value(t, format_bytes(512), "512 B")
	testing.expect_value(t, format_bytes(1023), "1023 B")
	testing.expect_value(t, format_bytes(1024), "1 KB")
	testing.expect_value(t, format_bytes(5 << 20), "5.0 MB")
}
