package ferro_ui

import "core:strings"
import "core:testing"

@(test)
test_diag_format_markdown :: proc(t: ^testing.T) {
	empty_desc := diag_format_markdown("   ", "## Environment\n", context.temp_allocator)
	testing.expect(t, strings.contains(empty_desc, "_Describe what happened"), "empty description should use placeholder")

	with_desc := diag_format_markdown("Crashed on launch", "## Environment\n", context.temp_allocator)
	testing.expect(t, strings.contains(with_desc, "## Summary\n\nCrashed on launch\n\n## Environment"), "custom description should be preserved")
}

@(test)
test_diag_open_issue_feedback :: proc(t: ^testing.T) {
	status_fail, err_fail := diag_open_issue_feedback(false, false)
	testing.expect_value(t, status_fail, "")
	testing.expect(t, strings.contains(err_fail, "couldn't copy"), "clipboard failure must report error")
	testing.expect(t, !strings.contains(err_fail, "copied to clipboard"), "clipboard failure must not claim it was copied")

	status_ok, err_ok := diag_open_issue_feedback(true, false)
	testing.expect_value(t, err_ok, "")
	testing.expect(t, strings.contains(status_ok, "copied to clipboard — paste it if the form is empty"), "success status must guide user to paste")

	status_trunc, err_trunc := diag_open_issue_feedback(true, true)
	testing.expect_value(t, err_trunc, "")
	testing.expect(t, strings.contains(status_trunc, "copied to clipboard — paste it if the form is empty"), "truncated status must guide user to paste")
}

@(test)
test_diag_part_tab_label :: proc(t: ^testing.T) {
	crash := Bundle_Part{path = "logs/crash-2026-12-06.txt", label = "crash-2026-12-06.txt"}
	testing.expect_value(t, diag_part_tab_label(crash), "crash report")

	summary := Bundle_Part{path = "summary.json", label = "summary.json"}
	testing.expect_value(t, diag_part_tab_label(summary), "summary.json")
}
