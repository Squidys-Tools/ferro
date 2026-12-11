package ferro_ui

import "core:sync"
import "core:testing"

// Review finding: a click that got "Already checking for updates" left `check_request` set forever, so the running
// check's result was never reported and the click's request id lingered. The running check now answers the click.
@(test)
test_already_checking_hands_the_click_to_the_running_check :: proc(t: ^testing.T) {
	sync.mutex_lock(&keyboard_test_lock)
	defer sync.mutex_unlock(&keyboard_test_lock)
	old := app.update
	app.update = {}
	defer {
		clear_update_strings()
		app.update = old
		replace(&app.status, "")
	}
	app.update.check_request = 101
	replace(&app.status, "")

	handle_event(test_event("{\"type\":\"launcher_update\",\"request\":101,\"phase\":\"checking\",\"current\":\"0.1.0\",\"message\":\"Already checking for updates\",\"supported\":true}", t))
	testing.expect_value(t, app.update.check_request, u64(0))
	testing.expect_value(t, app.update.follow_check, true)
	testing.expect_value(t, app.status, "Already checking for updates")

	// Progress from the running (automatic, request 0) check is not the answer yet.
	handle_event(test_event("{\"type\":\"launcher_update\",\"request\":0,\"phase\":\"checking\",\"current\":\"0.1.0\",\"supported\":true}", t))
	testing.expect_value(t, app.update.follow_check, true)

	// Its result is reported to the user who clicked, once.
	handle_event(test_event("{\"type\":\"launcher_update\",\"request\":0,\"phase\":\"up_to_date\",\"current\":\"0.1.0\",\"supported\":true}", t))
	testing.expect_value(t, app.update.follow_check, false)
	testing.expect_value(t, app.status, "ferro 0.1.0 is up to date")

	// A later automatic result stays quiet.
	replace(&app.status, "")
	handle_event(test_event("{\"type\":\"launcher_update\",\"request\":0,\"phase\":\"up_to_date\",\"current\":\"0.1.0\",\"supported\":true}", t))
	testing.expect_value(t, app.status, "")
}

// A check error while an update is already staged must not raise a toast (the core keeps the Ready state).
@(test)
test_automatic_check_errors_stay_quiet :: proc(t: ^testing.T) {
	sync.mutex_lock(&keyboard_test_lock)
	defer sync.mutex_unlock(&keyboard_test_lock)
	old := app.update
	app.update = {}
	defer {
		clear_update_strings()
		app.update = old
		replace(&app.error, "")
	}
	replace(&app.error, "")

	handle_event(test_event("{\"type\":\"launcher_update\",\"request\":0,\"phase\":\"error\",\"current\":\"0.1.0\",\"message\":\"offline\",\"supported\":true}", t))
	testing.expect_value(t, app.error, "")
	handle_event(test_event("{\"type\":\"launcher_update\",\"request\":0,\"phase\":\"ready\",\"version\":\"0.2.0\",\"current\":\"0.1.0\",\"supported\":true}", t))
	testing.expect_value(t, app.error, "")
}

clear_update_strings :: proc() {
	u := &app.update
	for f in ([]^string{&u.phase, &u.current, &u.channel, &u.version, &u.url, &u.message, &u.reason, &u.updated_from, &u.dismissed}) {
		replace(f, "")
	}
}

// A manual check that finds only the version that failed to start before: a warning, and the click is answered.
@(test)
test_a_failed_version_is_reported_and_ends_the_check :: proc(t: ^testing.T) {
	sync.mutex_lock(&keyboard_test_lock)
	defer sync.mutex_unlock(&keyboard_test_lock)
	old := app.update
	app.update = {}
	defer {
		clear_update_strings()
		app.update = old
		replace(&app.status, "")
		app.status_warning = false
	}
	app.update.check_request = 55
	handle_event(test_event("{\"type\":\"launcher_update\",\"request\":55,\"phase\":\"failed\",\"version\":\"0.2.0\",\"current\":\"0.1.0\",\"message\":\"the new version exited during startup (code 1)\",\"last_check\":1765000000,\"supported\":true}", t))
	testing.expect_value(t, app.update.check_request, u64(0))
	testing.expect_value(t, app.update.phase, "failed")
	testing.expect_value(t, app.update.last_check, i64(1765000000))
	testing.expect(t, app.status_warning)
	testing.expect_value(t, app.status, "ferro 0.2.0 failed to start before, so it isn't offered again. Waiting for a newer version.")
}
