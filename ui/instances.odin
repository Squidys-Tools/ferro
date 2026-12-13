package ferro_ui

// The Instances page (a filterable grid with the selected instance's details on the right), the "new instance"
// dialog, and the page for one instance with its tabs.

import "core:fmt"
import "core:strings"

// Same order as OneClient. Mods / Resource packs / Shaders must stay together (tab_content indexes from Mods).
Tab :: enum {
	Overview,
	Logs,
	Screenshots,
	Mods,
	Resource_Packs,
	Shaders,
	Worlds,
	Servers,
	Settings,
}

TABS := [?]string{"Overview", "Logs", "Screenshots", "Mods", "Resource packs", "Shaders", "Worlds", "Servers", "Settings"}
INSTANCE_FILTERS := [?]string{"All", "Modded", "Vanilla", "Modpacks"}
LOADERS := [?]string{"Vanilla", "Fabric", "Quilt", "NeoForge", "Forge"}
LOADER_IDS := [?]Maybe(string){nil, "fabric", "quilt", "neoforge", "forge"}
// Content kinds of the Mods / Resource packs / Shaders tabs, also the first three Browse kinds.
CONTENT_KINDS := [?]string{"mod", "resourcepack", "shader"}

instance_by_id :: proc(instance_id: string) -> (Instance, bool) {
	for inst in app.instances {
		if inst.id == instance_id {return inst, true}
	}
	return {}, false
}

instance_matches :: proc(inst: Instance) -> bool {
	switch app.instances_filter {
	case 1: if inst.loader == "vanilla" {return false}
	case 2: if inst.loader != "vanilla" {return false}
	case 3: if inst.modpack == "" {return false}
	}
	if app.instances_group != "" && inst.group != app.instances_group {return false}
	query := strings.trim_space(strings.to_string(app.instances_search.text))
	return query == "" || strings.contains(strings.to_lower(inst.name, context.temp_allocator), strings.to_lower(query, context.temp_allocator))
}

Filtered_Instance :: struct {
	inst:  Instance,
	index: int,
}

instance_group_label :: proc(inst: Instance) -> string {
	return inst.group if inst.group != "" else "Ungrouped"
}

instance_before :: proc(a, b: Filtered_Instance) -> bool {
	ag, bg := instance_group_label(a.inst), instance_group_label(b.inst)
	if ag != bg {return ag < bg}
	switch app.instances_sort {
	case .Name:
		if strings.to_lower(a.inst.name, context.temp_allocator) != strings.to_lower(b.inst.name, context.temp_allocator) {
			return strings.to_lower(a.inst.name, context.temp_allocator) < strings.to_lower(b.inst.name, context.temp_allocator)
		}
	case .Last_Played:
		if a.inst.last_played != b.inst.last_played {return a.inst.last_played > b.inst.last_played}
	case .Date_Created:
		if a.inst.created != b.inst.created {return a.inst.created > b.inst.created}
	case .Play_Time:
		if a.inst.play_seconds != b.inst.play_seconds {return a.inst.play_seconds > b.inst.play_seconds}
	}
	return strings.to_lower(a.inst.name, context.temp_allocator) < strings.to_lower(b.inst.name, context.temp_allocator)
}

filtered_instances :: proc() -> [dynamic]Filtered_Instance {
	items := make([dynamic]Filtered_Instance, context.temp_allocator)
	for inst, i in app.instances {
		if instance_matches(inst) {append(&items, Filtered_Instance{inst, i})}
	}
	// Demo and real libraries are small; a simple stable insertion sort avoids a dependency on ordering closures.
	for i in 1..<len(items) {
		for j := i; j > 0 && instance_before(items[j], items[j - 1]); j -= 1 {
			items[j], items[j - 1] = items[j - 1], items[j]
		}
	}
	return items
}

page_instances :: proc(r: Rect) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	c := &t.colors
	inst, has_selected := selected_instance()
	panel_w := 300 * s if has_selected && r.w > 700 * s else 0
	left := Rect{r.x, r.y, r.w - (panel_w + 24 * s if panel_w > 0 else 0), r.h}

	page_title("Instances", left)
	muted("Your instances, modded or vanilla. Double-click one to open it.", left.x, left.y + fonts.title.height + 6 * s)
	if button(g, fonts, t, "New instance", {left.x + left.w - 160 * s, left.y + 4 * s, 160 * s, 40 * s}, .Primary, icon = Icon.Add) {
		open_new_instance()
	}

	fy := left.y + fonts.title.height + 44 * s
	app.instances_filter = tabs(g, fonts, t, INSTANCE_FILTERS[:], app.instances_filter, left.x, fy + 10 * s)
	search_w := min(260 * s, left.w * 0.4)
	text_field(g, fonts, t, &app.instances_search, "Search instances", {left.x + left.w - search_w, fy, search_w, 38 * s})

	sort_labels := [?]string{"Name", "Last played", "Date created", "Play time"}
	sort_x := left.x
	muted("Sort", sort_x, fy + 52 * s)
	new_sort := segmented(g, fonts, t, sort_labels[:], int(app.instances_sort), {sort_x + 42 * s, fy + 42 * s, 430 * s, 34 * s})
	if new_sort != int(app.instances_sort) {
		app.instances_sort = Instance_Sort(new_sort)
		send(struct {op, instances_sort: string} {"set_config", INSTANCE_SORT_IDS[app.instances_sort]})
	}

	// Group chips. Groups themselves come from instance.toml; "All" is the empty selection.
	groups := make([dynamic]string, context.temp_allocator)
	for inst in app.instances {
		if inst.group == "" {continue}
		found := false
		for group in groups {if group == inst.group {found = true; break}}
		if !found {append(&groups, inst.group)}
	}
	for i in 1..<len(groups) {
		for j := i; j > 0 && groups[j] < groups[j - 1]; j -= 1 {groups[j], groups[j - 1] = groups[j - 1], groups[j]}
	}
	gx := left.x
	gy := fy + 82 * s
	aw := text_width(&fonts.body, "All") + 30 * s
	if button(g, fonts, t, "All", {gx, gy, aw, 32 * s}, .Primary if app.instances_group == "" else .Ghost) {replace(&app.instances_group, "")}
	gx += aw + 8 * s
	for group in groups {
		gw := text_width(&fonts.body, group) + 30 * s
		if gx + gw > left.x + left.w {break}
		if button(g, fonts, t, fit_text(&fonts.body, group, 140 * s), {gx, gy, gw, 32 * s}, .Primary if app.instances_group == group else .Ghost) {
			replace(&app.instances_group, group)
		}
		gx += gw + 8 * s
	}
	fill(g, {left.x, fy + 122 * s, left.w, s}, c.border)

	grid := Rect{left.x, fy + 134 * s, left.w, left.y + left.h - fy - 134 * s}
	gap := 14 * s
	cols := max(1, int((grid.w + gap) / (230 * s + gap)))
	card_w := (grid.w - 10 * s - gap * f32(cols - 1)) / f32(cols)
	card_h := card_w * 0.6
	offset := scroll_begin(g, "instances", grid)
	items := filtered_instances()
	shown := 0
	col := 0
	y := grid.y + offset
	last_group := ""
	for item in items {
		group := instance_group_label(item.inst)
		if group != last_group {
			if shown > 0 && col != 0 {
				y += card_h + gap
				col = 0
			}
			draw_text(g, &fonts.strong, group, grid.x, y + 3 * s, c.text_muted)
			y += fonts.strong.height + 10 * s
			last_group = group
		}
		card := Rect{grid.x + f32(col) * (card_w + gap), y, card_w, card_h}
		shown += 1
		clicked, hovered, _ := interact(id(concat({"inst:", item.inst.id})), card)
		slot: Slot = .Card_Selected if item.index == app.selected else (.Card_Hover if hovered else .Card)
		instance_cover(item.inst, card, slot)
		draw_text(g, &fonts.title, fit_text(&fonts.title, item.inst.name, card.w - 28 * s), card.x + 14 * s, card.y + card.h - 14 * s - fonts.body.height - fonts.title.height - 2 * s, c.text)
		muted(fit_text(&fonts.body, instance_detail(item.inst), card.w - 28 * s), card.x + 14 * s, card.y + card.h - 12 * s - fonts.body.height)
		if clicked {
			app.selected = item.index
			if ui.double {open_instance(item.index)}
		}
		col += 1
		if col == cols {
			col = 0
			y += card_h + gap
		}
	}
	content_h := y - grid.y - offset + (card_h if col != 0 else 0)
	if shown == 0 {
		muted("No instances yet. Create one, or install a modpack from Browse." if len(app.instances) == 0 else "Nothing matches.", grid.x, grid.y + 8 * s)
	}
	scroll_end(g, t, "instances", grid, content_h)

	if panel_w > 0 {
		instance_panel(inst, {r.x + r.w - panel_w, r.y, panel_w, r.h})
	}
}

// Details of the selected instance on the Instances page.
instance_panel :: proc(inst: Instance, r: Rect) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	c := &t.colors
	draw_slot(g, .Panel, r)
	cover := Rect{r.x + 12 * s, r.y + 12 * s, r.w - 24 * s, 150 * s}
	instance_cover(inst, cover, .Card)
	if inst.modpack != "" {
		chip := "Modpack"
		cw := text_width(&fonts.body, chip) + 16 * s
		fill(g, {cover.x + cover.w - cw - 10 * s, cover.y + 10 * s, cw, fonts.body.height + 8 * s}, {0, 0, 0, 0.45}, 4 * s)
		draw_text(g, &fonts.body, chip, cover.x + cover.w - cw - 2 * s, cover.y + 14 * s, c.text)
	}
	x := r.x + 20 * s
	w := r.w - 40 * s
	y := cover.y + cover.h + 18 * s
	draw_text(g, &fonts.title, fit_text(&fonts.title, inst.name, w), x, y, c.text)
	y += fonts.title.height + 4 * s
	muted(fit_text(&fonts.body, instance_detail(inst), w), x, y)
	y += fonts.body.height + 18 * s

	loader := loader_label(inst.loader)
	if inst.loader != "vanilla" {loader = concat({loader, " ", inst.loader_version})}
	rows := [?][2]string {
		{"Minecraft", inst.minecraft},
		{"Loader", loader},
		{"Last played", format_last_played(inst.last_played)},
		{"Playtime", format_playtime(inst.play_seconds)},
	}
	for row in rows {
		muted(row[0], x, y)
		vw := text_width(&fonts.body, fit_text(&fonts.body, row[1], w * 0.6))
		draw_text(g, &fonts.body, fit_text(&fonts.body, row[1], w * 0.6), x + w - vw, y, c.text)
		y += fonts.body.height + 10 * s
		fill(g, {x, y - 5 * s, w, s}, c.border)
		y += 6 * s
	}

	by := r.y + r.h - 20 * s - 42 * s
	label := launch_label(inst)
	if button(g, fonts, t, label, {x, by, w - 156 * s, 42 * s}, .Primary, "panel", Icon.Play if label == "Launch" else nil) && label == "Launch" {
		launch_instance(inst)
	}
	if icon_button(.Copy, {x + w - 146 * s, by, 42 * s, 42 * s}, "panel-copy") {open_dialog(.Duplicate, inst.name, inst.id)}
	if icon_button(.Settings, {x + w - 94 * s, by, 42 * s, 42 * s}, "panel-open") {open_instance(app.selected)}
	if icon_button(.Folder, {x + w - 42 * s, by, 42 * s, 42 * s}, "panel-folder") {open_path(inst.dir)}
}

// ---------------------------------------------------------------------------------------------------------------
// New instance

New_Type :: enum {
	Scratch,
	Modpack,
	Import,
}

Import_Detect_Command :: struct {
	op: string,
	paths: [dynamic]string,
}

start_import_detect :: proc() {
	paths := make([dynamic]string, context.temp_allocator)
	if app.import_extra != "" {append(&paths, strings.clone(app.import_extra, context.temp_allocator))}
	app.import_request = send(Import_Detect_Command{"import_detect", paths})
	app.import_loading = true
	scroll_reset("import-sources")
}

selected_import_count :: proc() -> int {
	count := 0
	for c in app.import_candidates {
		if c.selected {count += 1}
	}
	return count
}

start_selected_import :: proc() {
	selections := make([dynamic]Import_Selection, context.temp_allocator)
	for c in app.import_candidates {
		if !c.selected {continue}
		approved := make([dynamic]Import_External_Link, context.temp_allocator)
		if c.include_external_links {
			for link in c.external_links {
				if !link.refused {append(&approved, link)}
			}
		}
		append(&selections, Import_Selection {
			source = c.source,
			path = c.path,
			source_root = c.source_root if c.source_root != "" else nil,
			profile = c.profile if c.profile != "" else nil,
			name = c.name,
			external_links = c.external_links,
			approved_external_links = approved,
			include_external_links = c.include_external_links,
		})
	}
	if len(selections) == 0 {return}
	op_start(send(Import_Command{"import_instances", selections}), "Importing instances")
	close_dialog()
}

open_new_instance :: proc() {
	open_dialog(.New_Instance, "New instance")
	app.new_step = 0
	app.new_type = .Scratch
	replace(&app.import_extra, "")
	if len(app.versions) == 0 {send(struct {op: string, snapshots: bool} {"list_versions", false})}
}

import_display_path :: proc(path: string) -> string {
	unc_prefix := `\\?\UNC\`
	if strings.has_prefix(path, unc_prefix) {
		return concat({`\\`, path[len(unc_prefix):]})
	}
	verbatim_prefix := `\\?\`
	if strings.has_prefix(path, verbatim_prefix) {
		return path[len(verbatim_prefix):]
	}
	return path
}

import_actionable_link_count :: proc(links: []Import_External_Link) -> int {
	count := 0
	for link in links {
		if !link.refused {count += 1}
	}
	return count
}

import_row_height :: proc(scale: f32, link_count, actionable_count: int) -> f32 {
	// One header line ("Linked folders outside the launcher's folder:") and then one line per link.
	lines := link_count + (1 if link_count > 0 else 0)
	height := (58 + f32(lines) * 20) * scale
	if actionable_count > 0 {height += 28 * scale}
	return height
}

import_row_control_rects :: proc(row: Rect, scale: f32) -> (select, include_links: Rect) {
	select = {row.x + row.w - 42 * scale, row.y + 8 * scale, 34 * scale, 34 * scale}
	include_links = {row.x + row.w - 42 * scale, row.y + row.h - 32 * scale, 34 * scale, 28 * scale}
	return
}

dialog_new_instance :: proc(panel: Rect) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	c := &t.colors
	// Left: a preview of what's being made.
	preview := Rect{panel.x, panel.y, panel.w * 0.38, panel.h}
	name := strings.trim_space(strings.to_string(app.new_name.text))
	version := app.versions[app.version_index] if app.version_index < len(app.versions) else "..."
	shown := Instance{id = name if name != "" else "new", name = name if name != "" else "New instance", minecraft = version, loader = "vanilla"}
	if id, ok := LOADER_IDS[app.loader_index].?; ok {shown.loader = id}
	instance_cover(shown, preview, .Card)
	px := preview.x + 24 * s
	py := preview.y + preview.h - 24 * s - 4 * (fonts.body.height + 8 * s)
	draw_text(g, &fonts.title, fit_text(&fonts.title, shown.name, preview.w - 48 * s), px, py - fonts.title.height - 26 * s, c.text)
	muted(instance_detail(shown), px, py - 22 * s)
	type_labels := [New_Type]string{.Scratch = "Custom", .Modpack = "Modpack", .Import = "Imported"}
	facts := [?][2]string{{"Type", type_labels[app.new_type]}, {"Minecraft", version}, {"Loader", loader_label(shown.loader)}, {"Folder", "Its own"}}
	for f in facts {
		muted(f[0], px, py)
		vw := text_width(&fonts.body, f[1])
		draw_text(g, &fonts.body, f[1], preview.x + preview.w - 24 * s - vw, py, c.text)
		py += fonts.body.height + 8 * s
	}

	// Right: the steps.
	r := Rect{preview.x + preview.w + 28 * s, panel.y + 26 * s, panel.w - preview.w - 56 * s, panel.h - 52 * s}
	if icon_button(.Close, {panel.x + panel.w - 44 * s, panel.y + 16 * s, 28 * s, 28 * s}, "new-close", framed = false) {
		close_dialog()
		return
	}
	footer_y := r.y + r.h - 40 * s
	switch app.new_step {
	case 0:
		page_title("Choose a type", r)
		muted("Mods, resource packs and shaders can be added to any of them later.", r.x, r.y + fonts.title.height + 6 * s)
		y := r.y + fonts.title.height + 40 * s
		Option :: struct {
			kind:        New_Type,
			icon:        Icon,
			title, text: string,
		}
		options := [?]Option {
			{.Scratch, .Sliders, "Start from scratch", "Pick a Minecraft version and a mod loader, then add mods yourself."},
			{.Modpack, .Puzzle, "Modpack", "Install a ready-made pack from Modrinth. It gets its own folder."},
			{.Import, .Upload, "Import", "Copy instances from Prism, CurseForge, the official launcher or Modrinth."},
		}
		for o in options {
			row := Rect{r.x, y, r.w, 76 * s}
			clicked, hovered, _ := interact(id(concat({"type:", o.title})), row)
			slot: Slot = .Card_Selected if app.new_type == o.kind else (.Card_Hover if hovered else .Card)
			draw_slot(g, slot, row)
			glyph(g, o.icon, row.x + 30 * s, row.y + row.h / 2, c.accent if app.new_type == o.kind else c.text_muted)
			draw_text(g, &fonts.strong, o.title, row.x + 58 * s, row.y + 16 * s, c.text)
			muted(fit_text(&fonts.body, o.text, row.w - 76 * s), row.x + 58 * s, row.y + 20 * s + fonts.strong.height)
			if clicked {
				app.new_type = o.kind
				if ui.double {new_instance_next()}
			}
			y += row.h + 10 * s
		}
		if button(g, fonts, t, "Next", {r.x + r.w - 110 * s, footer_y, 110 * s, 40 * s}, .Primary) {new_instance_next()}
		if button(g, fonts, t, "Cancel", {r.x + r.w - 220 * s, footer_y, 100 * s, 40 * s}, .Ghost) {close_dialog()}
	case 1:
		page_title("Start from scratch", r)
		y := r.y + fonts.title.height + 28 * s
		muted("Name", r.x, y)
		submitted := text_field(g, fonts, t, &app.new_name, "My instance", {r.x, y + 24 * s, r.w, 42 * s})
		y += 92 * s
		muted("Minecraft version", r.x, y)
		next := stepper("new-version", version, app.version_index, len(app.versions), {r.x, y + 24 * s, r.w, 42 * s})
		if next >= 0 {app.version_index = next}
		y += 92 * s
		muted("Mod loader", r.x, y)
		app.loader_index = segmented(g, fonts, t, LOADERS[:], app.loader_index, {r.x, y + 24 * s, r.w, 42 * s})
		can_create := len(name) > 0 && app.version_index < len(app.versions)
		if !can_create {muted("Give it a name to continue.", r.x, footer_y + 10 * s)}
		if (button(g, fonts, t, "Create", {r.x + r.w - 110 * s, footer_y, 110 * s, 40 * s}, .Primary) || submitted) && can_create {
			replace(&app.error, "")
			op_start(send(struct {
				op, name, minecraft: string,
				loader:              Maybe(string),
			} {"create_instance", name, version, LOADER_IDS[app.loader_index]}), "Creating instance")
			close_dialog()
		}
		if button(g, fonts, t, "Back", {r.x + r.w - 220 * s, footer_y, 100 * s, 40 * s}, .Ghost) {app.new_step = 0}
	case 2:
		page_title("Import instances", r)
		muted("Choose instances to copy into ferro. The original launchers are never changed.", r.x, r.y + fonts.title.height + 6 * s)
		y := r.y + fonts.title.height + 38 * s
		if button(g, fonts, t, "Choose folder...", {r.x, y, 150 * s, 38 * s}, .Ghost) {
			path, picked := folder_dialog()
			if picked {
				replace(&app.import_extra, path)
				start_import_detect()
			}
		}
		if button(g, fonts, t, "Import modpack file...", {r.x + 160 * s, y, 190 * s, 38 * s}, .Ghost) {
			path, picked := file_dialog(save = false, filter = MODPACK_FILTER)
			if picked {
				op_start(send(struct {op, path: string} {"import_modpack", path}), "Importing modpack")
				close_dialog()
			}
		}
		if button(g, fonts, t, "Refresh", {r.x + r.w - 100 * s, y, 100 * s, 38 * s}, .Ghost) && !app.import_loading {
			start_import_detect()
		}
		y += 48 * s
		if app.import_extra != "" {
			muted(fit_text(&fonts.body, concat({"Including ", app.import_extra}), r.w), r.x, y)
			y += fonts.body.height + 8 * s
		}
		list := Rect{r.x, y, r.w, footer_y - y - 10 * s}
		offset := scroll_begin(g, "import-sources", list)
		iy := list.y + offset
		row_h := 58 * s
		sources := [?][2]string{{"prism", "Prism Launcher"}, {"multimc", "MultiMC"}, {"curseforge", "CurseForge"}, {"official", "Minecraft Launcher"}, {"modrinth", "Modrinth App"}}
		for source in sources {
			header := false
			for cand, i in app.import_candidates {
				if cand.source != source[0] {continue}
				if !header {
					draw_text(g, &fonts.strong, source[1], r.x, iy, c.text_muted)
					iy += fonts.strong.height + 8 * s
					header = true
				}
				actionable_links := import_actionable_link_count(cand.external_links[:])
				row_h := import_row_height(s, len(cand.external_links), actionable_links)
				row := Rect{r.x, iy, r.w - 12 * s, row_h}
				if row.y + row.h >= list.y && row.y <= list.y + list.h {
					select_rect, links_rect := import_row_control_rects(row, s)
					_, hovered, _ := interact(id(concat({"import-row:", cand.source, ":", cand.path})), row, focusable = false)
					draw_slot(g, .Card_Hover if hovered else .Card, row)
					draw_text(g, &fonts.strong, fit_text(&fonts.strong, cand.name, row.w - 110 * s), row.x + 14 * s, row.y + 9 * s, c.text)
					loader := cand.loader
					if cand.loader_version != "" {loader = concat({loader, " ", cand.loader_version})}
					detail := fmt.tprintf("%s  ·  %s  ·  %s", cand.minecraft, loader, format_bytes(cand.size))
					if len(cand.warnings) > 0 {detail = concat({detail, "  ·  warning"})}
					muted(fit_text(&fonts.body, detail, row.w - 110 * s), row.x + 14 * s, row.y + 13 * s + fonts.strong.height)
					if cand.error != "" {
						muted(fit_text(&fonts.body, cand.error, row.w - 110 * s), row.x + 14 * s, row.y + row_h - 20 * s)
					}
					if len(cand.external_links) > 0 {
						links_y := row.y + 16 * s + fonts.strong.height + fonts.body.height
						muted("Linked folders outside the launcher's folder:", row.x + 14 * s, links_y)
						inner := Rect{row.x + 38 * s, links_y, row.w - 38 * s - 14 * s, 0}
						arrow := " -> "
						for link, link_index in cand.external_links {
							ly := links_y + f32(link_index + 1) * 20 * s
							size := format_bytes(link.size)
							if link.size_capped {size = concat({">= ", size})}
							suffix := fmt.tprintf(" (%s)", size)
							if link.refused {suffix = concat({suffix, "  ·  refused"})}
							name := fit_text(&fonts.body, link.path, inner.w / 3)
							target_width := inner.w - text_width(&fonts.body, name) - text_width(&fonts.body, arrow) - text_width(&fonts.body, suffix)
							target := fit_text_left(&fonts.body, import_display_path(link.target), target_width)
							muted(concat({name, arrow, target, suffix}), inner.x, ly)
						}
					}
					if actionable_links > 0 {
						muted("Copy the listed links", row.x + 14 * s, row.y + row.h - 25 * s)
						app.import_candidates[i].include_external_links = checkbox(concat({"import-links:", cand.source, ":", cand.path}), cand.include_external_links, links_rect)
					}
					if cand.error == "" {
						app.import_candidates[i].selected = checkbox(concat({"import-select:", cand.source, ":", cand.path}), cand.selected, select_rect)
					}
				}
				iy += row_h + 8 * s
			}
			if header {iy += 6 * s}
		}
		if app.import_loading {
			muted("Scanning launchers...", r.x, iy + 8 * s)
			iy += fonts.body.height + 8 * s
		} else if len(app.import_candidates) == 0 {
			muted("No importable instances found. Use Choose folder... to pick one.", r.x, iy + 8 * s)
			iy += fonts.body.height + 8 * s
		}
		scroll_end(g, t, "import-sources", list, iy - offset - list.y)
		count := selected_import_count()
		if count == 0 && !app.import_loading {muted("Select at least one instance.", r.x, footer_y + 10 * s)}
		if button(g, fonts, t, fmt.tprintf("Import (%d)", count), {r.x + r.w - 120 * s, footer_y, 120 * s, 40 * s}, .Primary, automation = "button:Import selected") && count > 0 {
			start_selected_import()
		}
		if button(g, fonts, t, "Back", {r.x + r.w - 230 * s, footer_y, 100 * s, 40 * s}, .Ghost) {app.new_step = 0}
	}
}

new_instance_next :: proc() {
	switch app.new_type {
	case .Scratch:
		app.new_step = 1
	case .Modpack:
		close_dialog()
		open_browse(3)
	case .Import:
		if app.import_path != "" {
			// A dropped .mrpack still uses the direct modpack import flow.
			if op_busy("importing a modpack") {return}
			close_dialog()
			path := strings.clone(app.import_path, context.temp_allocator)
			replace(&app.import_path, "")
			op_start(send(struct {op, path: string} {"import_modpack", path}), "Importing modpack")
		} else {
			app.new_step = 2
			start_import_detect()
		}
	}
}

// ---------------------------------------------------------------------------------------------------------------
// One instance

page_instance :: proc(r: Rect) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	inst, ok := selected_instance()
	if !ok {
		// Right after an update relaunch the instance list is still loading.
		if !app.update.restore_instance {app.page = .Instances}
		return
	}
	y := r.y + back_link(r.x, r.y)
	page_title(inst.name, {r.x, y, r.w - 260 * s, 0}, &fonts.hero)
	sub := instance_detail(inst)
	if inst.loader != "vanilla" {sub = concat({sub, " ", inst.loader_version})}
	if inst.modpack != "" {sub = concat({sub, "  ·  from ", inst.modpack})}
	muted(fit_text(&fonts.body, sub, r.w - 260 * s), r.x, y + fonts.hero.height + 2 * s)

	bx := r.x + r.w - 150 * s
	by := y + (fonts.hero.height - 44 * s) / 2 + 6 * s
	label := launch_label(inst)
	if button(g, fonts, t, label, {bx, by, 150 * s, 44 * s}, .Primary, "instance", Icon.Play if label == "Launch" else nil) && label == "Launch" {
		launch_instance(inst)
	}
	if icon_button(.Share, {bx - 52 * s, by, 44 * s, 44 * s}, "export") && app.op.request == 0 {
		open_dialog(.Export, inst.name, inst.id)
	}
	if icon_button(.Folder, {bx - 104 * s, by, 44 * s, 44 * s}, "folder") {open_path(inst.dir)}

	ty := y + fonts.hero.height + fonts.body.height + 30 * s
	app.tab = Tab(tabs(g, fonts, t, TABS[:], int(app.tab), r.x + 2 * s, ty))
	body := Rect{r.x, ty + fonts.body.height + 26 * s, r.w, 0}
	body.h = r.y + r.h - body.y
	switch app.tab {
	case .Overview: tab_overview(body, inst)
	case .Logs: tab_logs(body, inst)
	case .Screenshots: tab_screenshots(body, inst)
	case .Worlds: tab_worlds(body, inst)
	case .Servers: tab_servers(body, inst)
	case .Mods, .Resource_Packs, .Shaders: tab_content(body, inst, int(app.tab) - int(Tab.Mods))
	case .Settings: tab_settings(body, inst)
	}
}

tab_overview :: proc(r: Rect, inst: Instance) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	c := &t.colors
	offset := scroll_begin(g, "overview", r)
	y := r.y + offset

	// Play history
	gap := 14 * s
	cw := (r.w - 10 * s - 3 * gap) / 4
	average: i64 = inst.play_seconds / i64(inst.sessions) if inst.sessions > 0 else 0
	stats := [4][2]string {
		{"Total playtime", format_playtime(inst.play_seconds)},
		{"Sessions", fmt.tprint(inst.sessions)},
		{"Average session", format_playtime(average)},
		{"Last played", format_last_played(inst.last_played)},
	}
	for st, i in stats {
		card := Rect{r.x + f32(i) * (cw + gap), y, cw, 92 * s}
		draw_slot(g, .Panel, card)
		muted(st[0], card.x + 18 * s, card.y + 16 * s)
		draw_text(g, &fonts.title, fit_text(&fonts.title, st[1], card.w - 36 * s), card.x + 18 * s, card.y + 22 * s + fonts.body.height, c.text)
	}
	y += 92 * s + 28 * s

	w := r.w - 10 * s
	row_h := 64 * s
	section_label("DETAILS", r.x + 2 * s, y)
	y += fonts.strong.height + 10 * s
	loader := loader_label(inst.loader)
	if inst.loader != "vanilla" {loader = concat({loader, " ", inst.loader_version})}
	setting_row({r.x, y, w, row_h}, concat({"Minecraft ", inst.minecraft, "  ·  ", loader}), "Change the version or loader in the Settings tab.", 0, Icon.Info)
	y += row_h + 8 * s
	if inst.modpack != "" {
		ctl := setting_row({r.x, y, w, row_h}, concat({"From ", inst.modpack}), "Installed as a modpack; its mods are listed under Mods.", 190 * s, Icon.Puzzle)
		checked := app.modpack_for == inst.id && app.modpack_checked
		label := "Modpack is current" if checked && app.modpack_update.instance == "" else "Check for pack update"
		if button(g, fonts, t, label, ctl) && !checked && app.op.request == 0 {
			op_start(send(struct {op, instance: string} {"check_modpack_update", inst.id}), "Checking modpack")
		}
		y += row_h + 8 * s
		if app.modpack_update.instance == inst.id && app.modpack_update.new_version_id != "" {
			u := &app.modpack_update
			shown := min(len(u.changes), 5)
			panel_h := (112 + f32(shown) * 20) * s
			panel := Rect{r.x, y, w, panel_h}
			draw_slot(g, .Panel, panel)
			draw_text(g, &fonts.strong, fmt.tprintf("Update to %s", u.new_version_number), panel.x + 18 * s, panel.y + 15 * s, c.text)
			adds, updates, removes, conflicts := 0, 0, 0, 0
			for ch in u.changes {
				switch ch.action {
				case "add": adds += 1
				case "remove": removes += 1
				case "conflict": conflicts += 1
				case: updates += 1
				}
			}
			muted(fmt.tprintf("%d added  -  %d updated  -  %d removed  -  %d conflicts. Mods and configs you added stay in place.", adds, updates, removes, conflicts), panel.x + 18 * s, panel.y + 20 * s + fonts.strong.height)
			cy := panel.y + 44 * s + fonts.strong.height
			for ch, i in u.changes {
				if i >= shown {break}
				mark := "+" if ch.action == "add" else "-" if ch.action == "remove" else "!" if ch.action == "conflict" else "~"
				color := c.success if ch.action == "add" else c.danger if ch.action == "remove" || ch.action == "conflict" else c.accent
				draw_text(g, &fonts.body, mark, panel.x + 20 * s, cy, color)
				label := ch.path
				if ch.action == "conflict" {label = concat({label, "  ·  keeping your file"})}
				muted(fit_text(&fonts.body, label, panel.w - 220 * s), panel.x + 40 * s, cy)
				cy += 20 * s
			}
			if len(u.changes) > shown {muted(fmt.tprintf("...and %d more", len(u.changes) - shown), panel.x + 40 * s, cy)}
			by := panel.y + panel.h - 46 * s
			muted(fit_text(&fonts.body, "Pack files are replaced after you confirm.", panel.w - 210 * s), panel.x + 18 * s, by + 12 * s)
			if button(g, fonts, t, "Update modpack", {panel.x + panel.w - 180 * s, by, 160 * s, 38 * s}, .Primary) && app.op.request == 0 {
				op_start(send(struct {op, instance, version_id: string} {"apply_modpack_update", inst.id, u.new_version_id}), "Updating modpack", "modpack-update")
			}
			y += panel_h + 8 * s
		}
	}
	ctl := setting_row({r.x, y, w, row_h}, "Game folder", inst.dir, 120 * s, Icon.Folder)
	if button(g, fonts, t, "Open", ctl) {open_path(inst.dir)}
	y += row_h + 8 * s
	ctl = setting_row({r.x, y, w, row_h}, "Duplicate instance", "Copy it as a separate instance; worlds are optional.", 120 * s, Icon.Copy)
	if button(g, fonts, t, "Duplicate", ctl) && app.op.request == 0 {open_dialog(.Duplicate, inst.name, inst.id)}
	y += row_h + 8 * s
	ctl = setting_row({r.x, y, w, row_h}, "Export as modpack", "Save a Modrinth .mrpack others can import.", 120 * s, Icon.Share)
	if button(g, fonts, t, "Export...", ctl) && app.op.request == 0 {
		open_dialog(.Export, inst.name, inst.id)
	}
	y += row_h + 28 * s

	section_label("DANGER ZONE", r.x + 2 * s, y)
	y += fonts.strong.height + 10 * s
	ctl = setting_row({r.x, y, w, row_h}, "Delete instance", "Removes its worlds, mods, settings and screenshots.", 120 * s, Icon.Delete)
	if button(g, fonts, t, "Delete", ctl) && app.op.request == 0 {open_dialog(.Delete, inst.name, inst.id)}
	y += row_h + 16 * s
	scroll_end(g, t, "overview", r, y - offset - r.y)
}

update_info :: proc(e: Content_Entry) -> (Update_Info, bool) {
	for u in app.updates {
		if u.file_name == e.file_name && u.kind == e.kind {return u, true}
	}
	return {}, false
}

update_for :: proc(e: Content_Entry) -> (string, bool) {
	u, ok := update_info(e)
	return u.version, ok
}

request_content_removal :: proc(instance: string, e: Content_Entry) {
	title := e.title if e.title != "" else e.file_name
	open_dialog(.Remove_Content, title, instance, e.project_id, e.file_name, e.kind)
}

// Installed entries that declare `project_id` as a required dependency. The first title is enough for the
// confirmation copy; the count covers the rest.
content_dependents :: proc(project_id: string) -> (first: string, count: int) {
	if project_id == "" {return}
	for e in app.content {
		for required in e.requires {
			if required != project_id {continue}
			count += 1
			if first == "" {first = e.title if e.title != "" else e.file_name}
			break
		}
	}
	return
}

// Mods, resource packs or shaders installed in the instance (`kind` indexes CONTENT_KINDS).
tab_content :: proc(r: Rect, inst: Instance, kind: int) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	c := &t.colors
	if app.content_for != inst.id {request_content(inst.id)}
	busy := app.op.request != 0
	kind_id := CONTENT_KINDS[kind]
	nouns := [3]string{"mods", "resource packs", "shaders"}

	query := strings.to_lower(strings.trim_space(strings.to_string(app.content_search.text)), context.temp_allocator)
	count := 0
	for e in app.content {
		if e.kind == kind_id {count += 1}
	}
	text_field(g, fonts, t, &app.content_search, "Search installed", {r.x, r.y, min(280 * s, r.w * 0.35), 40 * s})
	muted(fmt.tprintf("%d %s", count, nouns[kind]), r.x + min(280 * s, r.w * 0.35) + 16 * s, r.y + (40 * s - fonts.body.height) / 2)
	add_w := 150 * s
	if button(g, fonts, t, "Add content", {r.x + r.w - add_w, r.y, add_w, 40 * s}, .Primary, icon = Icon.Add) {
		open_browse(kind, inst.id)
	}
	ux := r.x + r.w - add_w - 12 * s - 180 * s
	if len(app.updates) > 0 {
		if button(g, fonts, t, fmt.tprintf("Update all (%d)", len(app.updates)), {ux, r.y, 180 * s, 40 * s}, icon = Icon.Refresh) && !busy {
			op_start(send(struct {op, instance: string} {"apply_updates", inst.id}), "Updating")
		}
	} else {
		label := "Up to date" if app.updates_checked else "Check for updates"
		if button(g, fonts, t, label, {ux, r.y, 180 * s, 40 * s}, icon = Icon.Check if app.updates_checked else Icon.Refresh) && !busy {
			op_start(send(struct {op, instance: string} {"check_updates", inst.id}), "Checking for updates")
		}
	}

	list := Rect{r.x, r.y + 56 * s, r.w, r.h - 56 * s}
	offset := scroll_begin(g, "content", list)
	base_row_h := max(60 * s, f32(app.icons.cell) + 16 * s)
	y := list.y + offset
	for e in app.content {
		if e.kind != kind_id {continue}
		if query != "" && !strings.contains(strings.to_lower(e.title, context.temp_allocator), query) {continue}
		row_h := base_row_h + (20 * s if e.duplicate_disabled else 0)
		row := Rect{r.x, y, r.w - 12 * s, row_h}
		visible := row.y + row.h >= list.y && row.y <= list.y + list.h
		key := concat({e.kind, "/", e.file_name})
		if !visible {
			if u, has := update_info(e); has {
				if icon_button(.Refresh, {row.x + row.w - 90 * s, row.y + (row_h - 36 * s) / 2, 36 * s, 36 * s}, concat({"update:", key}), framed = false, draw = false) && !busy {
					op_start(send(struct {op, instance, project_id, version_id: string} {"apply_update", inst.id, u.project_id, u.version_id}), "Updating", u.project_id)
				}
			}
			enabled := toggle(key, e.enabled, {row.x + row.w - 140 * s, row.y, 48 * s, row_h}, draw = false)
			if enabled != e.enabled && !busy {
				send(struct {
					op, instance, kind, file_name: string,
					enabled:                       bool,
				} {"set_content_enabled", inst.id, e.kind, e.file_name, enabled})
			}
			if icon_button(.Delete, {row.x + row.w - 50 * s, row.y + (row_h - 36 * s) / 2, 36 * s, 36 * s}, key, framed = false, draw = false) && !busy {
				request_content_removal(inst.id, e)
			}
			y += row_h + 8 * s
			continue
		}
		_, hovered, _ := interact(id(concat({"row:", e.kind, e.file_name})), row, focusable = false)
		draw_slot(g, .Card_Hover if hovered else .Card, row)
		icon := f32(app.icons.cell)
		draw_icon(g, e.icon_url, row.x + 10 * s, row.y + (row_h - icon) / 2)
		tx := row.x + icon + 24 * s
		text_w := row.w - (tx - row.x) - 180 * s
		text_color := c.text if e.enabled else c.text_muted
		draw_text(g, &fonts.strong, fit_text(&fonts.strong, e.title, text_w), tx, row.y + base_row_h / 2 - fonts.strong.height - 1 * s, text_color)
		detail := e.version if e.version != "" else e.file_name
		if e.source == "curseforge" {detail = concat({detail, "  ·  CurseForge"})}
		if e.dependency {detail = concat({detail, "  ·  dependency"})}
		if !e.enabled {detail = concat({detail, "  ·  disabled"})}
		dw := muted(fit_text(&fonts.body, detail, text_w * 0.7), tx, row.y + base_row_h / 2 + 2 * s)
		if v, has := update_for(e); has {
			draw_text(g, &fonts.body, fit_text(&fonts.body, concat({"  ->  ", v}), text_w * 0.3), tx + dw, row.y + base_row_h / 2 + 2 * s, c.accent)
		}
		if e.duplicate_disabled {
			note := "Also has a .disabled copy - remove one in the folder"
			draw_text(g, &fonts.body, fit_text(&fonts.body, note, text_w), tx, row.y + base_row_h / 2 + fonts.body.height + 5 * s, slot_text(.Card))
		}
		if u, has := update_info(e); has {
			if icon_button(.Refresh, {row.x + row.w - 90 * s, row.y + (row_h - 36 * s) / 2, 36 * s, 36 * s}, concat({"update:", key}), framed = false) && !busy {
				op_start(send(struct {op, instance, project_id, version_id: string} {"apply_update", inst.id, u.project_id, u.version_id}), "Updating", u.project_id)
			}
		}
		enabled := toggle(key, e.enabled, {row.x + row.w - 140 * s, row.y, 48 * s, row_h})
		if enabled != e.enabled && !busy {
			send(struct {
				op, instance, kind, file_name: string,
				enabled:                       bool,
			} {"set_content_enabled", inst.id, e.kind, e.file_name, enabled})
		}
		if icon_button(.Delete, {row.x + row.w - 50 * s, row.y + (row_h - 36 * s) / 2, 36 * s, 36 * s}, key, framed = false) && !busy {
			request_content_removal(inst.id, e)
		}
		y += row_h + 8 * s
	}
	if count == 0 {
		muted(concat({"No ", nouns[kind], " yet. Add some from Modrinth or CurseForge with Add content."}), r.x + 4 * s, y + 8 * s)
	}
	scroll_end(g, t, "content", list, y - offset - list.y)
}
