package ferro_ui

// Layout of every screen. Each frame redraws everything from `app` state (immediate mode).

import "core:fmt"
import "core:strings"
import win "core:sys/windows"

Page :: enum {
	Instance,
	Create,
	Modpacks,
	Settings,
}

Tab :: enum {
	Overview,
	Content,
	Browse,
	Settings,
}

TABS := [?]string{"Overview", "Content", "Browse", "Settings"}
LOADERS := [?]string{"Vanilla", "Fabric", "Quilt"}
LOADER_IDS := [?]Maybe(string){nil, "fabric", "quilt"}
SEARCH_KINDS := [?]string{"Mods", "Resource packs", "Shaders"}
SEARCH_KIND_IDS := [?]string{"mod", "resourcepack", "shader"}
ON_LAUNCH_LABELS := [?]string{"Keep open", "Hide until it exits", "Close launcher"}

frame :: proc() {
	if app.game_mode {
		return
	}
	g := &app.gfx
	t := &app.theme
	c := &t.colors
	s := ui.scale
	fonts := &app.fonts
	W, H := f32(g.width), f32(g.height)
	pad := t.spacing * s * 2
	ui.cursor = .Arrow
	ui.clicked = false
	ui.modal = app.dialog.kind != .None
	ui.in_modal = false

	sidebar_w := 280 * s
	decor := t.decor
	if decor.paper_grain > 0 {
		paper(g, {0, 0, W, H}, c.background, decor.paper_grain)
		paper(g, {0, 0, sidebar_w, H}, c.sidebar, decor.paper_grain)
	} else {
		fill(g, {0, 0, sidebar_w, H}, c.sidebar)
	}
	if decor.mountains > 0 {
		// Two ridges, the far one paler, dissolving into mist behind the content.
		far, near := c.text, c.text
		far.a, near.a = decor.mountains * 0.55, decor.mountains
		mountains(g, {sidebar_w, H * 0.42, W - sidebar_w, H * 0.58}, far, 3.7, 1.6)
		mountains(g, {sidebar_w, H * 0.58, W - sidebar_w, H * 0.42}, near, 11.2, 2.4)
	}
	fill(g, {sidebar_w - s, 0, s, H}, c.border)

	// Logo
	logo_x := pad
	if decor.enso {
		size := fonts.title.height * 1.7
		enso(g, {pad - 6 * s, pad - (size - fonts.title.height) / 2, size, size}, c.text, 2.3)
		logo_x += size + 4 * s
	}
	draw_text(g, &fonts.title, "ferro", logo_x, pad, c.text)
	draw_text(g, &fonts.body, "instances", pad, pad + fonts.title.height + 22 * s, c.text_muted)

	// Instance list
	row_h := 58 * s
	list := Rect{0, pad + fonts.title.height + fonts.body.height + 36 * s, sidebar_w - s, 0}
	list.h = H - 76 * s - list.y
	offset := scroll_begin(g, "instances", list)
	y := list.y + 6 * s + offset
	for inst, i in app.instances {
		r := Rect{12 * s, y, sidebar_w - 24 * s, row_h}
		clicked, hovered, _ := interact(id(concat({"instance:", inst.id})), r)
		if clicked {
			app.selected = i
			app.page = .Instance
		}
		selected := i == app.selected && app.page == .Instance
		name := fit_text(&fonts.body, inst.name, r.w - 32 * s)
		if decor.brush {
			if hovered {wash(g, r, c.surface_hover, 10 * s)}
			if selected {
				// An ink stroke under the entry instead of a highlight bar.
				brush_stroke(g, {r.x + 10 * s, r.y + r.h - 8 * s, r.w * 0.72, 7 * s}, c.accent, seed_of(inst.id))
			}
		} else {
			if selected || hovered {
				fill(g, r, c.surface_hover if hovered else c.surface, t.radius * s)
			}
			if selected {fill(g, {r.x, r.y + 14 * s, 3 * s, r.h - 28 * s}, c.accent, 2 * s)}
		}
		draw_text(g, &fonts.body, name, r.x + 16 * s, r.y + 10 * s, c.text)
		detail := inst.minecraft if inst.loader == "vanilla" else concat({inst.minecraft, "  ·  ", inst.loader, " ", inst.loader_version})
		draw_text(g, &fonts.body, fit_text(&fonts.body, detail, r.w - 32 * s), r.x + 16 * s, r.y + 12 * s + fonts.body.height, c.text_muted)
		y += row_h + 4 * s
	}
	if len(app.instances) == 0 {
		draw_text(g, &fonts.body, "No instances yet", pad, y, c.text_muted)
	}
	scroll_end(g, t, "instances", list, y - offset - list.y)
	if button(g, fonts, t, "+  New instance", {12 * s, H - 64 * s, sidebar_w - 24 * s, 44 * s}) {
		app.page = .Create
		if len(app.versions) == 0 {send(struct {op: string, snapshots: bool} {"list_versions", false})}
	}

	// Top bar: theme switcher and settings
	x0 := sidebar_w + pad
	right := W - pad
	theme_label := concat({"Theme: ", app.theme.name})
	tw := text_width(&fonts.body, theme_label) + 32 * s
	if button(g, fonts, t, theme_label, {right - tw, pad, tw, 38 * s}) && len(app.theme_names) > 0 {
		next := app.theme_names[(current_theme_index() + 1) % len(app.theme_names)]
		apply_theme(next)
		send(struct {op, theme: string} {"set_config", next})
	}
	account_label := "Settings"
	for a in app.accounts {
		if a.uuid == app.default_account {account_label = concat({a.name, "  ·  settings"})}
	}
	aw := text_width(&fonts.body, account_label) + 32 * s
	if button(g, fonts, t, account_label, {right - tw - aw - 8 * s, pad, aw, 38 * s}) {
		app.page = .Settings if app.page != .Settings else .Instance
	}

	content := Rect{x0, pad + 70 * s, right - x0, H - pad * 2 - 70 * s - fonts.body.height - 12 * s}
	switch app.page {
	case .Instance:
		page_instance(content)
	case .Create:
		page_create(content)
	case .Modpacks:
		page_modpacks(content)
	case .Settings:
		page_settings(content)
	}

	footer := H - pad - fonts.body.height
	if app.core_error != "" || app.error != "" {
		msg := app.core_error if app.core_error != "" else app.error
		draw_text(g, &fonts.body, fit_text(&fonts.body, msg, content.w), x0, footer, c.danger)
	} else if app.op.request != 0 {
		label := app.op.label
		if app.op.total > 0 {label = fmt.tprintf("%s  ·  %s %d / %d", app.op.label, app.op_stage, app.op.done, app.op.total)}
		bar := Rect{x0, footer - 10 * s, min(content.w, 420 * s), 4 * s}
		fill(g, bar, c.track, 2 * s)
		if app.op.total > 0 {fill(g, {bar.x, bar.y, bar.w * f32(app.op.done) / f32(app.op.total), bar.h}, c.accent, 2 * s)}
		draw_text(g, &fonts.body, label, x0, footer, c.text_muted)
	} else {
		hint := concat({"Edit themes\\", app.theme_names[current_theme_index()] if len(app.theme_names) > 0 else "?", ".json - changes apply live"})
		draw_text(g, &fonts.body, hint, x0, footer, c.text_muted)
	}

	if app.dialog.kind != .None {
		ui.in_modal = true
		draw_dialog(W, H)
		ui.in_modal = false
	}

	icons_flush()
	gfx_frame(g, c.background)
	ui_end_frame()
	if ui.clicked {app.dirty = true}
}

// The open dialog, centred over a dimmed window. Escape or a click outside closes it.
draw_dialog :: proc(W, H: f32) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	c := &t.colors
	dim := c.text
	dim.a = 0.22
	fill(g, {0, 0, W, H}, dim)
	w := min(W - 80 * s, 640 * s)
	h := min(H - 80 * s, 520 * s) if app.dialog.kind == .Versions else 220 * s
	panel := Rect{(W - w) / 2, (H - h) / 2, w, h}
	if ui.escape || (ui.mouse_pressed && !contains(panel, ui.mouse)) {
		close_dialog()
		return
	}
	if t.decor.paper_grain > 0 {
		paper(g, panel, c.background, t.decor.paper_grain)
		outline(g, panel, {}, c.border, t.radius * s, s)
	} else {
		outline(g, panel, c.surface, c.border, t.radius * s, s)
	}
	inner := inset(panel, 24 * s)

	switch app.dialog.kind {
	case .None:
	case .Delete:
		page_title(concat({"Delete ", app.dialog.title, "?"}), inner)
		y := inner.y + fonts.title.height + 28 * s
		muted(fit_text(&fonts.body, "This removes the instance folder: its worlds, mods, settings and screenshots.", inner.w), inner.x, y)
		muted("It can't be undone.", inner.x, y + fonts.body.height + 6 * s)
		by := inner.y + inner.h - 46 * s
		if button(g, fonts, t, "Delete", {inner.x, by, 140 * s, 46 * s}, .Primary) {
			op_start(send(struct {op, instance: string} {"delete_instance", app.dialog.instance}), "Deleting")
			close_dialog()
		}
		if button(g, fonts, t, "Cancel", {inner.x + 160 * s, by, 120 * s, 46 * s}) {
			close_dialog()
		}
	case .Versions:
		page_title(concat({"Versions of ", app.dialog.title}), inner)
		filter := "Compatible with this instance" if app.dialog.instance != "" else "All versions"
		muted(filter, inner.x, inner.y + fonts.title.height + 20 * s)
		list := Rect{inner.x, inner.y + fonts.title.height + 52 * s, inner.w, 0}
		list.h = inner.y + inner.h - 58 * s - list.y
		offset := scroll_begin(g, "versions", list)
		y := list.y + offset
		row_h := 56 * s
		for v in app.dialog.rows {
			row := Rect{list.x, y, list.w - 12 * s, row_h}
			_, hovered, _ := interact(id(concat({"version:", v.id})), row)
			if hovered {wash(g, row, c.surface_hover, 6 * s)}
			label := v.number if v.kind == "release" else concat({v.number, "  (", v.kind, ")"})
			draw_text(g, &fonts.body, fit_text(&fonts.body, label, row.w - 160 * s), row.x + 10 * s, row.y + 8 * s, c.text)
			muted(fit_text(&fonts.body, concat({v.games, "  ·  ", v.loaders, "  ·  ", v.date}), row.w - 160 * s), row.x + 10 * s, row.y + 10 * s + fonts.body.height)
			if button(g, fonts, t, "Install", {row.x + row.w - 130 * s, row.y + 8 * s, 120 * s, 40 * s}, .Secondary, v.id) && app.op.request == 0 {
				if app.dialog.instance == "" {
					op_start(send(struct {op, project_id, version_id: string} {"install_modpack", app.dialog.project_id, v.id}), "Installing modpack", app.dialog.project_id)
				} else {
					op_start(send(struct {op, instance, project_id, version_id: string} {"install_content", app.dialog.instance, app.dialog.project_id, v.id}), "Installing", app.dialog.project_id)
				}
				close_dialog()
				break
			}
			y += row_h + 2 * s
		}
		if len(app.dialog.rows) == 0 {
			muted("Loading versions..." if app.dialog.loading else "No versions found.", list.x + 10 * s, y + 8 * s)
		}
		scroll_end(g, t, "versions", list, y - offset - list.y)
		if button(g, fonts, t, "Close", {inner.x + inner.w - 120 * s, inner.y + inner.h - 44 * s, 120 * s, 44 * s}) {
			close_dialog()
		}
	}
}

// Page heading; brush themes underline it with a single stroke.
page_title :: proc(text: string, r: Rect) {
	g, fonts, s := &app.gfx, &app.fonts, ui.scale
	shown := fit_text(&fonts.title, text, r.w)
	w := draw_text(g, &fonts.title, shown, r.x, r.y, app.theme.colors.text)
	if app.theme.decor.brush {
		brush_stroke(g, {r.x - 4 * s, r.y + fonts.title.height + 2 * s, w * 0.9 + 30 * s, 9 * s}, app.theme.colors.text, seed_of(text))
	}
}

muted :: proc(text: string, x, y: f32) -> f32 {
	return draw_text(&app.gfx, &app.fonts.body, text, x, y, app.theme.colors.text_muted)
}

format_count :: proc(n: u64) -> string {
	switch {
	case n >= 1_000_000:
		return fmt.tprintf("%.1fM", f64(n) / 1_000_000)
	case n >= 1_000:
		return fmt.tprintf("%.1fk", f64(n) / 1_000)
	}
	return fmt.tprintf("%d", n)
}

page_instance :: proc(r: Rect) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	inst, ok := selected_instance()
	if !ok {
		page_title("Welcome", r)
		muted("Create an instance, or install a modpack, to get started.", r.x, r.y + fonts.title.height + 20 * s)
		return
	}
	page_title(inst.name, r)
	loader := "Vanilla" if inst.loader == "vanilla" else concat({inst.loader, " ", inst.loader_version})
	sub := concat({"Minecraft ", inst.minecraft, "  ·  ", loader})
	if inst.modpack != "" {sub = concat({sub, "  ·  from ", inst.modpack})}
	muted(fit_text(&fonts.body, sub, r.w), r.x, r.y + fonts.title.height + 20 * s)

	y := r.y + fonts.title.height + 56 * s
	app.tab = Tab(tabs(g, fonts, t, TABS[:], int(app.tab), r.x, y))
	body := Rect{r.x, y + fonts.body.height + 28 * s, r.w, 0}
	body.h = r.y + r.h - body.y
	switch app.tab {
	case .Overview:
		tab_overview(body, inst)
	case .Content:
		tab_content(body, inst)
	case .Browse:
		tab_browse(body, inst)
	case .Settings:
		tab_settings(body, inst)
	}
}

tab_overview :: proc(r: Rect, inst: Instance) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	c := &t.colors
	busy := app.launch.request != 0
	play := Rect{r.x, r.y, 200 * s, 52 * s}
	label := "Preparing..." if busy else ("Play again" if app.launch.running else "Play")
	if button(g, fonts, t, label, play, .Primary) && !busy {
		replace(&app.error, "")
		replace(&app.status, "")
		app.launch.done, app.launch.total = 0, 0
		app.launch.request = send(struct {op, instance: string} {"launch", inst.id})
	}
	if button(g, fonts, t, "Open folder", {play.x + play.w + 28 * s, play.y + 6 * s, 140 * s, 40 * s}) {
		win.ShellExecuteW(nil, win.L("open"), win.utf8_to_wstring(inst.dir, context.temp_allocator), nil, nil, win.SW_SHOWNORMAL)
	}
	if button(g, fonts, t, "Delete", {play.x + play.w + 352 * s, play.y + 6 * s, 110 * s, 40 * s}) && app.op.request == 0 {
		open_dialog(.Delete, inst.name, inst.id)
	}
	if button(g, fonts, t, "Export .mrpack", {play.x + play.w + 180 * s, play.y + 6 * s, 160 * s, 40 * s}) && app.op.request == 0 {
		if path, picked := file_dialog(save = true, default_name = concat({inst.id, ".mrpack"})); picked {
			op_start(send(struct {op, instance, path: string} {"export_modpack", inst.id, path}), "Exporting")
		}
	}

	y := play.y + play.h + 24 * s
	if busy && app.launch.total > 0 {
		bar := Rect{r.x, y, min(r.w, 520 * s), 8 * s}
		fill(g, bar, c.track, 4 * s)
		fill(g, {bar.x, bar.y, bar.w * f32(app.launch.done) / f32(app.launch.total), bar.h}, c.accent, 4 * s)
		muted(fmt.tprintf("%s  %d / %d", app.launch.stage, app.launch.done, app.launch.total), r.x, y + 16 * s)
	} else if app.status != "" {
		draw_text(g, &fonts.body, app.status, r.x, y, c.success)
	}
	when_label := ON_LAUNCH_LABELS[int(app.on_launch)]
	muted(concat({"When the game starts: ", strings.to_lower(when_label, context.temp_allocator), " (change in settings)"}), r.x, y + 48 * s)
}

update_for :: proc(e: Content_Entry) -> (string, bool) {
	for u in app.updates {
		if u.file_name == e.file_name && u.kind == e.kind {return u.version, true}
	}
	return "", false
}

tab_content :: proc(r: Rect, inst: Instance) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	c := &t.colors
	if app.content_for != inst.id {request_content(inst.id)}
	busy := app.op.request != 0

	counts: [3]int
	for e in app.content {
		switch e.kind {
		case "mod": counts[0] += 1
		case "resourcepack": counts[1] += 1
		case "shader": counts[2] += 1
		}
	}
	muted(fmt.tprintf("%d mods  ·  %d resource packs  ·  %d shaders", counts[0], counts[1], counts[2]), r.x, r.y + 10 * s)
	bx := r.x + r.w - 170 * s
	if len(app.updates) > 0 {
		if button(g, fonts, t, fmt.tprintf("Update all (%d)", len(app.updates)), {bx, r.y, 170 * s, 40 * s}, .Primary) && !busy {
			op_start(send(struct {op, instance: string} {"apply_updates", inst.id}), "Updating")
		}
	} else {
		label := "Up to date" if app.updates_checked else "Check for updates"
		if button(g, fonts, t, label, {bx, r.y, 170 * s, 40 * s}) && !busy {
			op_start(send(struct {op, instance: string} {"check_updates", inst.id}), "Checking for updates")
		}
	}

	list := Rect{r.x, r.y + 56 * s, r.w, r.h - 56 * s}
	offset := scroll_begin(g, "content", list)
	row_h := max(54 * s, f32(app.icons.cell) + 10 * s)
	y := list.y + offset
	for e in app.content {
		row := Rect{r.x, y, r.w - 12 * s, row_h}
		_, hovered, _ := interact(id(concat({"row:", e.kind, e.file_name})), row)
		if hovered {wash(g, row, c.surface_hover, 6 * s)}
		icon := f32(app.icons.cell)
		draw_icon(g, e.icon_url, row.x + 8 * s, row.y + (row_h - icon) / 2)
		row.x += icon + 14 * s
		row.w -= icon + 14 * s
		text_color := c.text if e.enabled else c.text_muted
		draw_text(g, &fonts.body, fit_text(&fonts.body, e.title, row.w - 360 * s), row.x + 12 * s, row.y + 8 * s, text_color)
		detail := e.version if e.version != "" else e.file_name
		kind_label := "mod" if e.kind == "mod" else ("resource pack" if e.kind == "resourcepack" else "shader")
		detail = concat({detail, "  ·  ", kind_label})
		if e.dependency {detail = concat({detail, "  ·  dependency"})}
		if !e.enabled {detail = concat({detail, "  ·  disabled"})}
		dw := muted(fit_text(&fonts.body, detail, row.w - 360 * s), row.x + 12 * s, row.y + 10 * s + fonts.body.height)
		if v, has := update_for(e); has {
			draw_text(g, &fonts.body, fit_text(&fonts.body, concat({"  ->  ", v}), 220 * s), row.x + 12 * s + dw, row.y + 10 * s + fonts.body.height, c.accent)
		}
		key := concat({e.kind, "/", e.file_name})
		if button(g, fonts, t, "Disable" if e.enabled else "Enable", {row.x + row.w - 210 * s, row.y + 9 * s, 100 * s, 36 * s}, .Ghost, key) && !busy {
			send(struct {
				op, instance, kind, file_name: string,
				enabled:                       bool,
			} {"set_content_enabled", inst.id, e.kind, e.file_name, !e.enabled})
		}
		if button(g, fonts, t, "Remove", {row.x + row.w - 104 * s, row.y + 9 * s, 100 * s, 36 * s}, .Ghost, key) && !busy {
			send(struct {op, instance, kind, file_name: string} {"remove_content", inst.id, e.kind, e.file_name})
		}
		y += row_h + 2 * s
	}
	if len(app.content) == 0 {
		muted("Nothing installed yet. Find mods, resource packs and shaders in Browse.", r.x + 12 * s, y + 8 * s)
	}
	scroll_end(g, t, "content", list, y - offset - list.y)
}

installed :: proc(project_id: string) -> bool {
	for e in app.content {
		if e.project_id == project_id {return true}
	}
	return false
}

// Search box, kind selector and a scrolling result list. `on_install` is called with the clicked project.
results_list :: proc(r: Rect, instance: string, kinds: []string, kind_ids: []string, kind_index: ^int, install_label: string) -> (clicked_project: string, clicked: bool) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	c := &t.colors
	field_w := r.w - (340 * s if len(kinds) > 1 else 0)
	submitted := text_field(g, fonts, t, &app.search_field, "Search Modrinth", {r.x, r.y, field_w - 12 * s, 42 * s})
	previous := kind_index^
	if len(kinds) > 1 {
		kind_index^ = segmented(g, fonts, t, kinds, kind_index^, {r.x + field_w, r.y, 340 * s, 42 * s})
	}
	kind := kind_ids[kind_index^]
	if submitted || previous != kind_index^ || app.search_key != concat({instance, "|", kind}) {
		search(instance, kind, 0)
	}

	list := Rect{r.x, r.y + 58 * s, r.w, r.h - 58 * s}
	offset := scroll_begin(g, "results", list)
	row_h := 78 * s
	y := list.y + offset
	busy := app.op.request != 0
	for h in app.hits {
		row := Rect{r.x, y, r.w - 12 * s, row_h}
		_, hovered, _ := interact(id(concat({"hit:", h.project_id})), row)
		if hovered {wash(g, row, c.surface_hover, 6 * s)}
		icon := f32(app.icons.cell)
		draw_icon(g, h.icon_url, row.x + 8 * s, row.y + (row_h - icon) / 2)
		row.x += icon + 14 * s
		row.w -= icon + 14 * s
		text_w := row.w - 300 * s
		tw := draw_text(g, &fonts.body, fit_text(&fonts.body, h.title, text_w * 0.6), row.x + 12 * s, row.y + 10 * s, c.text)
		muted(fit_text(&fonts.body, concat({"  by ", h.author, "  ·  ", format_count(h.downloads), " downloads"}), text_w - tw), row.x + 12 * s + tw, row.y + 10 * s)
		muted(fit_text(&fonts.body, h.description, text_w), row.x + 12 * s, row.y + 16 * s + fonts.body.height)
		action := Rect{row.x + row.w - 140 * s, row.y + (row_h - 40 * s) / 2, 130 * s, 40 * s}
		if button(g, fonts, t, "Versions", {action.x - 120 * s, action.y, 110 * s, 40 * s}, .Ghost, h.project_id) {
			open_dialog(.Versions, h.title, instance, h.project_id)
		}
		switch {
		case app.op.request != 0 && app.op_project == h.project_id:
			muted("Installing...", action.x + 10 * s, action.y + (action.h - fonts.body.height) / 2)
		case instance != "" && installed(h.project_id):
			muted("Installed", action.x + 24 * s, action.y + (action.h - fonts.body.height) / 2)
		case:
			if button(g, fonts, t, install_label, action, .Secondary, h.project_id) && !busy {
				clicked_project, clicked = h.project_id, true
			}
		}
		y += row_h + 2 * s
	}
	if len(app.hits) == 0 {
		muted("Searching..." if app.search_loading else "No results.", r.x + 12 * s, y + 8 * s)
	}
	if len(app.hits) > 0 && len(app.hits) < app.hits_total {
		if button(g, fonts, t, "Load more", {r.x, y + 8 * s, 140 * s, 38 * s}) {
			search(instance, kind, len(app.hits))
		}
		y += 54 * s
	}
	scroll_end(g, t, "results", list, y - offset - list.y)
	return
}

tab_browse :: proc(r: Rect, inst: Instance) {
	if app.content_for != inst.id {request_content(inst.id)}
	// A modpack query makes no sense as a mod search.
	if strings.has_suffix(app.search_key, "|modpack") {strings.builder_reset(&app.search_field.text)}
	if project, clicked := results_list(r, inst.id, SEARCH_KINDS[:], SEARCH_KIND_IDS[:], &app.search_kind, "Install"); clicked {
		op_start(send(struct {op, instance, project_id: string} {"install_content", inst.id, project}), "Installing", project)
	}
}

page_modpacks :: proc(r: Rect) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	page_title("Modpacks", r)
	if button(g, fonts, t, "Import .mrpack file", {r.x + r.w - 200 * s, r.y, 200 * s, 40 * s}) && app.op.request == 0 {
		if path, picked := file_dialog(save = false); picked {
			op_start(send(struct {op, path: string} {"import_modpack", path}), "Importing modpack")
		}
	}
	body := Rect{r.x, r.y + fonts.title.height + 32 * s, r.w, 0}
	body.h = r.y + r.h - body.y
	kind := 0
	if project, clicked := results_list(body, "", []string{"Modpacks"}, []string{"modpack"}, &kind, "Install"); clicked {
		op_start(send(struct {op, project_id: string} {"install_modpack", project}), "Installing modpack", project)
	}
}

page_create :: proc(r: Rect) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	c := &t.colors
	page_title("New instance", r)
	if button(g, fonts, t, "Browse modpacks", {r.x + r.w - 180 * s, r.y, 180 * s, 40 * s}) {
		app.page = .Modpacks
		strings.builder_reset(&app.search_field.text)
	}
	w := min(r.w, 480 * s)
	y := r.y + fonts.title.height + 28 * s

	muted("Name", r.x, y)
	submitted := text_field(g, fonts, t, &app.new_name, "My instance", {r.x, y + 24 * s, w, 42 * s})
	y += 90 * s

	muted("Minecraft version", r.x, y)
	version := app.versions[app.version_index] if app.version_index < len(app.versions) else "loading..."
	vr := Rect{r.x, y + 24 * s, w, 42 * s}
	field_box(g, t, vr)
	draw_text(g, &fonts.body, version, vr.x + t.spacing * s, vr.y + (vr.h - fonts.body.height) / 2, c.text)
	if button(g, fonts, t, ">", {vr.x + vr.w - 44 * s, vr.y + 4 * s, 40 * s, vr.h - 8 * s}, .Ghost, "older") {
		app.version_index = min(app.version_index + 1, max(len(app.versions) - 1, 0))
	}
	if button(g, fonts, t, "<", {vr.x + vr.w - 88 * s, vr.y + 4 * s, 40 * s, vr.h - 8 * s}, .Ghost, "newer") {
		app.version_index = max(app.version_index - 1, 0)
	}
	y += 90 * s

	muted("Mod loader", r.x, y)
	app.loader_index = segmented(g, fonts, t, LOADERS[:], app.loader_index, {r.x, y + 24 * s, w, 42 * s})
	y += 100 * s

	name := strings.trim_space(strings.to_string(app.new_name.text))
	can_create := len(name) > 0 && app.version_index < len(app.versions)
	if (button(g, fonts, t, "Create", {r.x, y, 140 * s, 46 * s}, .Primary) || submitted) && can_create {
		replace(&app.error, "")
		send(struct {
			op, name, minecraft: string,
			loader:              Maybe(string),
		} {"create_instance", name, version, LOADER_IDS[app.loader_index]})
	}
	if button(g, fonts, t, "Cancel", {r.x + 152 * s, y, 120 * s, 46 * s}) {
		app.page = .Instance
	}
}

page_settings :: proc(r: Rect) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	c := &t.colors
	page_title("Settings", r)
	w := min(r.w, 560 * s)
	y := r.y + fonts.title.height + 28 * s

	muted("When the game starts", r.x, y)
	chosen := segmented(g, fonts, t, ON_LAUNCH_LABELS[:], int(app.on_launch), {r.x, y + 24 * s, w, 42 * s})
	if chosen != int(app.on_launch) {
		app.on_launch = On_Launch(chosen)
		send(struct {op, on_launch: string} {"set_config", ON_LAUNCH_IDS[app.on_launch]})
	}
	hint := [On_Launch]string {
		.Keep_Open = "The launcher stays as it is.",
		.Hide      = "Frees the window and GPU memory while you play; a tray icon brings it back.",
		.Exit      = "Quits the launcher. The game keeps running.",
	}
	muted(hint[app.on_launch], r.x, y + 74 * s)
	y += 120 * s

	muted("Storage", r.x, y)
	if button(g, fonts, t, "Clean up unused files", {r.x, y + 24 * s, 240 * s, 42 * s}) && app.op.request == 0 {
		replace(&app.clean_result, "")
		op_start(send(struct {op: string} {"clean_storage"}), "Cleaning up")
	}
	info := app.clean_result if app.clean_result != "" else "Mods no instance uses, and libraries, assets and Java runtimes no launch needs."
	muted(fit_text(&fonts.body, info, w - 256 * s), r.x + 256 * s, y + 24 * s + (42 * s - fonts.body.height) / 2)
	y += 92 * s

	muted("Accounts", r.x, y)
	y += 26 * s
	for a in app.accounts {
		row := Rect{r.x, y, w, 48 * s}
		is_default := a.uuid == app.default_account
		clicked, hovered, _ := interact(id(concat({"account:", a.uuid})), row)
		field_box(g, t, row, is_default)
		if hovered {wash(g, row, c.surface_hover, 4 * s)}
		draw_text(g, &fonts.body, a.name, row.x + 16 * s, row.y + (row.h - fonts.body.height) / 2, c.text)
		kind := concat({a.kind, "  ·  default" if is_default else ""})
		kw := text_width(&fonts.body, kind)
		muted(kind, row.x + row.w - kw - 16 * s, row.y + (row.h - fonts.body.height) / 2)
		if clicked && !is_default {
			send(struct {op, account: string} {"set_default_account", a.uuid})
		}
		y += row.h + 8 * s
	}
	y += 8 * s

	if app.device_code != "" {
		muted("Enter this code at the Microsoft sign-in page:", r.x, y)
		draw_text(g, &fonts.title, app.device_code, r.x, y + 26 * s, c.text)
		if button(g, fonts, t, "Open sign-in page", {r.x, y + 30 * s + fonts.title.height, 200 * s, 42 * s}) {
			uri := win.utf8_to_wstring(app.device_uri, context.temp_allocator)
			win.ShellExecuteW(nil, win.L("open"), uri, nil, nil, win.SW_SHOWNORMAL)
		}
		y += 100 * s + fonts.title.height
	} else {
		if button(g, fonts, t, "Sign in with Microsoft", {r.x, y, 240 * s, 44 * s}, .Primary) {
			replace(&app.error, "")
			send(struct {op: string} {"login_microsoft"})
		}
		y += 68 * s
	}

	muted("Offline account (development, singleplayer only)", r.x, y)
	submitted := text_field(g, fonts, t, &app.offline_name, "Player name", {r.x, y + 24 * s, w - 132 * s, 42 * s})
	name := strings.trim_space(strings.to_string(app.offline_name.text))
	if (button(g, fonts, t, "Add", {r.x + w - 120 * s, y + 24 * s, 120 * s, 42 * s}) || submitted) && len(name) > 0 {
		send(struct {op, name: string} {"add_offline_account", name})
	}
}
