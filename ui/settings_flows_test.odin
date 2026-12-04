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
