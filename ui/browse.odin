package ferro_ui

// Browse Modrinth or CurseForge: mods, resource packs and shaders install into the chosen instance; modpacks become
// new instances. Results are a grid of cards.

import "core:fmt"
import "core:strings"

BROWSE_KINDS := [?]string{"Mods", "Resource packs", "Shaders", "Modpacks"}
BROWSE_KIND_IDS := [?]string{"mod", "resourcepack", "shader", "modpack"}
BROWSE_SOURCES := [?]string{"Modrinth", "CurseForge"}
BROWSE_SOURCE_IDS := [?]string{"modrinth", "curseforge"}

browse_search_key :: proc(instance, kind: string) -> string {
	return concat({BROWSE_SOURCE_IDS[app.browse_source], "|", instance, "|", kind})
}

// The search field's placeholder doubles as its automation id (`field:Search CurseForge`).
browse_search_label :: proc() -> string {
	return concat({"Search ", BROWSE_SOURCES[app.browse_source]})
}

installed :: proc(project_id: string) -> bool {
	for e in app.content {
		if e.project_id == project_id {return true}
	}
	return false
}

page_browse :: proc(r: Rect) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	c := &t.colors
	y := r.y + back_link(r.x, r.y)
	modpacks := app.browse_kind == 3
	page_title(concat({"Browse ", strings.to_lower(BROWSE_KINDS[app.browse_kind], context.temp_allocator)}), {r.x, y, r.w, 0})
	y += fonts.title.height + 22 * s

	// Target instance (not for modpacks, which make their own), source, and search.
	target, has_target := instance_by_id(app.browse_target)
	if !has_target && len(app.instances) > 0 && !modpacks {
		replace(&app.browse_target, app.instances[app.selected if app.selected < len(app.instances) else 0].id)
		target, has_target = instance_by_id(app.browse_target)
	}
	x := r.x
	if !modpacks && has_target {
		picker := Rect{x, y, min(320 * s, r.w * 0.4), 40 * s}
		clicked, hovered, _ := interact(id("browse:target"), picker)
		draw_slot(g, .Input_Focus if app.menu == .Target else (.Button_Hover if hovered else .Input), picker)
		label := concat({target.name, "  ·  ", instance_detail(target)})
		draw_text(g, &fonts.body, fit_text(&fonts.body, label, picker.w - 48 * s), picker.x + 14 * s, picker.y + (picker.h - fonts.body.height) / 2, c.text)
		glyph(g, .Chevron_Down, picker.x + picker.w - 20 * s, picker.y + picker.h / 2, c.text_muted, small = true)
		if clicked {
			app.menu = .Target
			app.menu_anchor = picker
		}
		x += picker.w + 10 * s
	}
	source := Rect{x, y, 240 * s, 40 * s}
	app.browse_source = segmented(g, fonts, t, BROWSE_SOURCES[:], app.browse_source, source, "browse-source")
	search_w := min(320 * s, r.x + r.w - source.x - source.w - 16 * s)
	submitted := text_field(g, fonts, t, &app.search_field, browse_search_label(), {r.x + r.w - search_w, y, search_w, 40 * s})
	y += 56 * s

	previous := app.browse_kind
	app.browse_kind = tabs(g, fonts, t, BROWSE_KINDS[:], app.browse_kind, r.x + 2 * s, y)
	y += fonts.body.height + 18 * s
	fill(g, {r.x, y, r.w, s}, c.border)
	y += 14 * s

	if BROWSE_SOURCE_IDS[app.browse_source] == "curseforge" && !app.curseforge {
		// Builds without a CurseForge API key: explain instead of erroring. Modrinth keeps working.
		muted("CurseForge isn't available in this build.", r.x + 2 * s, y + 8 * s)
		muted("It needs a CurseForge API key: official builds include one, or set curseforge_api_key in config.toml.", r.x + 2 * s, y + 16 * s + fonts.body.height)
		if button(g, fonts, t, "Browse Modrinth", {r.x, y + 30 * s + 2 * fonts.body.height, 170 * s, 40 * s}, .Primary) {app.browse_source = 0}
		return
	}
	if !modpacks && !has_target {
		muted("Mods, resource packs and shaders go into an instance. Create one first.", r.x, y + 8 * s)
		if button(g, fonts, t, "New instance", {r.x, y + 40 * s, 160 * s, 40 * s}, .Primary, icon = Icon.Add) {open_new_instance()}
		return
	}
	instance := "" if modpacks else target.id
	kind := BROWSE_KIND_IDS[app.browse_kind]
	if !modpacks && app.content_for != instance {request_content(instance)}
	if submitted || previous != app.browse_kind || app.search_key != browse_search_key(instance, kind) {
		search(instance, kind, 0)
	}

	if app.hits_total > 0 {
		muted(fmt.tprintf("%s results", format_count(u64(app.hits_total))), r.x + 2 * s, y)
	}
	y += fonts.body.height + 10 * s

	grid := Rect{r.x, y, r.w, r.y + r.h - y}
	gap := 14 * s
	cols := max(1, int((grid.w + gap) / (270 * s + gap)))
	card_w := (grid.w - 10 * s - gap * f32(cols - 1)) / f32(cols)
	card_h := 168 * s
	offset := scroll_begin(g, "results", grid)
	busy := app.op.request != 0
	for h, i in app.hits {
		col, row := i % cols, i / cols
		card := Rect{grid.x + f32(col) * (card_w + gap), grid.y + offset + f32(row) * (card_h + gap), card_w, card_h}
		_, hovered, _ := interact(id(concat({"hit:", h.project_id})), card, focusable = false)
		draw_slot(g, .Card_Hover if hovered else .Card, card)
		icon := f32(app.icons.cell)
		draw_icon(g, h.icon_url, card.x + 14 * s, card.y + 14 * s)
		tx := card.x + icon + 26 * s
		tw := card.w - (tx - card.x) - 14 * s
		draw_text(g, &fonts.strong, fit_text(&fonts.strong, h.title, tw), tx, card.y + 16 * s, c.text)
		muted(fit_text(&fonts.body, concat({"by ", h.author, "  ·  ", format_count(h.downloads)}), tw), tx, card.y + 20 * s + fonts.strong.height)
		ly := card.y + 26 * s + icon
		for line in wrap_text(&fonts.body, h.description, card.w - 28 * s, 2) {
			muted(line, card.x + 14 * s, ly)
			ly += fonts.body.height + 2 * s
		}
		action := Rect{card.x + 14 * s, card.y + card.h - 14 * s - 34 * s, 110 * s, 34 * s}
		switch {
		case busy && app.op_project == h.project_id:
			muted("Installing...", action.x, action.y + (action.h - fonts.body.height) / 2)
		case !modpacks && installed(h.project_id):
			glyph(g, .Check, action.x + 10 * s, action.y + action.h / 2, c.success)
			muted("Installed", action.x + 26 * s, action.y + (action.h - fonts.body.height) / 2)
		case:
			if button(g, fonts, t, "Install", action, .Primary, h.project_id, Icon.Add) && !busy {
				if modpacks {
					op_start(send(struct {op, project_id: string} {"install_modpack", h.project_id}), "Installing modpack", h.project_id)
				} else {
					op_start(send(struct {op, instance, project_id: string} {"install_content", instance, h.project_id}), "Installing", h.project_id)
				}
			}
		}
		if button(g, fonts, t, "Versions", {action.x + action.w + 8 * s, action.y, 100 * s, 34 * s}, .Ghost, h.project_id) {
			open_dialog(.Versions, h.title, instance, h.project_id)
		}
	}
	rows := (len(app.hits) + cols - 1) / cols
	end := grid.y + offset + f32(rows) * (card_h + gap)
	if len(app.hits) == 0 {
		muted("Searching..." if app.search_loading else "No results.", grid.x + 2 * s, end + 8 * s)
	}
	if len(app.hits) > 0 && len(app.hits) < app.hits_total {
		if button(g, fonts, t, "Load more", {grid.x + (grid.w - 160 * s) / 2, end + 4 * s, 160 * s, 40 * s}) && !app.search_loading {
			search(instance, kind, len(app.hits))
		}
		end += 56 * s
	}
	scroll_end(g, t, "results", grid, end - offset - grid.y)
}
