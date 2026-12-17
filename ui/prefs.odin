package ferro_ui

// Settings: a section list on the left (Launcher: General, Appearance, Storage; Account: Accounts, Skins) and
// rows of settings on the right.

import "core:strings"

Section :: enum {
	General,
	Appearance,
	Storage,
	Java,
	Accounts,
	Skins,
}

SECTION_NAMES := [Section]string {
	.General    = "General",
	.Appearance = "Appearance",
	.Storage    = "Storage",
	.Java       = "Java",
	.Accounts   = "Accounts",
	.Skins      = "Skins",
}

SECTION_ICONS := [Section]Icon {
	.General    = .Settings,
	.Appearance = .Palette,
	.Storage    = .Storage,
	.Java       = .Java,
	.Accounts   = .People,
	.Skins      = .Person,
}

ON_LAUNCH_LABELS := [?]string{"Keep open", "Hide", "Exit"}
page_settings :: proc(r: Rect) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	c := &t.colors
	list_w := 230 * s
	draw_slot(g, .Sidebar, {r.x - 8 * s, r.y, list_w, r.h})
	if divider := style(.Sidebar).border; divider.a > 0 {fill(g, {r.x + list_w - 8 * s, r.y, s, r.h}, divider)}

	y := r.y + back_link(r.x, r.y)
	group :: proc(label: string, sections: []Section, x: f32, y: ^f32, w: f32) {
		s := ui.scale
		section_label(label, x + 12 * s, y^)
		y^ += app.fonts.strong.height + 8 * s
		for sec in sections {
			r := Rect{x, y^, w, 38 * s}
			clicked, hovered, _ := interact(id(concat({"section:", SECTION_NAMES[sec]})), r)
			slot: Slot = .Nav_Item_Selected if app.section == sec else (.Nav_Item_Hover if hovered else .Nav_Item)
			draw_slot(&app.gfx, slot, r, seed_of(SECTION_NAMES[sec]))
			color := slot_text(slot) if app.section == sec || hovered else app.theme.colors.text_muted
			glyph(&app.gfx, SECTION_ICONS[sec], r.x + 20 * s, r.y + r.h / 2, color)
			draw_text(&app.gfx, &app.fonts.body, SECTION_NAMES[sec], r.x + 42 * s, r.y + (r.h - app.fonts.body.height) / 2, color)
			if clicked {app.section = sec}
			y^ += 40 * s
		}
		y^ += 16 * s
	}
	group("LAUNCHER", {.General, .Appearance, .Storage, .Java}, r.x, &y, list_w - 24 * s)
	group("ACCOUNT", {.Accounts, .Skins}, r.x, &y, list_w - 24 * s)
	info_y := r.y + r.h - 2 * (fonts.body.height + 4 * s)
	muted(concat({"ferro ", app.version if app.version != "" else "unknown"}), r.x + 12 * s, info_y)
	muted(PLATFORM_LABEL, r.x + 12 * s, info_y + fonts.body.height + 4 * s)

	body := Rect{r.x + list_w + 24 * s, r.y, r.w - list_w - 24 * s, r.h}
	page_title(SECTION_NAMES[app.section], body)
	area := Rect{body.x, body.y + fonts.title.height + 24 * s, body.w, 0}
	area.h = body.y + body.h - area.y
	offset := scroll_begin(g, "settings", area)
	ry := area.y + offset
	w := area.w - 12 * s
	row_h := max(72 * s, fonts.strong.height + fonts.body.height + 28 * s)
	next :: proc(y: ^f32, h: f32) {y^ += h + 10 * ui.scale}

	switch app.section {
	case .General:
		section_label("WHILE PLAYING", body.x + 2 * s, ry)
		ry += fonts.strong.height + 10 * s
		hint := [On_Launch]string {
			.Keep_Open = "The launcher stays as it is.",
			.Hide      = "Frees the window and GPU memory while you play; the tray icon brings it back.",
			.Exit      = "Quits the launcher. The game keeps running.",
		}
		ctl := setting_row({body.x, ry, w, row_h}, "When the game starts", hint[app.on_launch], 330 * s, Icon.Play)
		chosen := segmented(g, fonts, t, ON_LAUNCH_LABELS[:], int(app.on_launch), ctl)
		if chosen != int(app.on_launch) {set_on_launch(On_Launch(chosen))}
		next(&ry, row_h)
		ry += 18 * s
		section_label("UPDATES", body.x + 2 * s, ry)
		ry += fonts.strong.height + 10 * s
		ry = update_settings(body, ry, w, row_h)
		ry += 8 * s
		section_label("MOTION", body.x + 2 * s, ry)
		ry += fonts.strong.height + 10 * s
		description := "Pages, tabs and dialogs fade in."
		if !app.motion {description = "Windows animations are off, so these stay instant."}
		else if app.animation_ms == 0 {description = "Pages, tabs and dialogs change instantly."}
		ctl = setting_row({body.x, ry, w, row_h}, concat({"Panel animations  ·  ", "off" if app.animation_ms == 0 else concat({itoa(app.animation_ms), " ms"})}), description, 260 * s, Icon.Sun)
		ms := slider(g, t, "animation", app.animation_ms, 0, 400, 25, ctl)
		if ms != app.animation_ms {set_animation(ms)}
		next(&ry, row_h)
		ry += 18 * s
		section_label("TROUBLESHOOTING", body.x + 2 * s, ry)
		ry += fonts.strong.height + 10 * s
		ctl = setting_row({body.x, ry, w, row_h}, "Report a problem", "Preview redacted logs and system info, save a zip bundle, or open a GitCafe issue.", 180 * s, Icon.Warning)
		if button(g, fonts, t, "Report a problem", ctl, .Secondary) {
			inst, ok := selected_instance()
			open_report_problem(inst.id if ok else "")
		}
		next(&ry, row_h)
		ctl = setting_row({body.x, ry, w, row_h}, "Simulate: Update available", "Pretends a newer version is downloaded. Restart to update then only relaunches ferro; nothing is downloaded or replaced.", 180 * s, Icon.Refresh)
		if button(g, fonts, t, "Simulate update", ctl, .Secondary) {update_simulate()}
		next(&ry, row_h)
		ry += 18 * s
		section_label("ABOUT", body.x + 2 * s, ry)
		ry += fonts.strong.height + 10 * s
		version := app.version if app.version != "" else "unknown"
		ctl = setting_row({body.x, ry, w, row_h}, "About ferro", concat({"Version ", version, "  ·  portable Windows build"}), 140 * s, Icon.Info)
		if link("Source code", ctl.x, ctl.y + 9 * s, Icon.External) {open_path("https://git.cafe/squidllee/ferro")}
		next(&ry, row_h)
	case .Appearance:
		section_label("THEME", body.x + 2 * s, ry)
		ry += fonts.strong.height + 10 * s
		// One card per theme; the built-in one first.
		gap := 12 * s
		cols := max(1, int((w + gap) / (200 * s + gap)))
		cw := (w - gap * f32(cols - 1)) / f32(cols)
		ids := make([dynamic]string, context.temp_allocator)
		append(&ids, DEFAULT_THEME_ID)
		for n in app.theme_names {append(&ids, n)}
		card_h := max(64 * s, fonts.strong.height + fonts.body.height + 24 * s)
		for theme_id, i in ids {
			card := Rect{body.x + f32(i % cols) * (cw + gap), ry + f32(i / cols) * (card_h + gap), cw, card_h}
			clicked, hovered, _ := interact(id(concat({"theme:", theme_id})), card)
			current := app.theme_file == theme_id
			draw_slot(g, .Card_Selected if current else (.Card_Hover if hovered else .Card), card)
			name := "Ferro Dark" if theme_id == DEFAULT_THEME_ID else theme_id
			draw_text(g, &fonts.strong, fit_text(&fonts.strong, name, card.w - 60 * s), card.x + 16 * s, card.y + 12 * s, c.text)
			muted("Built in" if theme_id == DEFAULT_THEME_ID else concat({theme_id, ".json"}), card.x + 16 * s, card.y + 16 * s + fonts.strong.height)
			if current {glyph(g, .Check, card.x + card.w - 24 * s, card.y + card.h / 2, c.accent)}
			if clicked && !current {choose_theme(theme_id)}
		}
		ry += f32((len(ids) + cols - 1) / cols) * (card_h + gap) + 8 * s
		ctl := setting_row({body.x, ry, w, row_h}, "Theme editor", "Change colours, fonts, images and effects with a live preview.", 200 * s, Icon.Edit)
		if button(g, fonts, t, "Edit theme" if app.theme.owned else "Customise (copy)", ctl, .Primary) && app.themes_dir != "" {
			editor_open()
		}
		next(&ry, row_h)
		ctl = setting_row({body.x, ry, w, row_h}, "Themes folder", "Theme files saved here apply as soon as they change.", 200 * s, Icon.Folder)
		if button(g, fonts, t, "Open folder", ctl) {open_path(app.themes_dir)}
		next(&ry, row_h)
		muted("Ctrl+Alt+A always switches back to Ferro Dark.", body.x + 2 * s, ry + 4 * s)
		ry += fonts.body.height + 12 * s
	case .Storage:
		info := app.clean_result if app.clean_result != "" else "Mods no instance uses, and libraries, assets and Java runtimes no launch needs."
		ctl := setting_row({body.x, ry, w, row_h}, "Clean up unused files", info, 160 * s, Icon.Delete)
		if button(g, fonts, t, "Clean up", ctl) && app.op.request == 0 {
			replace(&app.clean_result, "")
			op_start(send(struct {op: string} {"clean_storage"}), "Cleaning up")
		}
		next(&ry, row_h)
		ctl = setting_row({body.x, ry, w, row_h}, "Launcher folder", app.root_dir, 160 * s, Icon.Folder)
		if button(g, fonts, t, "Open folder", ctl) {open_path(app.root_dir)}
		next(&ry, row_h)
	case .Java:
		ry = settings_java(body, ry, w)
	case .Accounts:
		for a in app.accounts {
			is_default := a.uuid == app.default_account
			row := Rect{body.x, ry, w, row_h}
			draw_slot(g, .Card_Selected if is_default else .Panel, row)
			avatar({row.x + 16 * s, row.y + (row.h - 40 * s) / 2, 40 * s, 40 * s}, a.name)
			draw_text(g, &fonts.strong, a.name, row.x + 70 * s, row.y + row.h / 2 - fonts.strong.height - 1 * s, c.text)
			kind := "Offline account" if a.kind == "offline" else "Microsoft account"
			state := kind
			if a.kind == "microsoft" && a.needs_reauth {
				state = concat({state, "  ·  sign in again"})
			} else if a.kind == "microsoft" && !a.ownership_verified {
				state = concat({state, "  ·  ownership not verified"})
			}
			if is_default {state = concat({state, "  ·  in use"})}
			muted(state, row.x + 70 * s, row.y + row.h / 2 + 3 * s)
			bx := row.x + row.w - 16 * s - 100 * s
			if button(g, fonts, t, "Remove", {bx, row.y + (row.h - 36 * s) / 2, 100 * s, 36 * s}, .Ghost, a.uuid) {
				send(struct {op, account: string} {"remove_account", a.uuid})
			}
			if !is_default && button(g, fonts, t, "Use", {bx - 90 * s, row.y + (row.h - 36 * s) / 2, 80 * s, 36 * s}, .Secondary, a.uuid) {
				send(struct {op, account: string} {"set_default_account", a.uuid})
			}
			if a.kind == "microsoft" && a.needs_reauth && button(g, fonts, t, "Sign in", {bx - 190 * s, row.y + (row.h - 36 * s) / 2, 90 * s, 36 * s}, .Secondary, a.uuid) {
				start_microsoft_signin(a.uuid)
			}
			next(&ry, row_h)
		}
		if len(app.accounts) == 0 {
			muted("No accounts yet. Add one to play.", body.x + 2 * s, ry)
			ry += fonts.body.height + 16 * s
		}
		ry += 14 * s
		section_label("ADD AN ACCOUNT", body.x + 2 * s, ry)
		ry += fonts.strong.height + 10 * s
		msa_info := "Needed for online servers, Realms and skins."
		if !app.msa {msa_info = "Microsoft sign-in isn't available in this build."}
		else if app.msa_request != 0 {msa_info = "Finish sign-in in the dialog."}
		ctl := setting_row({body.x, ry, w, row_h}, "Microsoft account", msa_info, 180 * s, Icon.Person)
		if !app.msa {
			label := "Unavailable"
			draw_text(g, &fonts.body, label, ctl.x + (ctl.w - text_width(&fonts.body, label)) / 2, ctl.y + (ctl.h - fonts.body.height) / 2, c.text_muted)
		} else {
			label := "Signing in..." if app.msa_request != 0 else "Sign in"
			if button(g, fonts, t, label, ctl, .Primary, "microsoft", nil, true, "button:microsoft-signin") && app.msa_request == 0 {
				start_microsoft_signin()
			}
		}
		next(&ry, row_h)
		if app.offline_allowed {
			ctl = setting_row({body.x, ry, w, row_h}, "Offline account", "For development and singleplayer only.", 330 * s, Icon.Person)
			submitted := text_field(g, fonts, t, &app.offline_name, "Player name", {ctl.x, ctl.y, ctl.w - 90 * s, ctl.h})
			name := strings.trim_space(strings.to_string(app.offline_name.text))
			if (button(g, fonts, t, "Add", {ctl.x + ctl.w - 80 * s, ctl.y, 80 * s, ctl.h}) || submitted) && len(name) > 0 {
				send(struct {op, name: string} {"add_offline_account", name})
			}
		} else {
			ctl = setting_row({body.x, ry, w, row_h}, "Offline account", "Available after a Microsoft account that owns Minecraft signs in on this install.", 180 * s, Icon.Person)
			label := "Sign in required"
			draw_text(g, &fonts.body, label, ctl.x + (ctl.w - text_width(&fonts.body, label)) / 2, ctl.y + (ctl.h - fonts.body.height) / 2, c.warning)
		}
		next(&ry, row_h)
	case .Skins:
		ry = settings_skins(body, ry, w)
	}
	scroll_end(g, t, "settings", area, ry - offset - area.y)
}
