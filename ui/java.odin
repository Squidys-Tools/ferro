package ferro_ui

// Java management: the Launcher > Settings > Java page, plus the detected-Java picker used by instance settings.

import "base:runtime"
import "core:encoding/json"
import "core:fmt"
import "core:strings"

Java_Runtime :: struct {
	component, dir, version, vendor, arch, used_by: string,
	major, used_count:                          int,
	size_bytes:                                 u64,
}

Java_Install :: struct {
	path, home, version, vendor, arch, source: string,
	major:                                  int,
}

request_java_info :: proc(force := false) {
	if app.java_request == 0 && (force || !app.java_loaded) {
		app.java_request = send(struct {op: string} {"list_java"})
	}
}

parse_java_install :: proc(o: json.Object, a: runtime.Allocator) -> Java_Install {
	return {
		path = strings.clone(jstr(o, "path"), a),
		home = strings.clone(jstr(o, "home"), a),
		version = strings.clone(jstr(o, "version"), a),
		vendor = strings.clone(jstr(o, "vendor"), a),
		arch = strings.clone(jstr(o, "arch"), a),
		source = strings.clone(jstr(o, "source"), a),
		major = int(jnum(o, "major")),
	}
}

on_java_info :: proc(e: json.Object, request: u64) {
	if request == app.java_request {app.java_request = 0}
	a := store_reset(&app.java_store)
	clear(&app.java_runtimes)
	clear(&app.java_installs)
	for v in jarr(e, "runtimes") {
		o := v.(json.Object) or_continue
		users := make([dynamic]string, context.temp_allocator)
		for u in jarr(o, "used_by") {append(&users, u.(json.String) or_else "")}
		append(&app.java_runtimes, Java_Runtime {
			component = strings.clone(jstr(o, "component"), a),
			dir = strings.clone(jstr(o, "dir"), a),
			version = strings.clone(jstr(o, "version"), a),
			vendor = strings.clone(jstr(o, "vendor"), a),
			arch = strings.clone(jstr(o, "arch"), a),
			used_by = strings.join(users[:], ", ", a),
			used_count = len(users),
			major = int(jnum(o, "major")),
			size_bytes = u64(jnum(o, "size_bytes")),
		})
	}
	for v in jarr(e, "installs") {
		o := v.(json.Object) or_continue
		append(&app.java_installs, parse_java_install(o, a))
	}
	app.java_loaded = true
	if request == app.op.request {
		app.op.request = 0
		message := jstr(e, "message")
		set_status(message if message != "" else "Java list updated")
	}
}

other_java_executable :: proc(path: string) -> string {
	slash := strings.last_index_any(path, "\\/")
	if slash < 0 {return ""}
	name := path[slash + 1:]
	other := ""
	if strings.equal_fold(name, "javaw.exe") {
		other = "java.exe"
	} else if strings.equal_fold(name, "java.exe") {
		other = "javaw.exe"
	}
	if other == "" {return ""}
	return concat({path[:slash + 1], other})
}

on_java_install :: proc(e: json.Object) {
	o := e["install"].(json.Object) or_else nil
	if o == nil {return}
	install := parse_java_install(o, store_allocator(&app.java_store))
	if strings.equal_fold(app.form.cur.java_path, other_java_executable(install.path)) {
		app.form.cur.java_path = strings.clone(install.path, store_allocator(&app.form.store))
	}
	for old, i in app.java_installs {
		if strings.equal_fold(old.path, install.path) {
			app.java_installs[i] = install
			return
		}
	}
	append(&app.java_installs, install)
}

on_java_requirement :: proc(e: json.Object, request: u64) {
	f := &app.form
	if request != f.java_req {return}
	f.java_required_major = int(jnum(e, "major"))
	f.java_req = 0
}

java_install_for :: proc(path: string) -> (Java_Install, bool) {
	for install in app.java_installs {
		if strings.equal_fold(install.path, path) {return install, true}
	}
	return {}, false
}

java_major_for :: proc(path: string) -> int {
	install, ok := java_install_for(path)
	return install.major if ok else 0
}

java_choice_label :: proc(path: string) -> string {
	if path == "" {return "Automatic  ·  Mojang runtime (recommended)"}
	if install, ok := java_install_for(path); ok {
		vendor := install.vendor if install.vendor != "" else "Java"
		if install.version != "" {return fmt.tprintf("%s %s", vendor, install.version)}
		return vendor
	}
	return path
}

// The drop-down menu behind the Java field in instance Settings.
java_menu :: proc(inner: Rect) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	c := &t.colors
	offset := scroll_begin(g, "java-menu", inner)
	y := inner.y + offset - 6 * s
	item :: proc(key, title, detail: string, selected: bool, r: Rect) -> bool {
		g, fonts, s := &app.gfx, &app.fonts, ui.scale
		c := &app.theme.colors
		clicked, hovered, _ := interact(id(concat({"java-menu:", key})), r)
		if hovered || selected {draw_slot(g, .Row_Hover, r)}
		draw_text(g, &fonts.body, fit_text(&fonts.body, title, r.w - 52 * s), r.x + 12 * s, r.y + 8 * s, c.text)
		if detail != "" {muted(fit_text(&fonts.body, detail, r.w - 52 * s), r.x + 12 * s, r.y + 11 * s + fonts.body.height)}
		if selected {glyph(g, .Check, r.x + r.w - 24 * s, r.y + r.h / 2, c.accent)}
		return clicked
	}

	row := Rect{inner.x - 6 * s, y, inner.w + 12 * s, 48 * s}
	if item("automatic", "Automatic", "Use the Mojang runtime this Minecraft version needs", app.form.cur.java_path == "", row) {
		app.form.cur.java_path = ""
		app.menu = .None
	}
	y += 50 * s

	for install in app.java_installs {
		title := install.vendor if install.vendor != "" else "Java"
		if install.version != "" {title = concat({title, " ", install.version})}
		detail := concat({install.source, "  ·  ", install.path})
		row = {inner.x - 6 * s, y, inner.w + 12 * s, 54 * s}
		if item(install.path, title, detail, strings.equal_fold(app.form.cur.java_path, install.path), row) {
			app.form.cur.java_path = strings.clone(install.path, store_allocator(&app.form.store))
			app.menu = .None
		}
		y += 56 * s
	}
	if !app.java_loaded {
		muted("Scanning for Java...", inner.x + 8 * s, y + 12 * s)
		y += 40 * s
	}

	row = {inner.x - 6 * s, y, inner.w + 12 * s, 46 * s}
	if item("custom", "Choose a java executable...", "Use any javaw.exe or java.exe on this PC", false, row) {
		app.menu = .None
		if path, picked := file_dialog(save = false, filter = "Java (javaw.exe, java.exe)\x00javaw.exe;java.exe\x00", ext = "exe"); picked {
			app.form.cur.java_path = strings.clone(path, store_allocator(&app.form.store))
			send(struct {op, path: string} {"inspect_java", path})
		}
	}
	y += 48 * s
	scroll_end(g, t, "java-menu", inner, y - offset - inner.y)
}

// The Java section of Launcher settings. Returns the new vertical position.
settings_java :: proc(body: Rect, start_y, w: f32) -> f32 {
	request_java_info()
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	c := &t.colors
	ry := start_y
	row_h := 72 * s

	ctl := setting_row({body.x, ry, w, row_h}, "Java on this PC", "Ferro reads each installation's release file; it never runs java.exe just to identify it.", 140 * s, Icon.Java)
	if button(g, fonts, t, "Scanning..." if app.java_request != 0 else "Refresh", ctl, .Secondary, "java-scan", Icon.Refresh) && app.java_request == 0 {
		request_java_info(force = true)
	}
	ry += row_h + 18 * s

	section_label("MOJANG RUNTIMES", body.x + 2 * s, ry)
	ry += fonts.strong.height + 10 * s
	if len(app.java_runtimes) == 0 {
		muted("Scanning..." if !app.java_loaded else "No Mojang runtimes installed yet. They appear here after a game downloads one.", body.x + 2 * s, ry)
		ry += fonts.body.height + 16 * s
	}
	for rt in app.java_runtimes {
		row := Rect{body.x, ry, w, 78 * s}
		draw_slot(g, .Panel, row)
		glyph(g, .Java, row.x + 28 * s, row.y + row.h / 2, c.text_muted)
		tx := row.x + 52 * s
		version := concat({"Java ", rt.version}) if rt.version != "" else "Java version unknown"
		draw_text(g, &fonts.strong, fit_text(&fonts.strong, concat({rt.component, "  ·  ", version}), row.w - 290 * s), tx, row.y + 12 * s, c.text)
		vendor := rt.vendor if rt.vendor != "" else "Mojang runtime"
		arch := concat({"  ·  ", rt.arch}) if rt.arch != "" else ""
		muted(fit_text(&fonts.body, concat({format_bytes(rt.size_bytes), "  ·  ", vendor, arch}), row.w - 290 * s), tx, row.y + 16 * s + fonts.strong.height)
		usage := "Unused" if rt.used_count == 0 else concat({"Used by ", rt.used_by})
		muted(fit_text(&fonts.body, usage, row.w - 290 * s), tx, row.y + 20 * s + fonts.strong.height + fonts.body.height)

		busy := app.op.request != 0
		buttons_w := 204 * s
		bx := row.x + row.w - 16 * s - buttons_w
		by := row.y + (row.h - 36 * s) / 2
		if button(g, fonts, t, "Repair", {bx, by, 96 * s, 36 * s}, .Secondary, rt.component, Icon.Refresh) && !busy {
			op_start(send(struct {op, component: string} {"repair_java_runtime", rt.component}), concat({"Repairing ", rt.component}))
		}
		if rt.used_count == 0 {
			if button(g, fonts, t, "Remove", {bx + 108 * s, by, 96 * s, 36 * s}, .Ghost, rt.component, Icon.Delete) && !busy {
				op_start(send(struct {op, component: string} {"remove_java_runtime", rt.component}), concat({"Removing ", rt.component}))
			}
		} else {
			muted("in use", bx + 130 * s, by + (36 * s - fonts.body.height) / 2)
		}
		ry += 88 * s
	}

	ry += 10 * s
	section_label("JAVA ON THIS PC", body.x + 2 * s, ry)
	ry += fonts.strong.height + 10 * s
	if len(app.java_installs) == 0 {
		muted("Scanning this PC..." if !app.java_loaded else "No Java installations found.", body.x + 2 * s, ry)
		ry += fonts.body.height + 16 * s
	}
	for install in app.java_installs {
		row := Rect{body.x, ry, w, 68 * s}
		draw_slot(g, .Panel, row)
		glyph(g, .Java, row.x + 28 * s, row.y + row.h / 2, c.text_muted)
		tx := row.x + 52 * s
		vendor := install.vendor if install.vendor != "" else "Java"
		version := concat({"Java ", install.version}) if install.version != "" else "unknown version"
		draw_text(g, &fonts.strong, fit_text(&fonts.strong, concat({vendor, "  ·  ", version}), row.w - 90 * s), tx, row.y + 10 * s, c.text)
		arch := concat({install.arch, "  ·  "}) if install.arch != "" else ""
		muted(fit_text(&fonts.body, concat({arch, install.source, "  ·  ", install.path}), row.w - 90 * s), tx, row.y + 15 * s + fonts.strong.height)
		ry += 78 * s
	}
	return ry + 10 * s
}
