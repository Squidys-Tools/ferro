package ferro_ui

import "core:encoding/json"
import "core:strings"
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
	app.msa_cancel = 0
	app.msa = false
	app.offline_allowed = false
	delete(app.device_code)
	app.device_code = ""
	delete(app.device_uri)
	app.device_uri = ""
	delete(app.error)
	app.error = ""
}

reset_accounts_test_state :: proc() {
	store_reset(&app.accounts_store)
	delete(app.accounts)
	app.accounts = nil
	delete(app.default_account)
	app.default_account = ""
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


@(test)
test_accounts_event_reads_auth_and_offline_gate_state :: proc(t: ^testing.T) {
	sync.mutex_lock(&microsoft_test_lock)
	defer sync.mutex_unlock(&microsoft_test_lock)
	reset_microsoft_test_state()
	defer reset_microsoft_test_state()
	defer reset_accounts_test_state()

	handle_event(test_event("{\"type\":\"accounts\",\"request\":7,\"accounts\":[{\"uuid\":\"ms-uuid\",\"name\":\"PlayerOne\",\"kind\":\"microsoft\",\"needs_reauth\":true,\"ownership_verified\":true}],\"default\":\"ms-uuid\",\"offline_allowed\":false}", t))

	testing.expect_value(t, len(app.accounts), 1)
	testing.expect_value(t, app.accounts[0].uuid, "ms-uuid")
	testing.expect_value(t, app.accounts[0].needs_reauth, true)
	testing.expect_value(t, app.accounts[0].ownership_verified, true)
	testing.expect_value(t, app.default_account, "ms-uuid")
	testing.expect_value(t, app.offline_allowed, false)
}

@(test)
test_auth_required_opens_sign_in_again_prompt :: proc(t: ^testing.T) {
	sync.mutex_lock(&keyboard_test_lock)
	defer sync.mutex_unlock(&keyboard_test_lock)
	sync.mutex_lock(&microsoft_test_lock)
	defer sync.mutex_unlock(&microsoft_test_lock)
	reset_microsoft_test_state()
	old_request := app.launch.request
	app.launch.request = 91
	defer {
		close_dialog()
		app.launch.request = old_request
		reset_microsoft_test_state()
		delete(ui.scroll)
		ui.scroll = nil
	}

	handle_event(test_event("{\"type\":\"auth_required\",\"request\":91,\"account\":\"ms-uuid\",\"name\":\"PlayerOne\",\"reason\":\"refresh token was revoked\",\"launched\":false}", t))

	testing.expect_value(t, app.launch.request, u64(0))
	testing.expect_value(t, app.dialog.kind, Dialog_Kind.Reauth)
	testing.expect_value(t, app.dialog.title, "PlayerOne")
	testing.expect_value(t, app.dialog.account, "ms-uuid")
	testing.expect_value(t, app.dialog.project_id, "")
	testing.expect_value(t, app.dialog.detail, "refresh token was revoked")
	testing.expect_value(t, app.dialog.auth_launched, false)
}

@(test)
test_device_code_ignores_stale_request :: proc(t: ^testing.T) {
	sync.mutex_lock(&keyboard_test_lock)
	defer sync.mutex_unlock(&keyboard_test_lock)
	sync.mutex_lock(&microsoft_test_lock)
	defer sync.mutex_unlock(&microsoft_test_lock)
	reset_microsoft_test_state()
	app.msa_request = 42
	defer {
		close_dialog()
		reset_microsoft_test_state()
		delete(ui.scroll)
		ui.scroll = nil
	}

	handle_event(test_event("{\"type\":\"device_code\",\"request\":77,\"user_code\":\"STALE-CODE\",\"verification_uri\":\"https://example.test/stale\",\"message\":\"stale\"}", t))
	testing.expect_value(t, app.device_code, "")
	testing.expect_value(t, app.device_uri, "")
	testing.expect_value(t, app.dialog.kind, Dialog_Kind.None)

	handle_event(test_event("{\"type\":\"device_code\",\"request\":42,\"user_code\":\"ABCD-EFGH\",\"verification_uri\":\"https://www.microsoft.com/link\",\"message\":\"current\"}", t))
	testing.expect_value(t, app.device_code, "ABCD-EFGH")
	testing.expect_value(t, app.device_uri, "https://www.microsoft.com/link")
	testing.expect_value(t, app.dialog.kind, Dialog_Kind.Sign_In)
}

@(test)
test_auth_required_does_not_close_active_sign_in :: proc(t: ^testing.T) {
	sync.mutex_lock(&keyboard_test_lock)
	defer sync.mutex_unlock(&keyboard_test_lock)
	sync.mutex_lock(&microsoft_test_lock)
	defer sync.mutex_unlock(&microsoft_test_lock)
	reset_microsoft_test_state()
	app.msa_request = 42
	open_dialog(.Sign_In, "Sign in with Microsoft")
	defer {
		close_dialog()
		reset_microsoft_test_state()
		delete(app.status)
		app.status = ""
		delete(ui.scroll)
		ui.scroll = nil
	}

	handle_event(test_event("{\"type\":\"auth_required\",\"request\":91,\"account\":\"ms-uuid\",\"name\":\"PlayerOne\",\"reason\":\"refresh token was revoked\",\"launched\":false}", t))

	testing.expect_value(t, app.dialog.kind, Dialog_Kind.Sign_In)
	testing.expect_value(t, app.msa_request, u64(42))
	testing.expect_value(t, app.dialog.account, "")
	testing.expect_value(t, app.status, "PlayerOne needs Microsoft sign-in again")
}

@(test)
test_microsoft_cancellation_is_status_not_error :: proc(t: ^testing.T) {
	sync.mutex_lock(&keyboard_test_lock)
	defer sync.mutex_unlock(&keyboard_test_lock)
	sync.mutex_lock(&microsoft_test_lock)
	defer sync.mutex_unlock(&microsoft_test_lock)
	reset_microsoft_test_state()
	app.msa_request = 42
	app.msa_cancel = 43
	replace(&app.device_code, "ABCD-EFGH")
	open_dialog(.Sign_In, "Sign in with Microsoft")
	defer {
		close_dialog()
		reset_microsoft_test_state()
		delete(app.status)
		app.status = ""
		delete(ui.scroll)
		ui.scroll = nil
	}

	handle_event(test_event("{\"type\":\"error\",\"request\":42,\"message\":\"Microsoft sign-in: sign-in cancelled\",\"kind\":\"cancelled\"}", t))

	testing.expect_value(t, app.msa_request, u64(0))
	testing.expect_value(t, app.msa_cancel, u64(0))
	testing.expect_value(t, app.device_code, "")
	testing.expect_value(t, app.error, "")
	testing.expect_value(t, app.status, "Microsoft sign-in cancelled")
	testing.expect_value(t, app.dialog.kind, Dialog_Kind.None)
}

@(test)
test_reauth_signin_sends_targeted_login_command :: proc(t: ^testing.T) {
	sync.mutex_lock(&keyboard_test_lock)
	defer sync.mutex_unlock(&keyboard_test_lock)
	sync.mutex_lock(&microsoft_test_lock)
	defer sync.mutex_unlock(&microsoft_test_lock)
	reset_microsoft_test_state()
	saved := with_fake_core()
	defer restore_core(saved)
	defer {
		close_dialog()
		reset_microsoft_test_state()
		delete(ui.scroll)
		ui.scroll = nil
	}
	app.msa = true

	start_microsoft_signin("ms-uuid")

	n, last := sent("login_microsoft")
	testing.expect_value(t, n, 1)
	testing.expect(t, strings.contains(last, `"account":"ms-uuid"`), "re-authentication targets only the prompting account")
	testing.expect(t, app.msa_request != 0, "the UI tracks the sign-in request")
	testing.expect_value(t, app.dialog.kind, Dialog_Kind.Sign_In)
}

@(test)
test_microsoft_cancel_sends_cancel_login_command :: proc(t: ^testing.T) {
	sync.mutex_lock(&microsoft_test_lock)
	defer sync.mutex_unlock(&microsoft_test_lock)
	reset_microsoft_test_state()
	saved := with_fake_core()
	defer restore_core(saved)
	defer reset_microsoft_test_state()
	app.msa_request = 42

	cancel_microsoft_signin()

	n, last := sent("cancel_login")
	testing.expect_value(t, n, 1)
	testing.expect(t, strings.contains(last, `"target":42`), "cancel is tagged with the sign-in request it belongs to")
	testing.expect(t, app.msa_cancel != 0, "the UI tracks the cancellation request")
}
