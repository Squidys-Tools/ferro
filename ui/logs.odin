package ferro_ui

// The instance Logs tab, laid out like OneClient's: a log picker with open/folder/refresh/clear, what went wrong
// (problems the core recognised, each with a fix where there is one), search and level filters, and the log
// itself in a monospace, virtualised view that follows the game while it runs.

import "core:encoding/json"
import "core:fmt"
import "core:path/filepath"
import "core:strings"
import win "core:sys/windows"
import "core:time"

Log_Level :: enum u8 {
	Error,
	Warn,
	Info,
	Debug,
	Other,
}

Log_Line :: struct {
	text:  string,
	level: Log_Level,
}

Log_Source :: struct {
	id, name, kind: string,
	size:           u64,
}

Log_Problem :: struct {
	kind, title, detail:  string,
	action:               string, // "", "install_project", "open_settings"
	project_id, project:  string,
	line:                 int, // index into `lines`
}

Log_View :: struct {
	instance:      string,
	source:        string, // id of the log shown
	sources:       [dynamic]Log_Source,
	sources_store: Store,
	lines:         [dynamic]Log_Line,
	problems:      [dynamic]Log_Problem,
	store:         Store, // strings of `lines` and `problems`
	end, size:     u64,
	truncated:     bool,
	request:       u64, // read in flight
	list_request:  u64,
	read_from:     u64, // offset of the read in flight
	loaded:        bool,
	search:        Text_Field,
	level:         int, // filter: 0 all, 1 errors, 2 warnings, 3 info, 4 debug
	visible:       [dynamic]i32, // indices of lines that pass the filters
	visible_key:   string,
	follow:        bool, // stick to the bottom as lines arrive
	jump:          int, // line to scroll to on the next frame, -1 = none
	highlight:     int,
	polled_at:     time.Tick,
	polling:       bool,
}

LOG_LEVELS := [?]string{"All", "Errors", "Warnings", "Info", "Debug"}
LOG_POLL_TIMER :: 2

logs_open :: proc(instance: string) {
	l := &app.logs
	replace(&l.instance, instance)
	replace(&l.source, "")
	clear(&l.sources)
	logs_reset()
	strings.builder_reset(&l.search.text)
	l.level = 0
	l.list_request = send(struct {op, instance: string} {"list_logs", instance})
}

logs_reset :: proc() {
	l := &app.logs
	store_reset(&l.store)
	clear(&l.lines)
	clear(&l.problems)
	l.end, l.size, l.truncated, l.loaded = 0, 0, false, false
	l.jump, l.highlight = -1, -1
	replace(&l.visible_key, "")
}

logs_read :: proc(offset: u64) {
	l := &app.logs
	if l.source == "" {
		return
	}
	l.read_from = offset
	l.polled_at = time.tick_now()
	l.request = send(struct {
		op, instance, source: string,
		offset:               u64,
	} {"read_log", l.instance, l.source, offset})
}

logs_select :: proc(source: string) {
	l := &app.logs
	replace(&l.source, source)
	logs_reset()
	l.follow = logs_source_kind(source) != "crash"
	scroll_reset("log")
	logs_read(0)
}

logs_source_kind :: proc(id: string) -> string {
	for s in app.logs.sources {
		if s.id == id {return s.kind}
	}
	return ""
}

on_logs :: proc(e: json.Object) {
	l := &app.logs
	if jstr(e, "instance") != l.instance {
		return
	}
	a := store_reset(&l.sources_store)
	clear(&l.sources)
	for v in jarr(e, "sources") {
		o := v.(json.Object) or_continue
		append(&l.sources, Log_Source{strings.clone(jstr(o, "id"), a), strings.clone(jstr(o, "name"), a), strings.clone(jstr(o, "kind"), a), u64(jnum(o, "size"))})
	}
	still_there := false
	for s in l.sources {
		if s.id == l.source {still_there = true}
	}
	if !still_there && len(l.sources) > 0 {
		logs_select(l.sources[0].id)
	} else if len(l.sources) == 0 {
		replace(&l.source, "")
		l.loaded = true
	}
}

on_log_chunk :: proc(e: json.Object, request: u64) {
	l := &app.logs
	if jstr(e, "instance") != l.instance || jstr(e, "source") != l.source {
		return
	}
	if request == l.request {l.request = 0}
	start := u64(jnum(e, "start"))
	// A fresh read, or the file shrank (cleared, or a new game run): start over.
	if l.read_from == 0 || start < l.end || !l.loaded {
		logs_reset()
	}
	a := store_allocator(&l.store)
	base := len(l.lines)
	for v in jarr(e, "lines") {
		o := v.(json.Object) or_continue
		level: Log_Level
		switch jstr(o, "level") {
		case "error": level = .Error
		case "warn": level = .Warn
		case "info": level = .Info
		case "debug": level = .Debug
		case: level = .Other
		}
		append(&l.lines, Log_Line{strings.clone(jstr(o, "text"), a), level})
	}
	for v in jarr(e, "problems") {
		o := v.(json.Object) or_continue
		title := jstr(o, "title")
		known := false
		for p in l.problems {
			if p.title == title {known = true}
		}
		if known {continue}
		action := o["action"].(json.Object) or_else nil
		append(&l.problems, Log_Problem {
			kind = strings.clone(jstr(o, "kind"), a),
			title = strings.clone(title, a),
			detail = strings.clone(jstr(o, "detail"), a),
			action = strings.clone(jstr(action, "type"), a),
			project_id = strings.clone(jstr(action, "project_id"), a),
			project = strings.clone(jstr(action, "name"), a),
			line = base + int(jnum(o, "line")),
		})
	}
	l.end = u64(jnum(e, "end"))
	l.size = u64(jnum(e, "size"))
	for s, i in l.sources {
		if s.id == l.source {l.sources[i].size = l.size}
	}
	l.truncated = l.truncated || jbool(e, "truncated")
	l.loaded = true
}

// Keeps reading new lines once a second while this instance's game is running and its live log is open.
logs_poll :: proc(inst: Instance) {
	l := &app.logs
	kind := logs_source_kind(l.source)
	live := (kind == "game" || kind == "latest") && app.launch.instance == inst.id && (app.launch.running || app.launch.request != 0)
	if live && !l.polling {
		win.SetTimer(app.hwnd, LOG_POLL_TIMER, 1000, nil)
		l.polling = true
	} else if !live && l.polling {
		win.KillTimer(app.hwnd, LOG_POLL_TIMER)
		l.polling = false
	}
	if live && l.request == 0 && time.duration_milliseconds(time.tick_since(l.polled_at)) >= 900 {
		logs_read(l.end)
	}
}

logs_stop_polling :: proc() {
	if app.logs.polling {
		win.KillTimer(app.hwnd, LOG_POLL_TIMER)
		app.logs.polling = false
	}
}

copy_to_clipboard :: proc(text: string) -> bool {
	wide := win.utf8_to_utf16(text, context.temp_allocator)
	if !win.OpenClipboard(app.hwnd) {
		return false
	}
	defer win.CloseClipboard()
	win.EmptyClipboard()
	mem := win.GlobalAlloc(win.GMEM_MOVEABLE, uint((len(wide) + 1) * 2))
	if mem == nil {
		return false
	}
	p := ([^]u16)(win.GlobalLock(win.HGLOBAL(mem)))
	copy(p[:len(wide)], wide)
	p[len(wide)] = 0
	win.GlobalUnlock(win.HGLOBAL(mem))
	return win.SetClipboardData(win.CF_UNICODETEXT, win.HANDLE(mem)) != nil
}

// Indices of the lines that pass the search and level filter, rebuilt only when something changed.
logs_visible :: proc() -> []i32 {
	l := &app.logs
	query := strings.to_lower(strings.trim_space(strings.to_string(l.search.text)), context.temp_allocator)
	key := fmt.tprintf("%s|%d|%d", query, l.level, len(l.lines))
	if key == l.visible_key {
		return l.visible[:]
	}
	replace(&l.visible_key, key)
	clear(&l.visible)
	wanted := [5]Log_Level{.Other, .Error, .Warn, .Info, .Debug}
	for line, i in l.lines {
		if l.level != 0 && line.level != wanted[l.level] {continue}
		if query != "" && !strings.contains(strings.to_lower(line.text, context.temp_allocator), query) {continue}
		append(&l.visible, i32(i))
	}
	return l.visible[:]
}

tab_logs :: proc(r: Rect, inst: Instance) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	c := &t.colors
	l := &app.logs
	if l.instance != inst.id {logs_open(inst.id)}
	logs_poll(inst)

	// Toolbar: which log, open it, its size; folder, refresh and clear on the right.
	y := r.y
	current: Log_Source
	for src in l.sources {
		if src.id == l.source {current = src}
	}
	picker := Rect{r.x, y, min(280 * s, r.w * 0.3), 40 * s}
	if len(l.sources) > 0 {
		clicked, hovered, _ := interact(id("logs:picker"), picker)
		draw_slot(g, .Input_Focus if app.menu == .Log_Source else (.Button_Hover if hovered else .Input), picker)
		draw_text(g, &fonts.body, fit_text(&fonts.body, current.name, picker.w - 44 * s), picker.x + 14 * s, picker.y + (picker.h - fonts.body.height) / 2, c.text)
		glyph(g, .Chevron_Down, picker.x + picker.w - 20 * s, picker.y + picker.h / 2, c.text_muted, small = true)
		if clicked {
			app.menu = .Log_Source
			app.menu_anchor = picker
		}
		x := picker.x + picker.w + 10 * s
		if button(g, fonts, t, "Open log", {x, y, 124 * s, 40 * s}, icon = Icon.External) {
			open_path(filepath.join({inst.dir, current.id}, context.temp_allocator) or_else "")
		}
		muted(concat({format_bytes(l.size if l.loaded else current.size), " on disk"}), x + 136 * s, y + (40 * s - fonts.body.height) / 2)
	}
	bx := r.x + r.w
	can_clear := current.kind == "game" || current.kind == "latest"
	if can_clear {
		bx -= 120 * s
		if button(g, fonts, t, "Clear log", {bx, y, 120 * s, 40 * s}, icon = Icon.Delete) && l.request == 0 {
			l.read_from = 0
			l.request = send(struct {op, instance, source: string} {"clear_log", inst.id, l.source})
		}
		bx -= 8 * s
	}
	bx -= 40 * s
	if icon_button(.Refresh, {bx, y, 40 * s, 40 * s}, "logs-refresh") {
		l.list_request = send(struct {op, instance: string} {"list_logs", inst.id})
		logs_read(0)
	}
	bx -= 48 * s
	if icon_button(.Folder, {bx, y, 40 * s, 40 * s}, "logs-folder") {
		dir := filepath.dir(filepath.join({inst.dir, current.id}, context.temp_allocator) or_else inst.dir)
		open_path(dir if current.id != "" else inst.dir)
	}
	y += 52 * s

	if len(l.sources) == 0 {
		muted("No logs yet. They appear here once the game has run." if l.loaded || l.list_request == 0 else "Loading...", r.x, y + 8 * s)
		return
	}

	// What went wrong, with a fix where there is one.
	shown := min(len(l.problems), 3)
	for p in l.problems[:shown] {
		row := Rect{r.x, y, r.w, 62 * s}
		draw_slot(g, .Panel, row)
		severe := p.kind == "crash" || p.kind == "missing_mod" || p.kind == "out_of_memory" || p.kind == "incompatible"
		glyph(g, .Warning, row.x + 24 * s, row.y + row.h / 2, c.danger if severe else c.warning)
		tw := row.w - 48 * s - 300 * s
		draw_text(g, &fonts.strong, fit_text(&fonts.strong, p.title, tw), row.x + 48 * s, row.y + 12 * s, c.text)
		muted(fit_text(&fonts.body, p.detail, tw), row.x + 48 * s, row.y + 16 * s + fonts.strong.height)
		ax := row.x + row.w - 14 * s
		action_label := ""
		switch p.action {
		case "install_project": action_label = concat({"Install ", p.project})
		case "open_settings": action_label = "Open settings"
		}
		if action_label != "" {
			w := min(text_width(&fonts.body, action_label) + 56 * s, 230 * s)
			ax -= w
			busy := app.op.request != 0
			if button(g, fonts, t, fit_text(&fonts.body, action_label, w - 56 * s), {ax, row.y + 13 * s, w, 36 * s}, .Primary, concat({"fix:", p.title}), Icon.Add if p.action == "install_project" else Icon.Settings) && !busy {
				switch p.action {
				case "install_project":
					op_start(send(struct {op, instance, project_id: string} {"install_content", inst.id, p.project_id}), concat({"Installing ", p.project}), p.project_id)
				case "open_settings":
					app.tab = .Settings
				}
			}
			ax -= 8 * s
		}
		if button(g, fonts, t, "Show", {ax - 76 * s, row.y + 13 * s, 76 * s, 36 * s}, .Ghost, concat({"show:", p.title})) {
			strings.builder_reset(&l.search.text)
			l.level = 0
			l.jump, l.highlight = p.line, p.line
			l.follow = false
		}
		y += row.h + 8 * s
	}
	if len(l.problems) > shown {
		muted(fmt.tprintf("and %d more", len(l.problems) - shown), r.x + 4 * s, y - 2 * s)
		y += fonts.body.height + 6 * s
	}

	// Search, level filter, copy.
	seg_w := min(400 * s, r.w * 0.45)
	text_field(g, fonts, t, &l.search, "Search this log", {r.x, y, r.w - seg_w - 64 * s, 40 * s})
	l.level = segmented(g, fonts, t, LOG_LEVELS[:], l.level, {r.x + r.w - seg_w - 52 * s, y, seg_w, 40 * s})
	visible := logs_visible()
	if icon_button(.Copy, {r.x + r.w - 40 * s, y, 40 * s, 40 * s}, "logs-copy") {
		b := strings.builder_make(context.temp_allocator)
		for i in visible {
			strings.write_string(&b, l.lines[i].text)
			strings.write_string(&b, "\r\n")
		}
		if copy_to_clipboard(strings.to_string(b)) {set_status(fmt.tprintf("Copied %d lines", len(visible)))}
	}
	y += 52 * s

	// The log.
	view := Rect{r.x, y, r.w, r.y + r.h - y}
	draw_slot(g, .Log, view)
	mono := &fonts.mono
	line_h := mono.height + 3 * s
	gutter := text_width(mono, fmt.tprint(max(len(l.lines), 1000))) + 24 * s
	inner := Rect{view.x + 2 * s, view.y + 8 * s, view.w - 4 * s, view.h - 16 * s}
	content_h := f32(len(visible)) * line_h + (line_h if l.truncated else 0)
	key := id("log")
	// Read before scroll_begin, which consumes the wheel.
	wheeled := ui.wheel != 0 && contains(inner, ui.mouse) && !ui.modal
	if l.jump >= 0 {
		for v, i in visible {
			if int(v) == l.jump {ui.scroll[key] = -max(f32(i) * line_h - inner.h / 3, 0)}
		}
		l.jump = -1
	} else if l.follow && !wheeled {
		ui.scroll[key] = -max(content_h - inner.h, 0)
	}
	offset := scroll_begin(g, "log", inner)
	ty := inner.y + offset
	if l.truncated {
		muted("Only the end of this log is shown: it's large. Open it to see everything.", inner.x + gutter, ty)
		ty += line_h
	}
	first := max(int((inner.y - ty) / line_h), 0)
	last := min(first + int(inner.h / line_h) + 2, len(visible))
	for vi in first ..< last {
		i := int(visible[vi])
		line := l.lines[i]
		ly := ty + f32(vi) * line_h
		if i == l.highlight {fill(g, {inner.x, ly - 1 * s, inner.w, line_h}, {c.accent.r, c.accent.g, c.accent.b, 0.18})}
		num := fmt.tprint(i + 1)
		draw_text(g, mono, num, inner.x + gutter - 14 * s - text_width(mono, num), ly, c.text_muted)
		color := c.text
		switch line.level {
		case .Error: color = c.danger
		case .Warn: color = c.warning
		case .Debug: color = c.text_muted
		case .Info, .Other:
		}
		x := inner.x + gutter
		text := line.text
		// `[12:00:01] [Render thread/INFO]: message`: the time and thread are muted, the message keeps its colour.
		if line.level != .Debug && strings.has_prefix(text, "[") {
			if cut := strings.index(text[:min(len(text), 100)], "]: "); cut > 0 {
				x += draw_text(g, mono, text[:cut + 2], x, ly, c.text_muted)
				text = text[cut + 2:]
			}
		}
		draw_text(g, mono, text, x, ly, color)
	}
	if len(visible) == 0 {
		muted("Nothing matches." if len(l.lines) > 0 else ("Loading..." if !l.loaded else "This log is empty."), inner.x + gutter, inner.y + 4 * s)
	}
	scroll_end(g, t, "log", inner, content_h)
	// Scrolling up stops following; scrolling back to the bottom resumes it.
	if wheeled {
		l.follow = content_h <= inner.h || ui.scroll[key] <= -(content_h - inner.h) + 1
	}
}

// The log picker menu.
logs_menu :: proc(inner: Rect) {
	g, fonts, s := &app.gfx, &app.fonts, ui.scale
	c := &app.theme.colors
	l := &app.logs
	offset := scroll_begin(g, "logs-menu", inner)
	y := inner.y + offset - 6 * s
	for src in l.sources {
		r := Rect{inner.x - 6 * s, y, inner.w + 12 * s, 42 * s}
		clicked, hovered, _ := interact(id(concat({"log-source:", src.id})), r)
		if hovered || src.id == l.source {draw_slot(g, .Row_Hover, r)}
		icon: Icon = .Warning if src.kind == "crash" else .Logs
		glyph(g, icon, r.x + 20 * s, r.y + r.h / 2, c.danger if src.kind == "crash" else c.text_muted)
		draw_text(g, &fonts.body, fit_text(&fonts.body, src.name, r.w * 0.6), r.x + 40 * s, r.y + (r.h - fonts.body.height) / 2, c.text)
		size := format_bytes(src.size)
		muted(size, r.x + r.w - 12 * s - text_width(&fonts.body, size), r.y + (r.h - fonts.body.height) / 2)
		if clicked {
			logs_select(src.id)
			app.menu = .None
		}
		y += 44 * s
	}
	scroll_end(g, &app.theme, "logs-menu", inner, y - offset - inner.y)
}
