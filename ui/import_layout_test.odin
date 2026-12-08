package ferro_ui

import "core:testing"

@(test)
test_import_row_checkboxes_do_not_overlap :: proc(t: ^testing.T) {
	links := []Import_External_Link{{path = "one"}, {path = "two"}, {path = "three", refused = true}}
	actionable := import_actionable_link_count(links[:])
	testing.expect_value(t, actionable, 2)

	row_h := import_row_height(1, len(links), actionable)
	row := Rect{0, 0, 500, row_h}
	select, include_links := import_row_control_rects(row, 1)
	testing.expect(t, select.y + select.h <= include_links.y, "the select checkbox must sit above the links opt-in")
	testing.expect(t, include_links.y + include_links.h <= row.y + row.h, "the links opt-in must stay inside its row")

	all_refused := []Import_External_Link{{path = "one", refused = true}}
	testing.expect_value(t, import_actionable_link_count(all_refused[:]), 0)
	testing.expect_value(t, import_row_height(1, 1, 0), f32(98))
	testing.expect_value(t, import_row_height(1, 0, 0), f32(58))
	testing.expect_value(t, import_row_height(1, 3, 3), f32(58 + 4 * 20 + 28))
}

@(test)
test_import_paths_drop_verbatim_prefixes :: proc(t: ^testing.T) {
	testing.expect_value(t, import_display_path(`\\?\C:\Users\me\Documents\MyStuff`), `C:\Users\me\Documents\MyStuff`)
	testing.expect_value(t, import_display_path(`\\?\UNC\server\share\MyStuff`), `\\server\share\MyStuff`)
	testing.expect_value(t, import_display_path(`C:\Users\me\MyStuff`), `C:\Users\me\MyStuff`)
}

@(test)
test_import_target_truncation_keeps_the_tail :: proc(t: ^testing.T) {
	font: Font
	font.count = NUM_CHARS
	for i in 0 ..< NUM_CHARS {
		font.chars[i].xadvance = 1
	}
	testing.expect_value(t, fit_text_left(&font, `C:\Users\me\Documents\MyStuff`, 10), `...MyStuff`)
	testing.expect_value(t, fit_text_left(&font, `C:\short`, 20), `C:\short`)
}


@(test)
test_import_warnings_queue_every_warning_with_a_per_instance_cap :: proc(t: ^testing.T) {
	warnings := []string{"one", "two", "three", "four", "five", "six", "seven"}
	details := import_warning_details("Prism Three Links", warnings[:])
	testing.expect_value(t, len(details), 6)
	testing.expect_value(t, details[0], "Prism Three Links: one")
	testing.expect_value(t, details[4], "Prism Three Links: five")
	testing.expect_value(t, details[5], "Prism Three Links: +2 more")

	fewer := import_warning_details("Prism Three Links", warnings[:3])
	testing.expect_value(t, len(fewer), 3)
	testing.expect_value(t, fewer[2], "Prism Three Links: three")
}
