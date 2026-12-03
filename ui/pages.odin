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
	Theme_Editor,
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

	// Fixed layout: sidebar navigation on the left, the current page on the right.
	sidebar_w := 260 * s
	draw_slot(g, .Window, {0, 0, W, H})
	draw_slot(g, .Content, {sidebar_w, 0, W - sidebar_w, H})
	draw_slot(g, .Sidebar, {0, 0, sidebar_w, H})
	if divider := style(.Sidebar).border; divider.a > 0 {
		fill(g, {sidebar_w - s, 0, s, H}, divider)
	}

	// Logo
	logo := Rect{pad - 4 * s, pad, fonts.title.height * 1.4, fonts.title.height}
	logo_x := pad
	if style(.Logo).effect != .None {
		draw_slot(g, .Logo, {logo.x, logo.y - fonts.title.height * 0.2, logo.w, fonts.title.height * 1.4}, 0)
		logo_x += logo.w + 2 * s
	}
	draw_text(g, &fonts.title, "ferro", logo_x, pad, slot_text(.Logo))

	// Instances
	nav_x, nav_w := 10 * s, sidebar_w - 20 * s
	section_y := pad + fonts.title.height + 26 * s
	muted("Instances", pad, section_y)
	bottom_nav := 3 * (40 * s + 2 * s) + 12 * s
	list := Rect{0, section_y + fonts.body.height + 10 * s, sidebar_w - s, 0}
	list.h = H - bottom_nav - list.y - 8 * s
	offset := scroll_begin(g, "instances", list)
	y := list.y + offset
	row_h := 52 * s
	for inst, i in app.instances {
		detail := inst.minecraft if inst.loader == "vanilla" else concat({inst.minecraft, "  ·  ", inst.loader, " ", inst.loader_version})
		if nav_item(inst.id, inst.name, detail, {nav_x, y, nav_w, row_h}, i == app.selected && app.page == .Instance) {
			app.selected = i
			app.page = .Instance
		}
		y += row_h + 2 * s
	}
	if len(app.instances) == 0 {
		muted("No instances yet", pad, y + 4 * s)
	}
	scroll_end(g, t, "instances", list, y - offset - list.y)

	// Bottom navigation
	by := H - bottom_nav
	fill(g, {nav_x, by - 6 * s, nav_w, s}, style(.Sidebar).border if style(.Sidebar).border.a > 0 else c.border)
	if nav_item("nav:new", "+  New instance", "", {nav_x, by, nav_w, 40 * s}, app.page == .Create) {
		app.page = .Create
		if len(app.versions) == 0 {send(struct {op: string, snapshots: bool} {"list_versions", false})}
	}
	if nav_item("nav:modpacks", "Modpacks", "", {nav_x, by + 42 * s, nav_w, 40 * s}, app.page == .Modpacks) {
		if app.page != .Modpacks {strings.builder_reset(&app.search_field.text)}
		app.page = .Modpacks
	}
	account := ""
	for a in app.accounts {
		if a.uuid == app.default_account {account = a.name}
	}
	if nav_item("nav:settings", "Settings", account, {nav_x, by + 84 * s, nav_w, 40 * s}, app.page == .Settings, inline_detail = true) {
		app.page = .Settings
	}

	// Page
	x0 := sidebar_w + pad
	content := Rect{x0, pad, W - pad - x0, H - pad * 2 - fonts.body.height - 16 * s}
	page_t := page_transition()
	g.alpha, g.offset_y = page_t, (1 - page_t) * 10 * s
	switch app.page {
	case .Theme_Editor:
		page_theme_editor(content)
	case .Instance:
		page_instance(content)
	case .Create:
		page_create(content)
	case .Modpacks:
		page_modpacks(content)
	case .Settings:
		page_settings(content)
	}

	g.alpha, g.offset_y = 1, 0
	if app.editor.picking {
		banner := Rect{x0, H - pad - fonts.body.height - 10 * s, content.w, fonts.body.height + 16 * s}
		fill(g, banner, c.accent, 6 * s)
		draw_text(g, &fonts.body, "Click any part of the window to edit it  ·  Esc to cancel", banner.x + 12 * s, banner.y + 8 * s, c.accent_text)
	}

	// Status line
	footer := H - pad - fonts.body.height
	if app.core_error != "" || app.error != "" {
		msg := app.core_error if app.core_error != "" else app.error
		draw_text(g, &fonts.body, fit_text(&fonts.body, msg, content.w), x0, footer, c.danger)
	} else if app.op.request != 0 {
		label := app.op.label
		if app.op.total > 0 {label = fmt.tprintf("%s  ·  %s %d / %d", app.op.label, app.op_stage, app.op.done, app.op.total)}
		progress_bar(g, {x0, footer - 10 * s, min(content.w, 420 * s), 4 * s}, app.op.done, app.op.total)
		muted(label, x0, footer)
	} else if app.theme.owned && app.page != .Theme_Editor {
		muted(concat({"Theme file: ", app.theme_file, ".json in the themes folder - changes apply live"}), x0, footer)
	}

	dialog_t := dialog_transition()
	if app.dialog.kind != .None {
		ui.in_modal = true
		g.alpha, g.offset_y = dialog_t, (1 - dialog_t) * 14 * s
		draw_dialog(W, H)
		g.alpha, g.offset_y = 1, 0
		ui.in_modal = false
	}
	editor_pick_end_frame()

	icons_flush()
	gfx_frame(g, c.canvas)
	ui_end_frame()
	if ui.clicked {app.dirty = true}
}

// A sidebar entry: label, optional detail line (or inline detail on the right), hover and selected states.
nav_item :: proc(key, label, detail: string, r: Rect, selected: bool, inline_detail := false) -> bool {
	g, fonts, s := &app.gfx, &app.fonts, ui.scale
	clicked, hovered, _ := interact(id(concat({"nav:", key})), r)
	slot: Slot = .Nav_Item_Selected if selected else (.Nav_Item_Hover if hovered else .Nav_Item)
	draw_slot(g, slot, r, seed_of(key))
	color := slot_text(slot)
	pad := 12 * s
	if detail == "" || inline_detail {
		draw_text(g, &fonts.body, fit_text(&fonts.body, label, r.w - 2 * pad), r.x + pad, r.y + (r.h - fonts.body.height) / 2, color)
		if detail != "" {
			dw := text_width(&fonts.body, detail)
			muted(fit_text(&fonts.body, detail, r.w / 2), r.x + r.w - pad - min(dw, r.w / 2), r.y + (r.h - fonts.body.height) / 2)
		}
	} else {
		top := r.y + (r.h - fonts.body.height * 2 - 2 * s) / 2
		draw_text(g, &fonts.body, fit_text(&fonts.body, label, r.w - 2 * pad), r.x + pad, top, color)
		muted(fit_text(&fonts.body, detail, r.w - 2 * pad), r.x + pad, top + fonts.body.height + 2 * s)
	}
	return clicked
}

// The open dialog, centred over a dimmed window. Escape or a click outside closes it.
draw_dialog :: proc(W, H: f32) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	c := &t.colors
	draw_slot(g, .Dialog_Backdrop, {0, 0, W, H})
	w := min(W - 80 * s, 640 * s)
	h := min(H - 80 * s, 520 * s) if app.dialog.kind == .Versions else 220 * s
	panel := Rect{(W - w) / 2, (H - h) / 2, w, h}
	if ui.escape || (ui.mouse_pressed && !contains(panel, ui.mouse)) {
		close_dialog()
		return
	}
	draw_slot(g, .Dialog, panel)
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
			if hovered {draw_slot(g, .Row_Hover, row)}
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

// Page heading, with the `page.title` underline when a theme gives it a fill.
page_title :: proc(text: string, r: Rect) {
	g, fonts, s := &app.gfx, &app.fonts, ui.scale
	shown := fit_text(&fonts.title, text, r.w)
	w := draw_text(g, &fonts.title, shown, r.x, r.y, slot_text(.Page_Title))
	if style(.Page_Title).fill.a > 0 {
		draw_slot(g, .Page_Title, {r.x, r.y + fonts.title.height + 4 * s, w * 0.9 + 16 * s, 4 * s}, seed_of(text))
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
		progress_bar(g, {r.x, y, min(r.w, 520 * s), 6 * s}, app.launch.done, app.launch.total)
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
		if hovered {draw_slot(g, .Row_Hover, row)}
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
		if hovered {draw_slot(g, .Row_Hover, row)}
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

	muted("Theme", r.x, y)
	tx := r.x
	ty := y + 24 * s
	theme_button :: proc(label, id: string, x, y: f32) -> f32 {
		g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
		w := text_width(&fonts.body, label) + 32 * s
		kind: Button_Style = .Primary if app.theme_file == id else .Secondary
		if button(g, fonts, t, label, {x, y, w, 40 * s}, kind, concat({"theme:", id})) && app.theme_file != id {
			choose_theme(id)
		}
		return w + 8 * s
	}
	tx += theme_button("Ferro Dark", DEFAULT_THEME_ID, tx, ty)
	for name in app.theme_names {
		if tx > r.x + w - 120 * s {
			tx = r.x
			ty += 48 * s
		}
		tx += theme_button(name, name, tx, ty)
	}
	if button(g, fonts, t, "Open themes folder", {r.x, ty + 52 * s, 200 * s, 40 * s}, .Ghost) && app.themes_dir != "" {
		win.ShellExecuteW(nil, win.L("open"), win.utf8_to_wstring(app.themes_dir, context.temp_allocator), nil, nil, win.SW_SHOWNORMAL)
	}
	if button(g, fonts, t, "Edit theme" if app.theme.owned else "Customise (makes a copy)", {r.x + 208 * s, ty + 52 * s, 240 * s, 40 * s}) && app.themes_dir != "" {
		editor_open()
	}
	muted("Ctrl+Alt+A switches back to Ferro Dark.", r.x + 462 * s, ty + 52 * s + (40 * s - fonts.body.height) / 2)
	y = ty + 116 * s

	muted(concat({"Panel animations  ·  ", "off" if app.animation_ms == 0 else concat({itoa(app.animation_ms), " ms"})}), r.x, y)
	ms := slider(g, t, "animation", app.animation_ms, 0, 400, 25, {r.x, y + 24 * s, min(w, 420 * s), 28 * s})
	if ms != app.animation_ms {
		app.animation_ms = ms
		send(struct {op: string, animation_ms: int} {"set_config", ms})
	}
	if !app.motion {muted("Windows animations are off, so these stay instant.", r.x + 436 * s, y + 28 * s)}
	y += 72 * s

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
		if hovered {draw_slot(g, .Row_Hover, row)}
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
