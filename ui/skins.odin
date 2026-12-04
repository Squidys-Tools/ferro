package ferro_ui

// Settings > Account > Skins: the local Minecraft skin library. The core owns the files and index; this file
// owns the small preview atlas (front and back side by side), library rows, import, rename and deletion.

import "core:encoding/base64"
import "core:encoding/json"
import "core:path/filepath"
import "core:strings"

Skin_Info :: struct {
	id, name, model: string,
	legacy:          bool,
	imported_at:     i64,
}

Skin_Selection :: struct {
	account, skin: string,
}

Skins_View :: struct {
	request:    u64,
	loaded:     bool,
	entries:    [dynamic]Skin_Info,
	selections: [dynamic]Skin_Selection,
	store:      Store,
}

Skin_Art_Item :: struct {
	cell:          int, // atlas cell, -1 if it couldn't be rendered
	width, height: int,
}

Skin_Art :: struct {
	slots:   map[string]Skin_Art_Item, // skin id -> preview
	pending: map[string]bool,
	queue:   [dynamic]string,
	next:    int,
	store:   Store,
}

skins_request :: proc() {
	if app.skins.request != 0 {return}
	app.skins.request = send(struct {op: string} {"list_skins"})
}

on_skins :: proc(e: json.Object, request: u64) {
	v := &app.skins
	a := store_reset(&v.store)
	clear(&v.entries)
	clear(&v.selections)
	for x in jarr(e, "skins") {
		o := x.(json.Object) or_continue
		append(&v.entries, Skin_Info {
			id = strings.clone(jstr(o, "id"), a),
			name = strings.clone(jstr(o, "name"), a),
			model = strings.clone(jstr(o, "model"), a),
			legacy = jbool(o, "legacy"),
			imported_at = i64(jnum(o, "imported_at")),
		})
	}
	if selected, ok := e["selected"].(json.Object); ok {
		for account, value in selected {
			skin := value.(json.String) or_continue
			append(&v.selections, Skin_Selection{strings.clone(account, a), strings.clone(skin, a)})
		}
	}
	v.loaded = true
	if request == v.request {v.request = 0}
	skin_art_reset()
	if message := jstr(e, "message"); message != "" {queue_status(message)}
}

skin_art_reset :: proc() {
	clear(&app.skin_art.slots)
	clear(&app.skin_art.pending)
	clear(&app.skin_art.queue)
	store_reset(&app.skin_art.store)
	app.skin_art.next = 0
}


skin_account :: proc() -> (Account, bool) {
	for a in app.accounts {
		if a.uuid == app.skin_account {return a, true}
	}
	a, ok := default_account()
	if ok {replace(&app.skin_account, a.uuid)}
	return a, ok
}

cycle_skin_account :: proc() {
	if len(app.accounts) == 0 {return}
	index := 0
	for a, i in app.accounts {
		if a.uuid == app.skin_account {index = i}
	}
	next := app.accounts[(index + 1) % len(app.accounts)]
	replace(&app.skin_account, next.uuid)
}

skin_selected_for :: proc(account: string) -> string {
	for selection in app.skins.selections {
		if selection.account == account {return selection.skin}
	}
	return ""
}

// Draws the crisp front+back render in the themable `skin` slot, requesting it the first time it's seen.
draw_skin_preview :: proc(g: ^Gfx, skin: string, r: Rect) {
	draw_slot(g, .Skin, r)
	art := &app.skin_art
	if item, known := art.slots[skin]; known && item.cell >= 0 {
		per_row := SKIN_ATLAS / SKIN_CELL
		u0 := f32((item.cell % per_row) * SKIN_CELL) / SKIN_ATLAS
		v0 := f32((item.cell / per_row) * SKIN_CELL) / SKIN_ATLAS
		u1 := u0 + f32(item.width) / SKIN_ATLAS
		v1 := v0 + f32(item.height) / SKIN_ATLAS
		push_quad(g, Quad{rect = {r.x, r.y, r.w, r.h}, uv = {u0, v0, u1, v1}, color = {1, 1, 1, 1}, params = {0, 0, 10, 0}})
		return
	}
	if skin != "" && skin not_in art.pending && skin not_in art.slots {
		key := strings.clone(skin, store_allocator(&art.store))
		art.pending[key] = true
		append(&art.queue, key)
	}
}

skin_art_flush :: proc() {
	art := &app.skin_art
	if len(art.queue) == 0 {return}
	send(struct {
		op:  string,
		ids: []string,
	} {"get_skin_previews", art.queue[:]})
	clear(&art.queue)
}

on_skin_preview :: proc(e: json.Object) {
	art := &app.skin_art
	skin := jstr(e, "skin")
	if skin not_in art.pending {return}
	delete_key(&art.pending, skin)
	key := strings.clone(skin, store_allocator(&art.store))
	w, h := int(jnum(e, "width")), int(jnum(e, "height"))
	pixels, err := base64.decode(jstr(e, "rgba"), allocator = context.temp_allocator)
	if err != nil || len(pixels) != w * h * 4 || w > SKIN_CELL || h > SKIN_CELL {
		art.slots[key] = {cell = -1}
		return
	}
	capacity := (SKIN_ATLAS / SKIN_CELL) * (SKIN_ATLAS / SKIN_CELL)
	if art.next >= capacity {
		skin_art_reset()
		return
	}
	gfx_skin_upload(&app.gfx, art.next, w, h, pixels)
	art.slots[key] = {cell = art.next, width = w, height = h}
	art.next += 1
}

import_skin_file :: proc(path: string) {
	send(struct {op, path: string} {"import_skin", path})
}

import_skin_dialog :: proc() {
	if path, ok := file_dialog(save = false, filter = "Minecraft skin (*.png)\x00*.png\x00", ext = "png"); ok {
		import_skin_file(path)
	}
}

open_rename_skin :: proc(skin: Skin_Info) {
	open_dialog(.Rename_Skin, skin.name, "", skin.id)
	field_set(&app.skin_name, skin.name)
}

settings_skins :: proc(body: Rect, ry: f32, w: f32) -> f32 {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	c := &t.colors
	y := ry
	if !app.skins.loaded && app.skins.request == 0 {skins_request()}
	account, signed_in := skin_account()

	if signed_in && account.kind == "microsoft" {
		row_h := 64 * s
		setting_row({body.x, y, w, row_h}, "Applying skins to your Microsoft account is coming soon", "Your library is local for now; uploading through the Minecraft services API is not implemented yet.", 0, Icon.Info)
		y += row_h + 10 * s
	}

	row_h := 72 * s
	if signed_in && len(app.accounts) > 1 {
		ctl := setting_row({body.x, y, w, row_h}, "Account", "Each account keeps its own selected skin.", 250 * s, Icon.People)
		if button(g, fonts, t, fit_text(&fonts.body, account.name, 178 * s), ctl, key = "skin-account", icon = Icon.Chevron_Down) {cycle_skin_account()}
		y += row_h + 10 * s
	}

	ctl := setting_row({body.x, y, w, row_h}, "Skin library", "Import a 64x64 PNG. Legacy 64x32 skins are upgraded automatically.", 286 * s, Icon.Person)
	if button(g, fonts, t, "Import skin", {ctl.x, ctl.y, 136 * s, ctl.h}, .Primary, icon = Icon.Upload) {import_skin_dialog()}
	if button(g, fonts, t, "Open folder", {ctl.x + 146 * s, ctl.y, 132 * s, ctl.h}, icon = Icon.Folder) {
		open_path(filepath.join({app.root_dir, "skins"}, context.temp_allocator) or_else app.root_dir)
	}
	y += row_h + 12 * s

	if len(app.skins.entries) == 0 {
		empty := Rect{body.x, y, w, 150 * s}
		draw_slot(g, .Panel, empty)
		text := "Loading skins..." if !app.skins.loaded else "No skins yet. Import a Minecraft PNG or drop it onto this page."
		muted(text, empty.x + 20 * s, empty.y + 24 * s)
		if app.skins.loaded && button(g, fonts, t, "Import skin", {empty.x + 20 * s, empty.y + 78 * s, 140 * s, 40 * s}, .Primary, "import-skin-empty", Icon.Upload) {import_skin_dialog()}
		return y + empty.h + 10 * s
	}

	selected_id := skin_selected_for(account.uuid) if signed_in else ""
	row_h = 116 * s
	for skin in app.skins.entries {
		row := Rect{body.x, y, w, row_h}
		_, hovered, _ := interact(id(concat({"skin-row:", skin.id})), row)
		selected := skin.id == selected_id
		draw_slot(g, .Card_Selected if selected else (.Card_Hover if hovered else .Card), row)
		preview := Rect{row.x + 10 * s, row.y + 10 * s, 96 * s, 96 * s}
		draw_skin_preview(g, skin.id, preview)

		tx := preview.x + preview.w + 16 * s
		right_w := 204 * s
		tw := row.w - (tx - row.x) - right_w - 20 * s
		draw_text(g, &fonts.strong, fit_text(&fonts.strong, skin.name, tw), tx, row.y + 18 * s, c.text)
		details := "Slim arms" if skin.model == "slim" else "Classic arms"
		if skin.legacy {details = concat({details, "  ·  converted from 64x32"})}
		muted(fit_text(&fonts.body, details, tw), tx, row.y + 21 * s + fonts.strong.height)
		if selected {
			badge := Rect{tx, row.y + row_h - 34 * s, 104 * s, 24 * s}
			draw_slot(g, .Segmented_Item_Selected, badge)
			glyph(g, .Check, badge.x + 12 * s, badge.y + badge.h / 2, slot_text(.Segmented_Item_Selected), small = true)
			draw_text(g, &fonts.body, "Selected", badge.x + 26 * s, badge.y + (badge.h - fonts.body.height) / 2, slot_text(.Segmented_Item_Selected))
		}

		cx := row.x + row.w - 16 * s - right_w
		models := [?]string{"Classic", "Slim"}
		model_index := 1 if skin.model == "slim" else 0
		chosen := segmented(g, fonts, t, models[:], model_index, {cx, row.y + 14 * s, right_w, 34 * s}, skin.id)
		if chosen != model_index {
			send(struct {op, skin, model: string} {"set_skin_model", skin.id, "slim" if chosen == 1 else "classic"})
		}
		by := row.y + row_h - 44 * s
		if !selected && signed_in {
			if button(g, fonts, t, "Use", {cx, by, 78 * s, 34 * s}, .Primary, skin.id, Icon.Check) {
				send(struct {op, account, skin: string} {"select_skin", account.uuid, skin.id})
			}
		}
		bx := cx + right_w - 80 * s
		if icon_button(.Edit, {bx - 44 * s, by, 36 * s, 34 * s}, concat({"skin-edit:", skin.id}), framed = false) {
			open_rename_skin(skin)
		}
		if icon_button(.Delete, {bx, by, 36 * s, 34 * s}, concat({"skin-delete:", skin.id}), framed = false) {
			open_dialog(.Delete_Skin, skin.name, "", skin.id)
		}
		y += row_h + 10 * s
	}
	return y
}

dialog_rename_skin :: proc(inner: Rect) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	page_title("Rename skin", inner)
	y := inner.y + fonts.title.height + 28 * s
	muted("Name", inner.x, y)
	submitted := text_field(g, fonts, t, &app.skin_name, "Skin name", {inner.x, y + 24 * s, inner.w, 42 * s})
	name := strings.trim_space(strings.to_string(app.skin_name.text))
	by := inner.y + inner.h - 42 * s
	if (button(g, fonts, t, "Save", {inner.x + inner.w - 120 * s, by, 120 * s, 42 * s}, .Primary) || submitted) && len(name) > 0 {
		send(struct {op, skin, name: string} {"rename_skin", app.dialog.project_id, name})
		close_dialog()
	}
	if button(g, fonts, t, "Cancel", {inner.x + inner.w - 232 * s, by, 100 * s, 42 * s}, .Ghost) {
		close_dialog()
	}
}

dialog_delete_skin :: proc(inner: Rect) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	page_title(fit_text(&fonts.title, concat({"Delete ", app.dialog.title, "?"}), inner.w), inner)
	y := inner.y + fonts.title.height + 28 * s
	muted("The PNG is removed from the local skin library. This can't be undone.", inner.x, y)
	by := inner.y + inner.h - 42 * s
	if button(g, fonts, t, "Delete", {inner.x + inner.w - 120 * s, by, 120 * s, 42 * s}, .Primary) {
		send(struct {op, skin: string} {"delete_skin", app.dialog.project_id})
		close_dialog()
	}
	if button(g, fonts, t, "Cancel", {inner.x + inner.w - 232 * s, by, 100 * s, 42 * s}, .Ghost) {
		close_dialog()
	}
}
