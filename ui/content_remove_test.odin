package ferro_ui

import "core:strings"
import "core:sync"
import "core:testing"
import win "core:sys/windows"

reset_content_remove_test_state :: proc() {
	close_dialog()
	delete(ui.keys)
	ui.keys = nil
	delete(ui.focus_items)
	ui.focus_items = nil
	delete(ui.scroll)
	ui.scroll = nil
	ui.focus = 0
	ui.focus_visible = false
	ui.escape = false
	ui.clicked = false
	delete(app.gfx.quads)
	app.gfx.quads = nil
}

content_remove_test_entry :: proc() -> Content_Entry {
	return {
		file_name = "loom-api-1.0.jar",
		kind = "mod",
		title = "Loom API",
		project_id = "loom-api",
	}
}

@(test)
test_content_removal_opens_confirmation_dialog :: proc(t: ^testing.T) {
	sync.mutex_lock(&keyboard_test_lock)
	defer sync.mutex_unlock(&keyboard_test_lock)
	reset_content_remove_test_state()
	defer reset_content_remove_test_state()

	request_content_removal("survival-plus", content_remove_test_entry())

	testing.expect_value(t, app.dialog.kind, Dialog_Kind.Remove_Content)
	testing.expect_value(t, app.dialog.title, "Loom API")
	testing.expect_value(t, app.dialog.instance, "survival-plus")
	testing.expect_value(t, app.dialog.project_id, "loom-api")
	testing.expect_value(t, app.dialog.file_name, "loom-api-1.0.jar")
	testing.expect_value(t, app.dialog.file_kind, "mod")
	testing.expect_value(t, focus_layer(), 2)
}

@(test)
test_content_requires_are_parsed_from_events :: proc(t: ^testing.T) {
	sync.mutex_lock(&keyboard_test_lock)
	defer sync.mutex_unlock(&keyboard_test_lock)
	old_content_for := app.content_for
	app.content_for = "survival-plus"
	defer app.content_for = old_content_for
	defer {
		delete(app.content)
		app.content = nil
		store_reset(&app.content_store)
	}

	handle_event(test_event(`{"type":"content","request":424242,"instance":"survival-plus","entries":[{"file_name":"iris.jar","kind":"mod","title":"Iris","project_id":"iris","requires":["loom-api","config-screens"]}]}`, t))

	testing.expect_value(t, len(app.content), 1)
	testing.expect_value(t, len(app.content[0].requires), 2)
	testing.expect_value(t, app.content[0].requires[0], "loom-api")
	testing.expect_value(t, app.content[0].requires[1], "config-screens")
}

@(test)
test_content_dependents_are_found_from_requires :: proc(t: ^testing.T) {
	sync.mutex_lock(&keyboard_test_lock)
	defer sync.mutex_unlock(&keyboard_test_lock)
	old_content := app.content
	app.content = nil
	defer {
		delete(app.content)
		app.content = old_content
	}

	requires := make([dynamic]string, context.temp_allocator)
	append(&requires, "loom-api")
	append(&app.content, content_remove_test_entry())
	append(&app.content, Content_Entry{file_name = "iris.jar", kind = "mod", title = "Iris", project_id = "iris", requires = requires})
	append(&app.content, Content_Entry{file_name = "map.jar", kind = "mod", title = "Map", project_id = "map", requires = requires})

	first, count := content_dependents("loom-api")
	testing.expect_value(t, first, "Iris")
	testing.expect_value(t, count, 2)

	first, count = content_dependents("")
	testing.expect_value(t, first, "")
	testing.expect_value(t, count, 0)
}

@(test)
test_remove_content_escape_cancels_and_enter_confirms :: proc(t: ^testing.T) {
	sync.mutex_lock(&keyboard_test_lock)
	defer sync.mutex_unlock(&keyboard_test_lock)
	reset_content_remove_test_state()
	defer reset_content_remove_test_state()
	saved := with_fake_core()
	defer restore_core(saved)

	request_content_removal("survival-plus", content_remove_test_entry())
	ui.escape = true
	draw_dialog(800, 600)
	ui.escape = false
	testing.expect_value(t, app.dialog.kind, Dialog_Kind.None)
	testing.expect_value(t, sent_count("remove_content"), 0)

	request_content_removal("survival-plus", content_remove_test_entry())
	ui.focus = id("button:Remove")
	append(&ui.keys, Key_Event{win.VK_RETURN, false, false, false})
	draw_dialog(800, 600)

	testing.expect_value(t, app.dialog.kind, Dialog_Kind.None)
	n, last := sent("remove_content")
	testing.expect_value(t, n, 1)
	testing.expect(t, strings.contains(last, `"instance":"survival-plus"`), last)
	testing.expect(t, strings.contains(last, `"kind":"mod"`), last)
	testing.expect(t, strings.contains(last, `"file_name":"loom-api-1.0.jar"`), last)
}
