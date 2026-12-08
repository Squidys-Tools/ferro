package ferro_ui

import "core:encoding/json"
import "core:sync"
import "core:testing"

microsoft_test_lock: sync.Mutex

test_event :: proc(payload: string, t: ^testing.T) -> json.Object {
	value, err := json.parse_string(payload, allocator = context.temp_allocator)
	testing.expect(t, err == nil, "test event JSON should parse")
	obj, ok := value.(json.Object)
	testing.expect(t, ok, "test event should be an object")
	return obj
}

reset_microsoft_test_state :: proc() {
	app.msa_request = 0
	delete(app.device_code)
	app.device_code = ""
	delete(app.device_uri)
	app.device_uri = ""
	delete(app.error)
	app.error = ""
}

@(test)
test_microsoft_error_clears_device_code :: proc(t: ^testing.T) {
	sync.mutex_lock(&microsoft_test_lock)
	defer sync.mutex_unlock(&microsoft_test_lock)
	reset_microsoft_test_state()
	defer reset_microsoft_test_state()
	app.msa_request = 42
	replace(&app.device_code, "ABCD-EFGH")
	replace(&app.device_uri, "https://www.microsoft.com/link")

	handle_event(test_event("{\"type\":\"error\",\"request\":42,\"message\":\"sign-in code expired\"}", t))

	testing.expect_value(t, app.msa_request, u64(0))
	testing.expect_value(t, app.device_code, "")
	testing.expect_value(t, app.device_uri, "")
}

@(test)
test_unrelated_account_added_keeps_microsoft_device_code :: proc(t: ^testing.T) {
	sync.mutex_lock(&microsoft_test_lock)
	defer sync.mutex_unlock(&microsoft_test_lock)
	reset_microsoft_test_state()
	defer reset_microsoft_test_state()
	app.msa_request = 42
	replace(&app.device_code, "ABCD-EFGH")
	replace(&app.device_uri, "https://www.microsoft.com/link")

	handle_event(test_event("{\"type\":\"account_added\",\"request\":77}", t))

	testing.expect_value(t, app.msa_request, u64(42))
	testing.expect_value(t, app.device_code, "ABCD-EFGH")
	testing.expect_value(t, app.device_uri, "https://www.microsoft.com/link")

	handle_event(test_event("{\"type\":\"account_added\",\"request\":42}", t))

	testing.expect_value(t, app.msa_request, u64(0))
	testing.expect_value(t, app.device_code, "")
	testing.expect_value(t, app.device_uri, "")
}

@(test)
test_device_code_control_reserves_code_and_copy_widths :: proc(t: ^testing.T) {
	control_w, copy_w := device_code_control_widths(1, 180, 70)
	testing.expect_value(t, copy_w, f32(98))
	testing.expect_value(t, control_w, f32(292))

	control_w, copy_w = device_code_control_widths(1, 144, 40)
	testing.expect_value(t, copy_w, f32(90))
	testing.expect_value(t, control_w, f32(248))
}

@(test)
test_account_menu_height_contains_large_fonts :: proc(t: ^testing.T) {
	testing.expect_value(t, account_tile_height(1, 28, 28), f32(78))
	testing.expect_value(t, account_menu_height(1, 28, 28), f32(328))
	testing.expect_value(t, account_menu_height(1, 20, 20), f32(296))
}


@(test)
test_launch_check_event_opens_problem_dialog :: proc(t: ^testing.T) {
	// Dialog state is global immediate-mode UI state, shared with the keyboard/control tests.
	sync.mutex_lock(&keyboard_test_lock)
	defer sync.mutex_unlock(&keyboard_test_lock)
	old_instance := app.launch.instance
	old_check := app.launch.check_request
	app.launch.check_request = 4242
	replace(&app.launch.instance, "custom-java")
	defer {
		close_dialog()
		app.launch.check_request = old_check
		replace(&app.launch.instance, old_instance)
		delete(ui.scroll)
		ui.scroll = nil
	}

	handle_event(test_event("{\"type\":\"launch_check\",\"request\":4242,\"instance\":\"custom-java\",\"problems\":[{\"id\":\"java_too_old\",\"severity\":\"blocking\",\"title\":\"Java 17 is too old\",\"detail\":\"This Minecraft version needs Java 25 or newer.\",\"action\":{\"type\":\"pick_java\"}}]}", t))

	testing.expect_value(t, app.launch.check_request, u64(0))
	testing.expect_value(t, app.dialog.kind, Dialog_Kind.Launch_Check)
	testing.expect_value(t, len(app.dialog.problems), 1)
	testing.expect_value(t, app.dialog.problems[0].severity, "blocking")
	testing.expect_value(t, app.dialog.problems[0].action, "pick_java")
}


@(test)
test_launch_check_event_can_answer_the_launch_request :: proc(t: ^testing.T) {
	sync.mutex_lock(&keyboard_test_lock)
	defer sync.mutex_unlock(&keyboard_test_lock)
	old_instance := app.launch.instance
	old_check := app.launch.check_request
	old_request := app.launch.request
	app.launch.check_request = 0
	app.launch.request = 5252
	replace(&app.launch.instance, "crash-test")
	defer {
		close_dialog()
		app.launch.check_request = old_check
		app.launch.request = old_request
		replace(&app.launch.instance, old_instance)
		delete(ui.scroll)
		ui.scroll = nil
	}

	handle_event(test_event("{\"type\":\"launch_check\",\"request\":5252,\"instance\":\"crash-test\",\"problems\":[{\"id\":\"missing_mod_dependency\",\"severity\":\"blocking\",\"title\":\"Missing required mod: Loom API\",\"detail\":\"A mod requires it.\",\"action\":{\"type\":\"install_project\",\"project_id\":\"loom-api\",\"name\":\"Loom API\"}}]}", t))

	testing.expect_value(t, app.launch.request, u64(0))
	testing.expect_value(t, app.dialog.kind, Dialog_Kind.Launch_Check)
	testing.expect_value(t, len(app.dialog.problems), 1)
	testing.expect_value(t, app.dialog.problems[0].project_id, "loom-api")
}


@(test)
test_launch_check_fix_automation_ids_are_unique_for_two_missing_dependencies :: proc(t: ^testing.T) {
	first := Launch_Check_Problem{id = "missing_mod_dependency", project_id = "loom-api"}
	second := Launch_Check_Problem{id = "missing_mod_dependency", project_id = "config-screens"}
	first_id := launch_check_fix_automation(first, 0)
	second_id := launch_check_fix_automation(second, 1)
	testing.expect_value(t, first_id, "button:fix-missing_mod_dependency-loom-api")
	testing.expect_value(t, second_id, "button:fix-missing_mod_dependency-config-screens")
	testing.expect(t, first_id != second_id, "every missing dependency row needs its own fix button id")

	no_project := launch_check_fix_automation(Launch_Check_Problem{id = "missing_mod_dependency"}, 2)
	testing.expect_value(t, no_project, "button:fix-missing_mod_dependency-2")
}
