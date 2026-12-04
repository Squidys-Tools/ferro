package ferro_ui

// The Screenshots and Worlds tabs of an instance. Thumbnails come from the core already cropped to fill, and
// live in their own GPU atlas (THUMB_W x THUMB_H cells) keyed by instance, kind and name. Deleting goes to the
// Recycle Bin, after a confirmation.

import "core:encoding/base64"
import "core:encoding/json"
import "core:fmt"
import "core:path/filepath"
import "core:strings"

World_Info :: struct {
	name:         string,
	size:         u64,
	last_played:  i64,
	has_icon:     bool,
	backup_count: int,
	backup_size:  u64,
}

Backup_Info :: struct {
	world:   string,
	name:    string,
	size:    u64,
	created: i64,
}

Shot_Info :: struct {
	name:  string,
	size:  u64,
	taken: i64,
}

Saves_View :: struct {
	instance:  string,
	request:   u64,
	loaded:    bool,
	worlds:    [dynamic]World_Info,
	backups:   [dynamic]Backup_Info,
	shots:     [dynamic]Shot_Info,
	store:     Store,
	backing:   string, // world being backed up
	backup:    u64,
	expanded:  string, // world whose backups are shown
	restoring: string, // backup being restored
	restore:   u64,
}

Thumbs :: struct {
	slots:   map[string]int, // key -> atlas cell, -1 if it couldn't be read
	pending: map[string]bool,
	queue:   [2][dynamic]string, // names to request, per kind (0 screenshot, 1 world), for `queued_for`
	queued_for: string,
	next:    int,
	store:   Store,
}

THUMB_KINDS := [2]string{"screenshot", "world"}
// Pixel sizes asked of the core: screenshots fill a whole cell, world icons a square in one.
THUMB_SIZES := [2][2]int{{THUMB_W, THUMB_H}, {THUMB_H, THUMB_H}}

thumb_key :: proc(kind: int, instance, name: string) -> string {
	return concat({THUMB_KINDS[kind], "|", instance, "|", name})
}

thumbs_reset :: proc() {
	clear(&app.thumbs.slots)
	clear(&app.thumbs.pending)
	for &q in app.thumbs.queue {clear(&q)}
	store_reset(&app.thumbs.store)
	app.thumbs.next = 0
}

// Draws a thumbnail into `r` (or a placeholder while it loads), requesting it the first time.
draw_thumb :: proc(g: ^Gfx, kind: int, instance, name: string, r: Rect, radius: f32) -> bool {
	t := &app.thumbs
	key := thumb_key(kind, instance, name)
	if slot, known := t.slots[key]; known && slot >= 0 {
		per_row := THUMB_ATLAS / THUMB_W
		w, h := f32(THUMB_SIZES[kind][0]), f32(THUMB_SIZES[kind][1])
		u0 := f32((slot % per_row) * THUMB_W) / THUMB_ATLAS
		v0 := f32((slot / per_row) * THUMB_H) / THUMB_ATLAS
		uv := [4]f32{u0, v0, u0 + w / THUMB_ATLAS, v0 + h / THUMB_ATLAS}
		push_quad(g, Quad{rect = {r.x, r.y, r.w, r.h}, uv = uv, color = {1, 1, 1, 1}, params = {radius, 0, 9, 0}})
		return true
	}
	fill(g, r, app.theme.colors.surface_hover, radius)
	if key not_in t.pending && key not_in t.slots {
		if t.queued_for != instance {
			for &q in t.queue {clear(&q)}
			replace(&t.queued_for, instance)
		}
		a := store_allocator(&t.store)
		t.pending[strings.clone(key, a)] = true
		append(&t.queue[kind], strings.clone(name, a))
	}
	return false
}

thumbs_flush :: proc() {
	t := &app.thumbs
	for &q, kind in t.queue {
		if len(q) == 0 {continue}
		send(struct {
			op, instance, kind: string,
			names:              []string,
			width, height:      int,
		} {"get_thumbnails", t.queued_for, THUMB_KINDS[kind], q[:], THUMB_SIZES[kind][0], THUMB_SIZES[kind][1]})
		clear(&q)
	}
}

on_thumbnail :: proc(e: json.Object) {
	t := &app.thumbs
	kind := 1 if jstr(e, "kind") == "world" else 0
	key := thumb_key(kind, jstr(e, "instance"), jstr(e, "name"))
	if key not_in t.pending {
		return // requested before a reset
	}
	delete_key(&t.pending, key)
	stored := strings.clone(key, store_allocator(&t.store))
	w, h := int(jnum(e, "width")), int(jnum(e, "height"))
	pixels, err := base64.decode(jstr(e, "rgba"), allocator = context.temp_allocator)
	if err != nil || len(pixels) != w * h * 4 || w > THUMB_W || h > THUMB_H {
		t.slots[stored] = -1
		return
	}
	capacity := (THUMB_ATLAS / THUMB_W) * (THUMB_ATLAS / THUMB_H)
	if t.next >= capacity {
		thumbs_reset()
		return
	}
	gfx_thumb_upload(&app.gfx, t.next, w, h, pixels)
	t.slots[stored] = t.next
	t.next += 1
}

saves_request :: proc(instance: string) {
	replace(&app.saves.instance, instance)
	replace(&app.saves.expanded, "")
	app.saves.loaded = false
	app.saves.request = send(struct {op, instance: string} {"list_saves", instance})
}

on_saves :: proc(e: json.Object, request: u64) {
	v := &app.saves
	if jstr(e, "instance") != v.instance {
		return
	}
	a := store_reset(&v.store)
	clear(&v.worlds)
	clear(&v.backups)
	clear(&v.shots)
	for x in jarr(e, "worlds") {
		o := x.(json.Object) or_continue
		world := strings.clone(jstr(o, "name"), a)
		append(&v.worlds, World_Info{world, u64(jnum(o, "size")), i64(jnum(o, "last_played")), jbool(o, "has_icon"), int(jnum(o, "backup_count")), u64(jnum(o, "backup_size"))})
		for y in jarr(o, "backups") {
			b := y.(json.Object) or_continue
			append(&v.backups, Backup_Info{world, strings.clone(jstr(b, "name"), a), u64(jnum(b, "size")), i64(jnum(b, "created"))})
		}
	}
	for x in jarr(e, "screenshots") {
		o := x.(json.Object) or_continue
		append(&v.shots, Shot_Info{strings.clone(jstr(o, "name"), a), u64(jnum(o, "size")), i64(jnum(o, "taken"))})
	}
	v.loaded = true
	if request == v.request {v.request = 0}
}

on_world_backed_up :: proc(e: json.Object, request: u64) {
	if request == app.saves.backup {
		app.saves.backup = 0
		replace(&app.saves.backing, "")
		app.saves.request = send(struct {op, instance: string} {"list_saves", app.saves.instance})
	}
	set_status(concat({"Backed up ", jstr(e, "world"), " to the backups folder"}))
}

on_world_restored :: proc(e: json.Object, request: u64) {
	if request == app.saves.restore {
		app.saves.restore = 0
		replace(&app.saves.restoring, "")
	}
	if jstr(e, "mode") == "replace" {
		set_status(concat({"Replaced ", jstr(e, "world"), " with its backup"}))
	} else {
		set_status(concat({"Restored backup as ", jstr(e, "name")}))
	}
}

saves_header :: proc(r: Rect, text: string) {
	muted(text, r.x + 2 * ui.scale, r.y + (40 * ui.scale - app.fonts.body.height) / 2)
}

Shot_Action :: enum {
	None,
	Copy,
	Delete,
	Open,
}

shot_action :: proc(copy_clicked, delete_clicked, card_clicked: bool) -> Shot_Action {
	if copy_clicked {return .Copy}
	if delete_clicked {return .Delete}
	if card_clicked {return .Open}
	return .None
}

tab_screenshots :: proc(r: Rect, inst: Instance) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	v := &app.saves
	if v.instance != inst.id {saves_request(inst.id)}
	dir := filepath.join({inst.dir, "minecraft", "screenshots"}, context.temp_allocator) or_else inst.dir

	total: u64 = 0
	for shot in v.shots {total += shot.size}
	saves_header(r, fmt.tprintf("%d screenshots  ·  %s", len(v.shots), format_bytes(total)) if len(v.shots) > 0 else "")
	if button(g, fonts, t, "Open folder", {r.x + r.w - 150 * s, r.y, 150 * s, 40 * s}, icon = Icon.Folder) {open_path(dir)}
	if icon_button(.Refresh, {r.x + r.w - 198 * s, r.y, 40 * s, 40 * s}, "shots-refresh") {saves_request(inst.id)}

	grid := Rect{r.x, r.y + 56 * s, r.w, r.h - 56 * s}
	if len(v.shots) == 0 {
		muted("Loading..." if !v.loaded else "No screenshots yet. Press F2 in game to take one.", grid.x + 2 * s, grid.y + 8 * s)
		return
	}
	gap := 14 * s
	cols := max(1, int((grid.w + gap) / (230 * s + gap)))
	card_w := (grid.w - 10 * s - gap * f32(cols - 1)) / f32(cols)
	thumb_h := card_w * 9 / 16
	card_h := thumb_h + fonts.body.height + 24 * s
	offset := scroll_begin(g, "screenshots", grid)
	for shot, i in v.shots {
		card := Rect{grid.x + f32(i % cols) * (card_w + gap), grid.y + offset + f32(i / cols) * (card_h + gap), card_w, card_h}
		visible := card.y <= grid.y + grid.h && card.y + card.h >= grid.y
		card_wid := id(concat({"shot:", shot.name}))
		clicked, hovered, _ := interact(card_wid, card)
		radius := style(.Card).radius * s
		image := Rect{card.x + 6 * s, card.y + 6 * s, card.w - 12 * s, thumb_h - 6 * s}
		if visible {
			draw_slot(g, .Card_Hover if hovered else .Card, card)
			draw_thumb(g, 0, inst.id, shot.name, image, max(radius - 4 * s, 0))
			muted(fit_text(&fonts.body, concat({format_last_played(shot.taken), "  ·  ", format_bytes(shot.size)}), card.w - 24 * s), card.x + 12 * s, image.y + image.h + 9 * s)
		}
		path := filepath.join({dir, shot.name}, context.temp_allocator) or_else dir
		copy_key := concat({"shot-copy:", shot.name})
		delete_key := concat({"shot-del:", shot.name})
		copy_wid := id(concat({"icon:", copy_key}))
		delete_wid := id(concat({"icon:", delete_key}))
		show_actions := hovered || ui.focus == card_wid || ui.focus == copy_wid || ui.focus == delete_wid
		copy_rect := Rect{image.x + image.w - 80 * s, image.y + 8 * s, 32 * s, 32 * s}
		delete_rect := Rect{image.x + image.w - 40 * s, image.y + 8 * s, 32 * s, 32 * s}
		copy_clicked := icon_button(.Copy, copy_rect, copy_key, draw = visible && show_actions)
		delete_clicked := icon_button(.Delete, delete_rect, delete_key, draw = visible && show_actions)
		switch shot_action(copy_clicked, delete_clicked, clicked) {
		case .Copy:
			if copy_image_to_clipboard(path) {
				set_status("Copied image")
			} else {
				replace(&app.error, "Couldn't copy the image to the clipboard")
			}
		case .Delete:
			open_dialog(.Delete_Save, shot.name, inst.id, "screenshot")
		case .Open:
			open_path(path)
		case .None:
		}
	}
	rows := (len(v.shots) + cols - 1) / cols
	scroll_end(g, t, "screenshots", grid, f32(rows) * (card_h + gap))
}

backup_label :: proc(world, name: string) -> string {
	if strings.has_prefix(name, world) && len(name) > len(world) + 5 {
		return name[len(world) + 1:len(name) - 4]
	}
	return name
}

tab_worlds :: proc(r: Rect, inst: Instance) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	c := &t.colors
	v := &app.saves
	if v.instance != inst.id {saves_request(inst.id)}
	saves_dir := filepath.join({inst.dir, "minecraft", "saves"}, context.temp_allocator) or_else inst.dir
	backups := filepath.join({inst.dir, "minecraft", "backups"}, context.temp_allocator) or_else inst.dir

	total: u64 = 0
	for w in v.worlds {total += w.size}
	saves_header(r, fmt.tprintf("%d worlds  ·  %s", len(v.worlds), format_bytes(total)) if len(v.worlds) > 0 else "")
	if button(g, fonts, t, "Saves folder", {r.x + r.w - 150 * s, r.y, 150 * s, 40 * s}, icon = Icon.Folder) {open_path(saves_dir)}
	if button(g, fonts, t, "Backups", {r.x + r.w - 282 * s, r.y, 124 * s, 40 * s}, icon = Icon.Storage) {open_path(backups)}
	if icon_button(.Refresh, {r.x + r.w - 330 * s, r.y, 40 * s, 40 * s}, "worlds-refresh") {saves_request(inst.id)}

	list := Rect{r.x, r.y + 56 * s, r.w, r.h - 56 * s}
	if len(v.worlds) == 0 {
		muted("Loading..." if !v.loaded else "No worlds yet. Create one in game and it shows up here.", list.x + 2 * s, list.y + 8 * s)
		return
	}
	row_h := 80 * s
	backup_h := 46 * s
	offset := scroll_begin(g, "worlds", list)
	y := list.y + offset
	for w in v.worlds {
		row := Rect{list.x, y, list.w - 12 * s, row_h}
		expanded := v.expanded == w.name && w.backup_count > 0
		extra: f32 = 0
		if expanded {extra = f32(w.backup_count) * (backup_h + 4 * s) + 4 * s}
		y += row_h + extra + 8 * s
		visible := row.y <= list.y + list.h && row.y + row.h >= list.y
		clicked, hovered, _ := interact(id(concat({"world:", w.name})), row)
		if clicked && w.backup_count > 0 {
			replace(&v.expanded, "" if expanded else w.name)
			expanded = !expanded
		}
		if visible {
			draw_slot(g, .Card_Hover if hovered else .Card, row)
			icon := Rect{row.x + 12 * s, row.y + 12 * s, row_h - 24 * s, row_h - 24 * s}
			if w.has_icon {
				draw_thumb(g, 1, inst.id, w.name, icon, 6 * s)
			} else {
				fill(g, icon, c.surface_hover, 6 * s)
				glyph(g, .Grid, icon.x + icon.w / 2, icon.y + icon.h / 2, c.text_muted)
			}
			tx := icon.x + icon.w + 16 * s
			tw := row.w - (tx - row.x) - 300 * s
			draw_text(g, &fonts.strong, fit_text(&fonts.strong, w.name, tw), tx, row.y + row_h / 2 - fonts.strong.height - 1 * s, c.text)
			backup_word := "backup" if w.backup_count == 1 else "backups"
			detail := concat({
				"Played ", strings.to_lower(format_last_played(w.last_played), context.temp_allocator), "  ·  ", format_bytes(w.size),
				fmt.tprintf("  ·  %d %s (%s)", w.backup_count, backup_word, format_bytes(w.backup_size)),
			})
			muted(fit_text(&fonts.body, detail, tw), tx, row.y + row_h / 2 + 3 * s)
			if w.backup_count > 0 {
				glyph(g, .Chevron_Down if expanded else .Chevron_Right, row.x + row.w - 322 * s, row.y + row_h / 2, c.text_muted, small = true)
			}
		}

		by := row.y + (row_h - 38 * s) / 2
		bx := row.x + row.w - 14 * s - 38 * s
		if icon_button(.Delete, {bx, by, 38 * s, 38 * s}, concat({"world-del:", w.name}), framed = false, draw = visible) {
			open_dialog(.Delete_Save, w.name, inst.id, "world")
		}
		bx -= 46 * s
		if icon_button(.Folder, {bx, by, 38 * s, 38 * s}, concat({"world-dir:", w.name}), framed = false, draw = visible) {
			open_path(filepath.join({saves_dir, w.name}, context.temp_allocator) or_else saves_dir)
		}
		bx -= 128 * s
		if v.backing == w.name {
			if visible {muted("Backing up...", bx + 12 * s, by + (38 * s - fonts.body.height) / 2)}
		} else if button(g, fonts, t, "Back up", {bx, by, 120 * s, 38 * s}, .Secondary, w.name, icon = Icon.Copy, draw = visible) && v.backup == 0 {
			replace(&v.backing, w.name)
			v.backup = send(struct {op, instance, world: string} {"backup_world", inst.id, w.name})
		}
		if expanded {
			index := 0
			for b in v.backups {
				if b.world != w.name {continue}
				brow := Rect{row.x + 68 * s, row.y + row_h + 4 * s + f32(index) * (backup_h + 4 * s), row.w - 80 * s, backup_h}
				index += 1
				bvisible := brow.y <= list.y + list.h && brow.y + brow.h >= list.y
				bhovered := contains(brow, ui.mouse) && contains(ui.clip, ui.mouse)
				if bvisible {
					draw_slot(g, .Card_Hover if bhovered else .Panel, brow)
					glyph(g, .Storage, brow.x + 22 * s, brow.y + brow.h / 2, c.text_muted)
					label := concat({backup_label(w.name, b.name), "  ·  ", format_bytes(b.size)})
					draw_text(g, &fonts.body, fit_text(&fonts.body, label, brow.w - 300 * s), brow.x + 42 * s, brow.y + (brow.h - fonts.body.height) / 2, c.text)
				}
				by := brow.y + (brow.h - 32 * s) / 2
				bx := brow.x + brow.w - 10 * s - 32 * s
				if icon_button(.Delete, {bx, by, 32 * s, 32 * s}, concat({"backup-del:", b.name}), framed = false, draw = bvisible) {
					open_dialog(.Delete_Backup, b.name, inst.id, w.name)
				}
				bx -= 116 * s
				if v.restoring == b.name {
					if bvisible {muted("Restoring...", bx + 8 * s, brow.y + (brow.h - fonts.body.height) / 2)}
				} else if button(g, fonts, t, "Restore", {bx, by, 108 * s, 32 * s}, .Secondary, b.name, icon = Icon.Restore, draw = bvisible) && v.restore == 0 {
					open_dialog(.Restore_Backup, b.name, inst.id, w.name)
				}
			}
		}
	}
	scroll_end(g, t, "worlds", list, y - offset - list.y)
}
