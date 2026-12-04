package ferro_ui

// The instance Settings tab: a form loaded from the core (`get_instance`), edited locally, and saved in one
// `update_instance` request. The core validates everything; its error comes back in the footer.

import "core:encoding/json"
import "core:fmt"
import "core:strings"

WINDOW_PRESETS := [?]string{"Game default", "1280 × 720", "1600 × 900", "1920 × 1080"}
WINDOW_SIZES := [?][2]int{{0, 0}, {1280, 720}, {1600, 900}, {1920, 1080}}
MEMORY_STEP :: 256

// Everything the form edits, so "unsaved changes" is a plain comparison with what was loaded.
Form_Values :: struct {
	minecraft:      string,
	loader_index:   int, // 0 vanilla, 1 fabric, 2 quilt
	loader_version: string, // "" = newest stable
	memory_max:     int,
	memory_min:     int,
	java_path:      string, // "" = bundled Mojang runtime
	window:         [2]int, // 0 x 0 = game default
}

Instance_Form :: struct {
	for_id:          string,
	request:         u64,
	loaded:          bool,
	saving:          bool,
	name:            Text_Field,
	group:           Text_Field,
	jvm_args:        Text_Field,
	cur:             Form_Values,
	orig:            Form_Values,
	orig_name:       string,
	orig_group:      string,
	orig_args:       string,
	total_memory:    int,
	loader_versions: [dynamic]string,
	versions_key:    string, // "<minecraft>|<loader>" the list above belongs to
	versions_req:    u64,
	java_req:        u64,
	java_required_major: int, // major version Minecraft asks for; 0 while unknown
	store:           Store, // strings in cur/orig and loader_versions
}

form_request :: proc(instance: string) {
	f := &app.form
	replace(&f.for_id, instance)
	f.loaded = false
	f.saving = false
	scroll_reset("instance-settings")
	f.request = send(struct {op, instance: string} {"get_instance", instance})
}

request_java_requirement :: proc() {
	f := &app.form
	f.java_required_major = 0
	f.java_req = send(struct {op, minecraft: string} {"get_java_requirement", f.cur.minecraft})
}

field_set :: proc(field: ^Text_Field, text: string) {
	strings.builder_reset(&field.text)
	strings.write_string(&field.text, text)
}

on_instance_settings :: proc(e: json.Object) {
	f := &app.form
	if jstr(e, "instance") != f.for_id {
		return
	}
	if f.saving {
		set_status("Settings saved. They apply the next time you play.")
		send(struct {op: string} {"list_instances"})
		request_java_info(force = true)
	}
	f.saving = false
	a := store_reset(&f.store)
	clear(&f.loader_versions)
	replace(&f.versions_key, "")
	cfg := e["config"].(json.Object) or_else nil
	loader := cfg["loader"].(json.Object) or_else nil
	java := cfg["java"].(json.Object) or_else nil
	window := cfg["window"].(json.Object) or_else nil
	kind := jstr(loader, "kind")
	args := make([dynamic]string, context.temp_allocator)
	for v in jarr(java, "extra_args") {append(&args, v.(json.String) or_else "")}

	f.orig = Form_Values {
		minecraft      = strings.clone(jstr(cfg, "minecraft"), a),
		loader_index   = 1 if kind == "fabric" else (2 if kind == "quilt" else 0),
		loader_version = strings.clone(jstr(loader, "version"), a),
		memory_max     = int(jnum(java, "memory_max_mb")),
		memory_min     = int(jnum(java, "memory_min_mb")),
		java_path      = strings.clone(jstr(java, "path"), a),
		window         = {int(jnum(window, "width")), int(jnum(window, "height"))},
	}
	f.orig_name = strings.clone(jstr(cfg, "name"), a)
	f.orig_group = strings.clone(jstr(cfg, "group"), a)
	f.orig_args = strings.join(args[:], " ", a)
	f.cur = f.orig
	request_java_requirement()
	f.total_memory = int(jnum(e, "total_memory_mb"))
	field_set(&f.name, f.orig_name)
	field_set(&f.group, f.orig_group)
	field_set(&f.jvm_args, f.orig_args)
	f.loaded = true
}

on_loader_versions :: proc(e: json.Object, request: u64) -> bool {
	f := &app.form
	if request != f.versions_req {
		return false
	}
	a := store_allocator(&f.store)
	clear(&f.loader_versions)
	for v in jarr(e, "versions") {
		o := v.(json.Object) or_continue
		append(&f.loader_versions, strings.clone(jstr(o, "version"), a))
	}
	return true
}

form_dirty :: proc() -> bool {
	f := &app.form
	return f.cur != f.orig || strings.to_string(f.name.text) != f.orig_name || strings.to_string(f.group.text) != f.orig_group || strings.to_string(f.jvm_args.text) != f.orig_args
}

// Steps through `options` with < > buttons; index -1 shows `none_label`.
stepper :: proc(key, value: string, index: int, count: int, r: Rect, allow_none := false) -> int {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	field_box(g, t, r)
	draw_text(g, &fonts.body, fit_text(&fonts.body, value, r.w - 110 * s), r.x + t.spacing * s, r.y + (r.h - fonts.body.height) / 2, t.colors.text)
	lowest := -1 if allow_none else 0
	result := index
	// Lists are newest first, so ">" goes to older entries.
	if icon_button(.Chevron_Right, {r.x + r.w - 44 * s, r.y + 4 * s, 40 * s, r.h - 8 * s}, concat({key, ":older"}), framed = false) {
		result = min(index + 1, count - 1)
	}
	if icon_button(.Back, {r.x + r.w - 88 * s, r.y + 4 * s, 40 * s, r.h - 8 * s}, concat({key, ":newer"}), framed = false) {
		result = max(index - 1, lowest)
	}
	return result
}

tab_settings :: proc(r: Rect, inst: Instance) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	c := &t.colors
	f := &app.form
	if f.for_id != inst.id {form_request(inst.id)}
	if !f.loaded {
		muted("Loading settings...", r.x, r.y)
		return
	}
	a := store_allocator(&f.store)
	w := min(r.w - 16 * s, 620 * s)
	label_h := 26 * s
	row := 92 * s

	request_java_info()

	// Loader versions follow the chosen Minecraft version and loader.
	loader_ids := [?]string{"", "fabric", "quilt"}
	if f.cur.loader_index != 0 {
		key := concat({f.cur.minecraft, "|", loader_ids[f.cur.loader_index]})
		if key != f.versions_key {
			replace(&f.versions_key, key)
			clear(&f.loader_versions)
			f.versions_req = send(struct {op, loader, minecraft: string} {"list_loader_versions", loader_ids[f.cur.loader_index], f.cur.minecraft})
		}
	}

	// Clip a little left of the column so brush strokes that start before a button aren't cut off.
	area := Rect{r.x - 24 * s, r.y, r.w + 24 * s, r.h}
	offset := scroll_begin(g, "instance-settings", area)
	y := r.y + offset

	muted("Name", r.x, y)
	text_field(g, fonts, t, &f.name, "Instance name", {r.x, y + label_h, w, 42 * s})
	y += row

	muted("Group", r.x, y)
	text_field(g, fonts, t, &f.group, "Ungrouped", {r.x, y + label_h, w, 42 * s})
	y += label_h + 48 * s
	gx := r.x
	for other in app.instances {
		if other.group == "" || other.group == strings.to_string(f.group.text) {continue}
		seen := false
		for earlier in app.instances {
			if earlier.id == other.id {break}
			if earlier.group == other.group {seen = true; break}
		}
		if seen {continue}
		gw := text_width(&fonts.body, other.group) + 26 * s
		if gx + gw > r.x + w {break}
		if button(g, fonts, t, fit_text(&fonts.body, other.group, 120 * s), {gx, y, gw, 30 * s}, .Ghost) {field_set(&f.group, other.group)}
		gx += gw + 8 * s
	}
	y += 44 * s

	muted("Minecraft version", r.x, y)
	mc_index := -1
	for v, i in app.versions {
		if v == f.cur.minecraft {mc_index = i}
	}
	next := stepper("minecraft", f.cur.minecraft, mc_index, len(app.versions), {r.x, y + label_h, w, 42 * s})
	if next != mc_index && next >= 0 && next < len(app.versions) {
		f.cur.minecraft = strings.clone(app.versions[next], a)
		// The loader version and Java requirement are picked again for the new Minecraft version.
		f.cur.loader_version = ""
		request_java_requirement()
	}
	y += row

	muted("Mod loader", r.x, y)
	chosen := segmented(g, fonts, t, LOADERS[:], f.cur.loader_index, {r.x, y + label_h, w, 42 * s})
	if chosen != f.cur.loader_index {
		f.cur.loader_index = chosen
		f.cur.loader_version = ""
	}
	y += row
	if f.cur.loader_index != 0 {
		muted("Loader version", r.x, y)
		index := -1
		for v, i in f.loader_versions {
			if v == f.cur.loader_version {index = i}
		}
		shown := f.cur.loader_version
		if shown == "" {shown = "Newest stable" if len(f.loader_versions) > 0 else "Loading..."}
		next := stepper("loader", shown, index, len(f.loader_versions), {r.x, y + label_h, w, 42 * s}, allow_none = true)
		if next != index {
			f.cur.loader_version = strings.clone(f.loader_versions[next], a) if next >= 0 else ""
		}
		y += row
	}

	ceiling := max(512, f.total_memory - 1024)
	muted(fmt.tprintf("Maximum memory  ·  %s", format_mb(f.cur.memory_max)), r.x, y)
	f.cur.memory_max = slider(g, t, "memory-max", f.cur.memory_max, 512, ceiling - ceiling % MEMORY_STEP, MEMORY_STEP, {r.x, y + label_h, w, 30 * s})
	f.cur.memory_min = min(f.cur.memory_min, f.cur.memory_max)
	y += 76 * s
	muted(fmt.tprintf("Minimum memory  ·  %s", format_mb(f.cur.memory_min)), r.x, y)
	f.cur.memory_min = slider(g, t, "memory-min", f.cur.memory_min, 256, f.cur.memory_max, MEMORY_STEP, {r.x, y + label_h, w, 30 * s})
	y += 76 * s
	muted(fmt.tprintf("This PC has %s. Most modpacks are happy with 4-8 GB; more isn't faster.", format_mb(f.total_memory)), r.x, y - 10 * s)
	y += 30 * s

	muted("Java", r.x, y)
	java := java_choice_label(f.cur.java_path)
	jr := Rect{r.x, y + label_h, w, 42 * s}
	field_box(g, t, jr)
	draw_text(g, &fonts.body, fit_text(&fonts.body, java, jr.w - 58 * s), jr.x + t.spacing * s, jr.y + (jr.h - fonts.body.height) / 2, c.text)
	glyph(g, .Chevron_Down, jr.x + jr.w - 28 * s, jr.y + jr.h / 2, c.text_muted)
	clicked, hovered, _ := interact(id("java-picker"), jr)
	if hovered {outline(g, inset(jr, -s), {}, c.border, 8 * s, s)}
	if clicked {
		app.menu = .Java
		app.menu_anchor = jr
	}
	y += 52 * s
	if f.cur.java_path != "" {
		major := java_major_for(f.cur.java_path)
		warning := ""
		if major == 0 {
			warning = "Ferro couldn't read this Java's version; check that the path is a working javaw.exe or java.exe."
		} else if f.java_required_major != 0 && major != f.java_required_major {
			warning = fmt.tprintf("Minecraft %s asks for Java %d, but this is Java %d. It may not start.", f.cur.minecraft, f.java_required_major, major)
		}
		if warning != "" {
			glyph(g, .Warning, r.x + 8 * s, y + fonts.body.height / 2, c.warning)
			draw_text(g, &fonts.body, fit_text(&fonts.body, warning, w - 24 * s), r.x + 22 * s, y, c.warning)
			y += fonts.body.height + 10 * s
		}
	}
	y += 40 * s

	muted("Extra JVM arguments", r.x, y)
	text_field(g, fonts, t, &f.jvm_args, "e.g. -XX:+UseZGC", {r.x, y + label_h, w, 42 * s})
	y += row

	muted("Window size", r.x, y)
	preset := -1
	for size, i in WINDOW_SIZES {
		if size == f.cur.window {preset = i}
	}
	if preset < 0 {muted(fmt.tprintf("(custom: %d × %d)", f.cur.window[0], f.cur.window[1]), r.x + 110 * s, y)}
	picked := segmented(g, fonts, t, WINDOW_PRESETS[:], max(preset, 0) if preset >= 0 else -1, {r.x, y + label_h, w, 42 * s})
	if picked >= 0 && picked != preset {f.cur.window = WINDOW_SIZES[picked]}
	y += row + 8 * s

	dirty := form_dirty()
	if button(g, fonts, t, "Saving..." if f.saving else "Save", {r.x, y, 140 * s, 46 * s}, .Primary) && dirty && !f.saving {
		replace(&app.error, "")
		save_form(inst.id)
	}
	if button(g, fonts, t, "Revert", {r.x + 160 * s, y, 120 * s, 46 * s}) && dirty {
		f.cur = f.orig
		request_java_requirement()
		field_set(&f.name, f.orig_name)
		field_set(&f.group, f.orig_group)
		field_set(&f.jvm_args, f.orig_args)
	}
	muted("Unsaved changes" if dirty else "Changes apply the next time you play.", r.x + 300 * s, y + (46 * s - fonts.body.height) / 2)
	y += 70 * s
	scroll_end(g, t, "instance-settings", area, y - offset - r.y)
}

save_form :: proc(instance: string) {
	f := &app.form
	Loader_Choice :: struct {
		kind:    Maybe(string),
		version: Maybe(string),
	}
	Changes :: struct {
		name:          string,
		group:         string,
		minecraft:     string,
		loader:        Loader_Choice,
		memory_min_mb: int,
		memory_max_mb: int,
		java_path:     string,
		jvm_args:      string,
		window_width:  int,
		window_height: int,
	}
	kinds := [?]Maybe(string){nil, "fabric", "quilt"}
	version: Maybe(string) = f.cur.loader_version if f.cur.loader_version != "" else nil
	changes := Changes {
		name          = strings.to_string(f.name.text),
		group         = strings.to_string(f.group.text),
		minecraft     = f.cur.minecraft,
		loader        = {kinds[f.cur.loader_index], version},
		memory_min_mb = f.cur.memory_min,
		memory_max_mb = f.cur.memory_max,
		java_path     = f.cur.java_path,
		jvm_args      = strings.to_string(f.jvm_args.text),
		window_width  = f.cur.window[0],
		window_height = f.cur.window[1],
	}
	f.saving = true
	f.request = send(struct {
		op, instance: string,
		changes:      Changes,
	} {"update_instance", instance, changes})
}

format_mb :: proc(mb: int) -> string {
	if mb >= 1024 {
		return fmt.tprintf("%.1f GB", f64(mb) / 1024) if mb % 1024 != 0 else fmt.tprintf("%d GB", mb / 1024)
	}
	return fmt.tprintf("%d MB", mb)
}
