package ferro_ui

// "Report a problem" dialog: collects redacted diagnostics from the core, shows an editable title,
// multi-line description, live redacted preview of report.md and every extra file in the bundle,
// saves the exact previewed snapshot as a `.zip` bundle, and asks the core for the bounded GitCafe
// new-issue URL. Nothing is ever sent without clicking submit.

import "core:encoding/json"
import "core:fmt"
import "core:strings"
import win "core:sys/windows"
import "core:unicode/utf8"

Bundle_Part :: struct {
	path:    string,
	label:   string,
	bytes:   u64,
	content: string,
}

Diagnostics_View :: struct {
	request:          u64,
	save_request:     u64,
	url_request:      u64,
	loading:          bool,
	saving:           bool,
	opening:          bool,
	snapshot_id:      string,
	instance:         string,
	instance_name:    string,
	summary_line:     string,
	body_details:     string,
	has_crash_report: bool,
	problem_count:    int,
	error_count:      int,
	url_truncated:    bool,
	extra_error:      string,
	title:            Text_Field,
	description:      Text_Field,
	title_edited:     bool,
	saved_note:       string,
	bundle_extras:    [dynamic]Bundle_Part,
	bundle_note:      string,
	active_part:      int, // 0 = report.md, 1.. = bundle_extras[active_part - 1]
	cached_part:      int,
	cached_wrap_w:    f32,
	cached_lines:     [dynamic]string,
	store:            Store,
}

open_report_problem :: proc(instance := "", extra_error := "") {
	d := &app.diag
	open_dialog(.Report_Problem, "Report a problem", instance)
	a := store_reset(&d.store)
	d.loading = true
	d.saving = false
	d.opening = false
	d.save_request = 0
	d.url_request = 0
	d.snapshot_id = ""
	d.instance = strings.clone(instance, a)
	d.instance_name = ""
	d.summary_line = ""
	d.body_details = ""
	d.has_crash_report = false
	d.problem_count = 0
	d.error_count = 0
	d.url_truncated = false
	d.title_edited = false
	d.saved_note = ""
	clear(&d.bundle_extras)
	d.bundle_note = ""
	d.active_part = 0
	d.cached_part = -1
	d.cached_wrap_w = 0
	clear(&d.cached_lines)
	strings.builder_reset(&d.title.text)
	strings.builder_reset(&d.description.text)
	scroll_reset("diag-preview")
	scroll_reset("diag-desc")

	err_text := extra_error
	if err_text == "" {
		if app.core_error != "" {
			err_text = app.core_error
		} else if app.error != "" {
			err_text = app.error
		}
	}
	d.extra_error = strings.clone(err_text, a)
	extras := make([dynamic]string, context.temp_allocator)
	if d.extra_error != "" {append(&extras, d.extra_error)}

	d.request = send(struct {
		op:           string,
		instance:     Maybe(string),
		extra_errors: []string,
	} {"collect_diagnostics", instance if instance != "" else nil, extras[:]})
}

diag_part_tab_label :: proc(part: Bundle_Part) -> string {
	if strings.has_prefix(part.label, "crash-") {
		return "crash report"
	}
	return part.label
}

on_diagnostics :: proc(e: json.Object, request: u64) {
	d := &app.diag
	if request != d.request {
		return
	}
	d.request = 0
	d.loading = false
	a := store_allocator(&d.store)
	d.snapshot_id = strings.clone(jstr(e, "snapshot_id"), a)
	d.instance = strings.clone(jstr(e, "instance"), a)
	d.instance_name = strings.clone(jstr(e, "instance_name"), a)
	d.summary_line = strings.clone(jstr(e, "summary_line"), a)
	d.body_details = strings.clone(jstr(e, "body_details"), a)
	d.has_crash_report = jbool(e, "has_crash_report")
	d.problem_count = int(jnum(e, "problem_count"))
	d.error_count = int(jnum(e, "error_count"))
	d.url_truncated = jbool(e, "initial_url_truncated")
	clear(&d.bundle_extras)
	d.active_part = 0
	d.cached_part = -1
	clear(&d.cached_lines)

	extra_names := make([dynamic]string, context.temp_allocator)
	for v in jarr(e, "bundle_extras") {
		o := v.(json.Object) or_continue
		part := Bundle_Part{
			path    = strings.clone(jstr(o, "path"), a),
			label   = strings.clone(jstr(o, "label"), a),
			bytes   = u64(jnum(o, "bytes")),
			content = strings.clone(jstr(o, "content"), a),
		}
		append(&d.bundle_extras, part)
		append(&extra_names, fmt.tprintf("%s (%s)", part.path, format_bytes(part.bytes)))
	}
	if len(extra_names) > 0 {
		d.bundle_note = strings.clone(
			concat({"The bundle also includes: ", strings.join(extra_names[:], ", ", context.temp_allocator)}),
			a,
		)
	} else {
		d.bundle_note = ""
	}
	if !d.title_edited && len(strings.to_string(d.title.text)) == 0 {
		strings.write_string(&d.title.text, jstr(e, "suggested_title"))
	}
}

on_diagnostics_saved :: proc(e: json.Object, request: u64) {
	d := &app.diag
	if request != d.save_request {
		return
	}
	d.save_request = 0
	d.saving = false
	bytes := u64(jnum(e, "bytes"))
	a := store_allocator(&d.store)
	d.saved_note = strings.clone(fmt.tprintf("Saved bundle (%s)", format_bytes(bytes)), a)
	set_status(fmt.tprintf("Saved diagnostics bundle (%s)", format_bytes(bytes)))
}

diag_open_issue_feedback :: proc(copied, truncated: bool) -> (status: string, err: string) {
	if !copied {
		return "", "Opened GitCafe, but couldn't copy the report to clipboard"
	}
	if truncated {
		return "Opened GitCafe (short URL — attach saved zip; copied to clipboard — paste it if the form is empty)", ""
	}
	return "Opened GitCafe (copied to clipboard — paste it if the form is empty)", ""
}

on_diagnostics_issue_url :: proc(e: json.Object, request: u64) {
	d := &app.diag
	if request != d.url_request {
		return
	}
	d.url_request = 0
	d.opening = false
	url := jstr(e, "url")
	body := jstr(e, "body")
	truncated := jbool(e, "truncated")
	d.url_truncated = truncated

	copied := copy_to_clipboard(body)
	open_path(url)
	status, err := diag_open_issue_feedback(copied, truncated)
	if err != "" {
		replace(&app.error, err)
	} else if status != "" {
		set_status(status)
	}
}

diag_format_markdown :: proc(description, details: string, allocator := context.temp_allocator) -> string {
	desc := strings.trim_space(description)
	if desc == "" {
		desc = "_Describe what happened and how to reproduce it._"
	}
	return strings.concatenate({"## Summary\n\n", desc, "\n\n", details}, allocator)
}

// Reads plain Unicode text from the Windows clipboard for Ctrl+V in multi-line fields.
read_clipboard_text :: proc(allocator := context.temp_allocator) -> (string, bool) {
	if !win.OpenClipboard(app.hwnd) {
		return "", false
	}
	defer win.CloseClipboard()
	handle := win.GetClipboardData(win.CF_UNICODETEXT)
	if handle == nil {
		return "", false
	}
	locked := win.GlobalLock(win.HGLOBAL(handle))
	if locked == nil {
		return "", false
	}
	defer win.GlobalUnlock(win.HGLOBAL(handle))
	ptr := ([^]u16)(locked)
	n := 0
	for n < 16384 && ptr[n] != 0 {n += 1}
	text, err := win.utf16_to_utf8(ptr[:n], allocator)
	return text, err == nil
}

// Wraps `text` (preserving explicit newlines) into visual lines that fit `max_w`.
wrap_multiline :: proc(font: ^Font, text: string, max_w: f32, allocator := context.temp_allocator) -> []string {
	out := make([dynamic]string, allocator)
	if len(text) == 0 {
		return out[:]
	}
	pos := 0
	for pos <= len(text) {
		nl := strings.index_byte(text[pos:], '\n')
		para := text[pos:] if nl < 0 else text[pos:pos + nl]
		para = strings.trim_right(para, "\r")
		if len(para) == 0 {
			append(&out, "")
		} else {
			rest := para
			for len(rest) > 0 {
				if text_width(font, rest) <= max_w {
					append(&out, rest)
					break
				}
				w: f32
				cut := 0
				last_space := -1
				for r, i in rest {
					adv := font.chars[glyph_index(font, r)].xadvance
					if w + adv > max_w && i > 0 {
						cut = i
						break
					}
					w += adv
					if r == ' ' {last_space = i}
				}
				if cut == 0 {
					// Even a single glyph wider than max_w: consume one rune to make progress.
					_, size := utf8.decode_rune_in_string(rest)
					cut = max(size, 1)
				} else if last_space > 0 {
					cut = last_space
				}
				append(&out, rest[:cut])
				rest = rest[cut:]
				if last_space > 0 && len(rest) > 0 && rest[0] == ' ' {
					rest = rest[1:]
				}
			}
		}
		if nl < 0 {break}
		pos += nl + 1
	}
	return out[:]
}

// Multi-line editable text box with word wrap, scrolling, Enter for newline, and Ctrl+V paste.
text_area :: proc(g: ^Gfx, fonts: ^Fonts, t: ^Theme, field: ^Text_Field, placeholder: string, scroll_key: string, r: Rect) {
	s := ui.scale
	wid := id(concat({"field:", placeholder}))
	_, hovered, _ := interact(wid, r)
	if hovered {
		ui.cursor = .Text
		if ui.mouse_pressed {ui.focus = wid}
	}
	focused := ui.focus == wid
	if focused {
		for &k in ui.keys {
			if !k.consumed && k.ctrl && k.vk == 'V' {
				k.consumed = true
				if clip, ok := read_clipboard_text(); ok {
					for ch in clip {
						if ch == '\r' {continue}
						if ch == '\n' || ch >= ' ' {strings.write_rune(&field.text, ch)}
					}
					ui.clicked = true
				}
			}
		}
		for ch in ui.typed {
			switch ch {
			case '\b':
				str := strings.to_string(field.text)
				if len(str) > 0 {
					_, size := utf8.decode_last_rune_in_string(str)
					resize(&field.text.buf, len(str) - size)
				}
			case '\r', '\n':
				strings.write_byte(&field.text, '\n')
			case:
				if ch >= ' ' {strings.write_rune(&field.text, ch)}
			}
		}
	}
	field_box(g, t, r, focused)
	pad := 10 * s
	inner := Rect{r.x + pad, r.y + 8 * s, r.w - 2 * pad, r.h - 16 * s}
	offset := scroll_begin(g, scroll_key, inner)
	text := strings.to_string(field.text)
	line_h := fonts.body.height + 4 * s
	y := inner.y + offset
	if len(text) == 0 && !focused {
		draw_text(g, &fonts.body, placeholder, inner.x, y, t.colors.text_muted)
		scroll_end(g, t, scroll_key, inner, line_h)
		return
	}
	lines := wrap_multiline(&fonts.body, text, inner.w - 10 * s)
	if len(lines) == 0 {
		if focused {
			fill(g, {inner.x, y, 1.5 * s, fonts.body.height}, t.colors.accent)
		}
		scroll_end(g, t, scroll_key, inner, line_h)
		return
	}
	for line, idx in lines {
		if y + line_h >= inner.y && y <= inner.y + inner.h {
			w := draw_text(g, &fonts.body, line, inner.x, y, slot_text(.Input))
			if focused && idx == len(lines) - 1 {
				fill(g, {inner.x + w + 1, y, 1.5 * s, fonts.body.height}, t.colors.accent)
			}
		}
		y += line_h
	}
	scroll_end(g, t, scroll_key, inner, f32(len(lines)) * line_h)
}

dialog_report_problem :: proc(inner: Rect) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	c := &t.colors
	d := &app.diag

	page_title("Report a problem", inner)
	if d.instance_name != "" {
		badge := concat({"Instance: ", d.instance_name})
		bw := text_width(&fonts.body, badge)
		muted(badge, inner.x + inner.w - min(bw, inner.w * 0.45), inner.y + 6 * s)
	}
	y := inner.y + fonts.title.height + 14 * s
	muted(
		fit_text(&fonts.body, "Tokens, emails, usernames and server IPs are redacted. Nothing is sent until you submit on GitCafe.", inner.w),
		inner.x,
		y,
	)
	y += fonts.body.height + 12 * s

	// Editable title
	section_label("TITLE", inner.x, y)
	y += fonts.strong.height + 5 * s
	before_title := len(strings.to_string(d.title.text))
	text_field(g, fonts, t, &d.title, "Short summary of the problem", {inner.x, y, inner.w, 36 * s})
	if len(strings.to_string(d.title.text)) != before_title {d.title_edited = true}
	y += 44 * s

	// Editable description
	section_label("DESCRIPTION", inner.x, y)
	y += fonts.strong.height + 5 * s
	desc_h := 72 * s
	text_area(g, fonts, t, &d.description, "Describe what happened", "diag-desc", {inner.x, y, inner.w, desc_h})
	y += desc_h + 12 * s

	// Redacted preview header + bundle contents disclosure and file selector
	section_label("PREVIEW (REDACTED)", inner.x, y)
	if d.summary_line != "" {
		sw := text_width(&fonts.body, d.summary_line)
		muted(fit_text(&fonts.body, d.summary_line, inner.w * 0.65), inner.x + inner.w - min(sw, inner.w * 0.65), y)
	}
	y += fonts.strong.height + 4 * s

	if !d.loading && len(d.bundle_extras) > 0 {
		if d.bundle_note != "" {
			muted(fit_text(&fonts.body, d.bundle_note, inner.w), inner.x, y)
			y += fonts.body.height + 6 * s
		}
		tab_labels := make([dynamic]string, context.temp_allocator)
		append(&tab_labels, "report.md")
		for part in d.bundle_extras {
			append(&tab_labels, diag_part_tab_label(part))
		}
		picked := tabs(g, fonts, t, tab_labels[:], d.active_part, inner.x, y)
		if picked != d.active_part {
			d.active_part = picked
			scroll_reset("diag-preview")
		}
		y += fonts.body.height + 12 * s
	} else {
		y += 2 * s
	}

	footer_h := 42 * s
	note_h := fonts.body.height + 10 * s
	preview_box := Rect{inner.x, y, inner.w, max(110 * s, inner.y + inner.h - footer_h - note_h - 10 * s - y)}
	draw_slot(g, .Log, preview_box)

	title_str := strings.trim_space(strings.to_string(d.title.text))
	if title_str == "" {title_str = "Bug report"}
	desc_str := strings.to_string(d.description.text)
	full_body := diag_format_markdown(desc_str, d.body_details)
	preview_md := concat({"# ", title_str, "\n\n", full_body})

	pad := 10 * s
	pinner := Rect{preview_box.x + pad, preview_box.y + 8 * s, preview_box.w - 2 * pad, preview_box.h - 16 * s}
	offset := scroll_begin(g, "diag-preview", pinner)
	line_h := fonts.mono.height + 4 * s
	if d.loading {
		muted("Collecting redacted diagnostics...", pinner.x, pinner.y + offset)
		scroll_end(g, t, "diag-preview", pinner, line_h)
	} else {
		wrap_w := pinner.w - 10 * s
		lines: []string
		if d.active_part == 0 || d.active_part > len(d.bundle_extras) {
			lines = wrap_multiline(&fonts.mono, preview_md, wrap_w)
		} else {
			if d.cached_part != d.active_part || d.cached_wrap_w != wrap_w {
				clear(&d.cached_lines)
				wrapped := wrap_multiline(&fonts.mono, d.bundle_extras[d.active_part - 1].content, wrap_w, context.temp_allocator)
				append(&d.cached_lines, ..wrapped)
				d.cached_part = d.active_part
				d.cached_wrap_w = wrap_w
			}
			lines = d.cached_lines[:]
		}
		py := pinner.y + offset
		for line in lines {
			if py + line_h >= pinner.y && py <= pinner.y + pinner.h {
				color := slot_text(.Log)
				if d.active_part == 0 {
					if strings.has_prefix(line, "#") {
						color = c.text
					} else if strings.has_prefix(line, "<details>") || strings.has_prefix(line, "</details>") || strings.has_prefix(line, "<summary>") {
						color = c.text_muted
					}
				}
				draw_text(g, &fonts.mono, line, pinner.x, py, color)
			}
			py += line_h
		}
		scroll_end(g, t, "diag-preview", pinner, f32(len(lines)) * line_h)
	}

	// Status / URL-limit hint
	ny := preview_box.y + preview_box.h + 8 * s
	if d.saved_note != "" {
		draw_text(g, &fonts.body, d.saved_note, inner.x, ny, c.success)
	} else if !d.loading && d.url_truncated {
		draw_text(
			g,
			&fonts.body,
			fit_text(&fonts.body, "Long report: GitCafe URL uses the short summary; save and attach the zip. Copied to clipboard — paste it if the form is empty.", inner.w),
			inner.x,
			ny,
			c.warning,
		)
	} else {
		muted(fit_text(&fonts.body, "Opening GitCafe copies the report to your clipboard — paste it if the form is empty.", inner.w), inner.x, ny)
	}

	// Footer actions
	by := inner.y + inner.h - footer_h
	if button(g, fonts, t, "Copy markdown", {inner.x, by, 152 * s, footer_h}, .Ghost, icon = Icon.Copy) && !d.loading {
		if copy_to_clipboard(full_body) {
			set_status("Copied report markdown")
		} else {
			replace(&app.error, "Couldn't copy report markdown to clipboard")
		}
	}

	open_w := 196 * s
	save_w := 148 * s
	close_w := 88 * s
	gap := 10 * s
	ox := inner.x + inner.w - open_w
	sx := ox - gap - save_w
	cx := sx - gap - close_w

	if button(g, fonts, t, "Close", {cx, by, close_w, footer_h}, .Ghost) {
		close_dialog()
	}
	save_label := "Saving..." if d.saving else "Save bundle..."
	if button(g, fonts, t, save_label, {sx, by, save_w, footer_h}, .Secondary, icon = Icon.Storage) && !d.loading && !d.saving && d.snapshot_id != "" {
		default_name := concat({"ferro-diagnostics-", d.instance, ".zip"}) if d.instance != "" else "ferro-diagnostics.zip"
		if path, picked := file_dialog(save = true, default_name = default_name, filter = "Zip archive (*.zip)\x00*.zip\x00", ext = "zip"); picked {
			d.saving = true
			d.save_request = send(struct {
				op:          string,
				snapshot_id: string,
				path:        string,
				title:       string,
				description: string,
			} {"save_diagnostics_bundle", d.snapshot_id, path, title_str, desc_str})
		}
	}
	open_label := "Opening..." if d.opening else "Open issue on GitCafe"
	if button(g, fonts, t, open_label, {ox, by, open_w, footer_h}, .Primary, icon = Icon.External) && !d.loading && !d.opening && d.snapshot_id != "" {
		d.opening = true
		d.url_request = send(struct {
			op:          string,
			snapshot_id: string,
			title:       string,
			description: string,
		} {"build_diagnostics_issue_url", d.snapshot_id, title_str, desc_str})
	}
}
