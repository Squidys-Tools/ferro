package ferro_ui

// The fixed frame every screen sits in: a top bar (logo, page navigation, account and window buttons), the page,
// toasts in the bottom-right corner, and menus and dialogs on top. Each frame redraws everything from `app`
// state (immediate mode).

import "core:fmt"
import "core:strings"
import "core:time"

Page :: enum {
	Home,
	Instances,
	Instance,
	Browse,
	Settings,
	Theme_Editor,
}

PAGE_NAMES := [Page]string {
	.Home         = "Home",
	.Instances    = "Instances",
	.Instance     = "Instance",
	.Browse       = "Browse",
	.Settings     = "Settings",
	.Theme_Editor = "Theme editor",
}

// Pages in the top bar. The instance page counts as Instances, the theme editor as Settings.
NAV_PAGES := [?]Page{.Home, .Instances, .Browse, .Settings}

Menu :: enum {
	None,
	Account,
	Target, // instance picker on the Browse page
	Log_Source, // log picker on the Logs tab
	Java, // detected-Java picker in instance Settings
}

STATUS_SECONDS :: 6

// Goes to `page`, remembering where we came from for the "Back to" links.
navigate :: proc(page: Page) {
	if page == app.page {
		return
	}
	if len(app.history) >= 16 {ordered_remove(&app.history, 0)}
	append(&app.history, app.page)
	app.page = page
	app.menu = .None
	ui.focus = 0
}

go_back :: proc() {
	if len(app.history) == 0 {
		app.page = .Home
		return
	}
	app.page = pop(&app.history)
	app.menu = .None
}

// "Back to <previous page>" above a sub-page; returns the height it took.
back_link :: proc(x, y: f32) -> f32 {
	if len(app.history) == 0 {
		return 0
	}
	previous := app.history[len(app.history) - 1]
	if link(concat({"Back to ", PAGE_NAMES[previous]}), x, y, Icon.Back) {go_back()}
	return app.fonts.body.height + 18 * ui.scale
}

nav_page_of :: proc(p: Page) -> Page {
	#partial switch p {
	case .Instance: return .Instances
	case .Theme_Editor: return .Settings
	}
	return p
}

open_instance :: proc(index: int) {
	app.selected = index
	app.tab = .Overview
	navigate(.Instance)
}

open_browse :: proc(kind: int, target := "") {
	app.browse_kind = kind
	if target != "" {replace(&app.browse_target, target)}
	navigate(.Browse)
}

Queued_Status :: struct {
	text:    string,
	warning: bool,
}

set_status :: proc(text: string, warning := false) {
	replace(&app.status, text)
	app.status_warning = warning
	app.status_at = time.tick_now()
	// Wake up once more to hide the toast again.
	ui_timer_set(TOAST_TIMER, STATUS_SECONDS * 1000 + 50)
}

// Drops can install several files in one gesture; each result gets its own toast instead of overwriting the last.
queue_status :: proc(text: string, warning := false) {
	if app.status == "" || time.duration_seconds(time.tick_since(app.status_at)) >= STATUS_SECONDS {
		set_status(text, warning)
		return
	}
	append(&app.status_queue, Queued_Status{strings.clone(text), warning})
}

advance_status_queue :: proc() {
	if app.status == "" || len(app.status_queue) == 0 || time.duration_seconds(time.tick_since(app.status_at)) < STATUS_SECONDS {return}
	next := app.status_queue[0]
	ordered_remove(&app.status_queue, 0)
	set_status(next.text, next.warning)
	delete(next.text)
}

frame :: proc(sync_interval: u32 = 1) {
	if app.game_mode {
		return
	}
	g := &app.gfx
	t := &app.theme
	c := &t.colors
	s := ui.scale
	W, H := f32(g.width), f32(g.height)
	pad := t.spacing * s * 2.3
	ui.cursor = .Arrow
	ui.clicked = false
	ui.modal = app.dialog.kind != .None || app.menu != .None || update_restarting()
	ui.in_modal = false
	ui.layer = 0
	clear(&app.chrome_hot)
	clear(&ui.focus_items)
	keyboard_begin_frame()

	draw_slot(g, .Window, {0, 0, W, H})
	if app.page == .Home {
		draw_slot(g, .Hero, {0, 0, W, H})
		// The selected instance's colour washes down from the top; the slot's `strength` sets how much.
		if inst, ok := selected_instance(); ok && style(.Hero).strength > 0 && style(.Hero).image == "" {
			tint := instance_tint(inst, style(.Hero).strength)
			clear := tint
			clear.a = 0
			gradient(g, {0, 0, W, H * 0.75}, tint, clear, 0)
		}
	}
	draw_slot(g, .Content, {0, app.topbar_h, W, H - app.topbar_h})
	top_bar(W, pad)

	content := Rect{pad, app.topbar_h + 8 * s, W - 2 * pad, H - app.topbar_h - 8 * s - pad}
	page_t := page_transition()
	g.alpha, g.offset_y = page_t, (1 - page_t) * 10 * s
	switch app.page {
	case .Home: page_home(content, W, H)
	case .Instances: page_instances(content)
	case .Instance: page_instance(content)
	case .Browse: page_browse(content)
	case .Settings: page_settings(content)
	case .Theme_Editor: page_theme_editor(content)
	}
	g.alpha, g.offset_y = 1, 0
	if app.page != .Instance || app.tab != .Logs {logs_stop_polling()}

	if app.editor.picking {
		banner := Rect{(W - 520 * s) / 2, H - pad - 44 * s, 520 * s, 40 * s}
		fill(g, banner, c.accent, 8 * s)
		text := "Click any part of the window to edit it  ·  Esc to cancel"
		draw_text(g, &app.fonts.body, text, banner.x + (banner.w - text_width(&app.fonts.body, text)) / 2, banner.y + (banner.h - app.fonts.body.height) / 2, c.accent_text)
	}
	toasts(W, H, pad)

	if app.menu != .None {
		ui.in_modal = true
		ui.layer = 1
		draw_menu(W, H)
		ui.layer = 0
		ui.in_modal = false
	}
	dialog_t := dialog_transition()
	if app.dialog.kind != .None {
		ui.in_modal = true
		ui.layer = 2
		g.alpha, g.offset_y = dialog_t, (1 - dialog_t) * 14 * s
		draw_dialog(W, H)
		g.alpha, g.offset_y = 1, 0
		ui.layer = 0
		ui.in_modal = false
	}
	update_restart_overlay(W, H)
	editor_pick_end_frame()
	draw_focus_rings()

	icons_flush()
	thumbs_flush()
	skin_art_flush()
	gfx_frame(g, c.canvas, sync_interval)
	perf_presented()
	update_after_present()
	ui_end_frame()
	control_end_frame()
	if ui.clicked {app.dirty = true}
}

// ---------------------------------------------------------------------------------------------------------------
// Top bar

top_bar :: proc(W, pad: f32) {
	g, fonts, s := &app.gfx, &app.fonts, ui.scale
	h := 64 * s
	app.topbar_h = h
	draw_slot(g, .Topbar, {0, 0, W, h})
	if line := style(.Topbar).border; line.a > 0 {fill(g, {0, h - s, W, s}, line)}

	// Logo: the app icon and the wordmark. A theme that gives the `logo` slot an effect draws that instead of the icon.
	logo_x := pad
	if style(.Logo).effect != .None {
		size := fonts.title.height * 1.4
		draw_slot(g, .Logo, {pad - 4 * s, (h - size) / 2, size, size}, 0)
		logo_x += size
	} else if mark := draw_logo(g, pad, h / 2); mark > 0 {
		logo_x += mark + 10 * s
	}
	logo_w := draw_text(g, &fonts.title, "ferro", logo_x, (h - fonts.title.height) / 2, slot_text(.Logo))
	if app.demo {
		// Always visible, so nobody mistakes demo data for their own.
		label := "Demo data"
		chip := Rect{logo_x + logo_w + 12 * s, (h - fonts.body.height - 8 * s) / 2, text_width(&fonts.body, label) + 16 * s, fonts.body.height + 8 * s}
		outline(g, chip, {}, app.theme.colors.accent, 4 * s, s)
		draw_text(g, &fonts.body, label, chip.x + 8 * s, chip.y + 4 * s, app.theme.colors.accent)
	}

	// Page navigation, centred in the window.
	item_h := 36 * s
	total: f32 = 0
	for p in NAV_PAGES {total += text_width(&fonts.body, PAGE_NAMES[p]) + 36 * s + 4 * s}
	x := (W - total) / 2
	current := nav_page_of(app.page)
	for p in NAV_PAGES {
		w := text_width(&fonts.body, PAGE_NAMES[p]) + 36 * s
		r := Rect{x, (h - item_h) / 2, w, item_h}
		append(&app.chrome_hot, r)
		clicked, hovered, _ := interact(id(concat({"top:", PAGE_NAMES[p]})), r)
		slot: Slot = .Nav_Item_Selected if p == current else (.Nav_Item_Hover if hovered else .Nav_Item)
		draw_slot(g, slot, r, seed_of(PAGE_NAMES[p]))
		color := slot_text(slot) if p == current || hovered else app.theme.colors.text_muted
		draw_text(g, &fonts.body, PAGE_NAMES[p], r.x + 18 * s, r.y + (r.h - fonts.body.height) / 2, color)
		if clicked {
			if p == .Browse && app.browse_target == "" {
				if inst, ok := selected_instance(); ok {replace(&app.browse_target, inst.id)}
			}
			if p == current && app.page != p {app.page = p} else {navigate(p)}
		}
		x += w + 4 * s
	}

	// Window buttons
	bw, bh := 46 * s, h
	bx := W - bw * 3
	zoomed := platform_window_zoomed()
	buttons := [3]Icon{.Minimize, .Restore if zoomed else .Maximize, .Close}
	for icon, i in buttons {
		r := Rect{bx + f32(i) * bw, 0, bw, bh}
		append(&app.chrome_hot, r)
		clicked, hovered, pressed := interact(id(concat({"window:", fmt.tprint(i)})), r)
		color := app.theme.colors.text_muted
		if hovered || pressed {
			slot: Slot = .Window_Close_Hover if icon == .Close else .Button_Ghost_Hover
			st := style(slot)
			fill(g, r, st.fill)
			color = slot_text(slot)
		}
		glyph(g, icon, r.x + r.w / 2, r.y + r.h / 2, color, small = true)
		if clicked {
			#partial switch icon {
			case .Minimize: platform_window_command(.Minimize)
			case .Maximize: platform_window_command(.Maximize)
			case .Restore: platform_window_command(.Restore)
			case .Close: platform_window_command(.Close)
			}
		}
	}

	// Account button
	size := 34 * s
	r := Rect{bx - 12 * s - size, (h - size) / 2, size, size}
	append(&app.chrome_hot, r)
	clicked, hovered, _ := interact(id("top:account"), r)
	avatar(r, default_account_name())
	if hovered {outline(g, inset(r, -2 * s), {}, app.theme.colors.border, style(.Avatar).radius * s + 2 * s, 1.5 * s)}
	if clicked {
		app.menu = .Account
		app.menu_anchor = r
	}
	// A downloaded update waits here until the user picks a moment to restart.
	update_topbar_button(r.x - 12 * s, h)
}

default_account :: proc() -> (Account, bool) {
	for a in app.accounts {
		if a.uuid == app.default_account {return a, true}
	}
	return {}, false
}

default_account_name :: proc() -> string {
	a, ok := default_account()
	return a.name if ok else ""
}

// The account's initial on the avatar slot (a person icon when signed out).
avatar :: proc(r: Rect, name: string) {
	g, fonts := &app.gfx, &app.fonts
	draw_slot(g, .Avatar, r)
	color := slot_text(.Avatar)
	if name == "" {
		glyph(g, .Person, r.x + r.w / 2, r.y + r.h / 2, color)
		return
	}
	initial := strings.to_upper(name[:1], context.temp_allocator)
	font := &fonts.hero if r.h >= 100 * ui.scale else (&fonts.title if r.h >= 44 * ui.scale else &fonts.strong)
	draw_text(g, font, initial, r.x + (r.w - text_width(font, initial)) / 2, r.y + (r.h - font.height) / 2, color)
}

// ---------------------------------------------------------------------------------------------------------------
// Menus

// Anchored drop-downs open downward while the whole menu fits; otherwise they use the side with more room.
dropdown_panel :: proc(anchor: Rect, H, width, content_h: f32) -> Rect {
	s := ui.scale
	gap := 6 * s
	margin := 8 * s
	desired := min(content_h, max(H - 2 * margin, 32 * s))
	below := H - margin - (anchor.y + anchor.h + gap)
	above := anchor.y - gap - margin
	upwards := below < desired && above > below
	space := above if upwards else below
	minimum := min(desired, 72 * s)
	h := min(desired, max(space, minimum))
	y := anchor.y - gap - h if upwards else anchor.y + anchor.h + gap
	y = clamp(y, margin, max(margin, H - margin - h))
	return {anchor.x, y, width, h}
}
account_tile_height :: proc(scale, strong_h, body_h: f32) -> f32 {
	return max(56 * scale, strong_h + body_h + 22 * scale)
}

account_menu_height :: proc(scale, strong_h, body_h: f32) -> f32 {
	h := 12 * scale
	h += 56 * scale + 8 * scale
	h += 92 * scale
	h += strong_h + 8 * scale
	h += account_tile_height(scale, strong_h, body_h) + 10 * scale
	h += body_h + 8 * scale
	return h
}

draw_menu :: proc(W, H: f32) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	c := &t.colors
	anchor := app.menu_anchor
	panel: Rect
	switch app.menu {
	case .None:
		return
	case .Account:
		menu_h := account_menu_height(s, fonts.strong.height, fonts.body.height)
		panel = {min(anchor.x + anchor.w, W - 8 * s) - 320 * s, anchor.y + anchor.h + 10 * s, 320 * s, menu_h}
	case .Target:
		rows := max(len(app.instances), 1)
		panel = dropdown_panel(anchor, H, max(anchor.w, 300 * s), f32(rows) * 44 * s + 12 * s)
	case .Log_Source:
		rows := max(len(app.logs.sources), 1)
		panel = dropdown_panel(anchor, H, max(anchor.w, 380 * s), f32(rows) * 44 * s + 12 * s)
	case .Java:
		rows := max(len(app.java_installs) + 2, 2)
		panel = dropdown_panel(anchor, H, max(anchor.w, 520 * s), f32(rows) * 56 * s + 24 * s)
	}
	// Everything under the menu ignores input this frame (`ui.modal`), so a click outside only closes it.
	if ui.escape || (ui.mouse_pressed && !contains(panel, ui.mouse)) {
		app.menu = .None
		return
	}
	draw_slot(g, .Menu, panel)
	inner := inset(panel, 12 * s)

	switch app.menu {
	case .None:
	case .Log_Source:
		logs_menu(inner)
	case .Java:
		java_menu(inner)
	case .Account:
		a, signed_in := default_account()
		avatar({inner.x, inner.y, 40 * s, 40 * s}, a.name)
		name := a.name if signed_in else "Not signed in"
		kind := "Offline account" if a.kind == "offline" else ("Microsoft account" if signed_in else "Add an account to play")
		draw_text(g, &fonts.strong, fit_text(&fonts.strong, name, inner.w - 140 * s), inner.x + 52 * s, inner.y + 1 * s, c.text)
		muted(kind, inner.x + 52 * s, inner.y + 3 * s + fonts.strong.height)
		if link("Switch", inner.x + inner.w - 56 * s, inner.y + 10 * s, nil) {
			app.section = .Accounts
			navigate(.Settings)
		}
		y := inner.y + 56 * s
		fill(g, {inner.x, y, inner.w, s}, c.border)
		y += 8 * s
		menu_item :: proc(icon: Icon, label: string, r: Rect) -> bool {
			g, fonts, s := &app.gfx, &app.fonts, ui.scale
			clicked, hovered, _ := interact(id(concat({"menu:", label})), r)
			if hovered {draw_slot(g, .Row_Hover, r)}
			glyph(g, icon, r.x + 18 * s, r.y + r.h / 2, app.theme.colors.text_muted)
			draw_text(g, &fonts.body, label, r.x + 42 * s, r.y + (r.h - fonts.body.height) / 2, app.theme.colors.text)
			glyph(g, .Chevron_Right, r.x + r.w - 16 * s, r.y + r.h / 2, app.theme.colors.text_muted, small = true)
			return clicked
		}
		if menu_item(.People, "Accounts and skins", {inner.x, y, inner.w, 40 * s}) {
			app.section = .Accounts
			navigate(.Settings)
		}
		if menu_item(.Settings, "Settings", {inner.x, y + 42 * s, inner.w, 40 * s}) {
			app.section = .General
			navigate(.Settings)
		}
		y += 92 * s
		draw_text(g, &fonts.strong, "QUICK SETTINGS", inner.x + 4 * s, y, c.text_muted)
		y += fonts.strong.height + 8 * s
		tile :: proc(label, value: string, on: bool, r: Rect) -> bool {
			g, fonts, s := &app.gfx, &app.fonts, ui.scale
			clicked, hovered, _ := interact(id(concat({"tile:", label})), r)
			slot: Slot = .Button_Primary_Hover if on && hovered else (.Button_Primary if on else (.Button_Hover if hovered else .Button))
			draw_slot(g, slot, r)
			draw_text(g, &fonts.strong, label, r.x + 12 * s, r.y + 9 * s, slot_text(slot))
			draw_text(g, &fonts.body, value, r.x + 12 * s, r.y + 11 * s + fonts.strong.height, slot_text(slot))
			return clicked
		}
		tw := (inner.w - 8 * s) / 2
		tile_h := account_tile_height(s, fonts.strong.height, fonts.body.height)
		hide := app.on_launch == .Hide
		if tile("Hide while playing", "On" if hide else "Off", hide, {inner.x, y, tw, tile_h}) {
			set_on_launch(.Keep_Open if hide else .Hide)
		}
		animated := app.animation_ms > 0
		if tile("Animations", "On" if animated else "Off", animated, {inner.x + tw + 8 * s, y, tw, tile_h}) {
			set_animation(0 if animated else 160)
		}
		y += tile_h + 10 * s
		if link("Open launcher folder", inner.x + 4 * s, y + 4 * s, Icon.Folder) {
			open_path(app.root_dir)
			app.menu = .None
		}
	case .Target:
		offset := scroll_begin(g, "target-menu", inner)
		y := inner.y + offset - 6 * s
		for inst in app.instances {
			r := Rect{inner.x - 6 * s, y, inner.w + 12 * s, 42 * s}
			clicked, hovered, _ := interact(id(concat({"target:", inst.id})), r)
			if hovered || inst.id == app.browse_target {draw_slot(g, .Row_Hover, r)}
			draw_text(g, &fonts.body, fit_text(&fonts.body, inst.name, r.w * 0.55), r.x + 12 * s, r.y + (r.h - fonts.body.height) / 2, c.text)
			detail := instance_detail(inst)
			dw := text_width(&fonts.body, detail)
			muted(detail, r.x + r.w - 12 * s - dw, r.y + (r.h - fonts.body.height) / 2)
			if clicked {
				replace(&app.browse_target, inst.id)
				app.menu = .None
			}
			y += 44 * s
		}
		scroll_end(g, t, "target-menu", inner, y - offset - inner.y)
	}
}

set_on_launch :: proc(mode: On_Launch) {
	app.on_launch = mode
	send(struct {op, on_launch: string} {"set_config", ON_LAUNCH_IDS[mode]})
}

set_animation :: proc(ms: int) {
	app.animation_ms = ms
	send(struct {op: string, animation_ms: int} {"set_config", ms})
}

set_check_updates :: proc(on: bool) {
	app.check_updates = on
	send(struct {op: string, check_updates: bool} {"set_config", on})
}

open_path :: proc(path: string) {
	if path != "" {
		platform_open_path(path)
	}
}

// ---------------------------------------------------------------------------------------------------------------
// Toasts: running operations, the last error, and a short-lived status line, stacked in the bottom-right corner.

toasts :: proc(W, H, pad: f32) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	c := &t.colors
	w := min(380 * s, W - 2 * pad)
	x := W - pad - w
	y := H - pad
	toast :: proc(x: f32, y: ^f32, w: f32, lines: int) -> Rect {
		h := f32(lines) * app.fonts.body.height + 28 * ui.scale
		y^ -= h
		r := Rect{x, y^, w, h}
		y^ -= 10 * ui.scale
		draw_slot(&app.gfx, .Toast, r)
		return r
	}
	if app.core_error != "" || app.error != "" {
		msg := app.core_error if app.core_error != "" else app.error
		lines := wrap_text(&fonts.body, msg, w - 72 * s, 3)
		r := toast(x, &y, w, len(lines) + (1 if app.error_log != "" else 0))
		glyph(g, .Warning, r.x + 22 * s, r.y + 14 * s + fonts.body.height / 2, c.danger)
		for line, i in lines {
			draw_text(g, &fonts.body, line, r.x + 42 * s, r.y + 14 * s + f32(i) * fonts.body.height, c.text)
		}
		if app.error != "" && icon_button(.Close, {r.x + r.w - 32 * s, r.y + 8 * s, 24 * s, 24 * s}, "dismiss-error", framed = false) {
			replace(&app.error, "")
			replace(&app.error_log, "")
		}
		// A game that crashed: straight to its log or report a problem.
		if app.error_log != "" {
			ay := r.y + r.h - fonts.body.height - 10 * s
			view_w := text_width(&fonts.body, "View log") + 24 * s
			report_w := text_width(&fonts.body, "Report problem") + 24 * s
			if link("Report problem", r.x + r.w - 16 * s - view_w - 16 * s - report_w, ay, Icon.Warning) {
				target := strings.clone(app.error_log, context.temp_allocator)
				err_msg := strings.clone(app.error, context.temp_allocator)
				replace(&app.error, "")
				replace(&app.error_log, "")
				open_report_problem(target, err_msg)
			}
			if app.error_log != "" && link("View log", r.x + r.w - 16 * s - view_w, ay, Icon.Logs) {
				for inst, i in app.instances {
					if inst.id == app.error_log {
						open_instance(i)
						app.tab = .Logs
					}
				}
				replace(&app.error, "")
				replace(&app.error_log, "")
			}
		}
	}
	if app.launch.request != 0 {
		r := toast(x, &y, w, 2)
		inst, _ := instance_by_id(app.launch.instance)
		draw_text(g, &fonts.strong, fit_text(&fonts.strong, concat({"Preparing ", inst.name}), r.w - 32 * s), r.x + 16 * s, r.y + 12 * s, c.text)
		label := app.launch.stage if app.launch.stage != "" else "Starting"
		if app.launch.total > 0 {label = fmt.tprintf("%s  %d / %d", app.launch.stage, app.launch.done, app.launch.total)}
		muted(fit_text(&fonts.body, label, r.w - 32 * s), r.x + 16 * s, r.y + 14 * s + fonts.strong.height)
		progress_bar(g, {r.x + 16 * s, r.y + r.h - 8 * s, r.w - 32 * s, 3 * s}, app.launch.done, app.launch.total)
	}
	if app.op.request != 0 {
		r := toast(x, &y, w, 2)
		draw_text(g, &fonts.strong, app.op.label, r.x + 16 * s, r.y + 12 * s, c.text)
		detail := app.op_stage
		if app.op.total > 0 {detail = fmt.tprintf("%s  %d / %d", app.op_stage, app.op.done, app.op.total)}
		muted(fit_text(&fonts.body, detail if detail != "" else "Working...", r.w - 32 * s), r.x + 16 * s, r.y + 14 * s + fonts.strong.height)
		progress_bar(g, {r.x + 16 * s, r.y + r.h - 8 * s, r.w - 32 * s, 3 * s}, app.op.done, app.op.total)
	}
	// A CurseForge download sent to the background: the operation still waits; bring its dialog back or cancel.
	if blocked_waiting() && app.dialog.kind != .Blocked {
		r := toast(x, &y, w, 2)
		missing := blocked_missing()
		glyph(g, .External, r.x + 22 * s, r.y + 14 * s + fonts.body.height / 2, c.warning)
		title := "Waiting for 1 CurseForge file" if missing == 1 else fmt.tprintf("Waiting for %d CurseForge files", missing)
		draw_text(g, &fonts.body, fit_text(&fonts.body, title, r.w - 58 * s), r.x + 42 * s, r.y + 14 * s, c.text)
		ly := r.y + 16 * s + fonts.body.height
		if link("Show files", r.x + 42 * s, ly, Icon.External) {show_blocked()}
		label := "Cancelling..." if app.blocked.cancel != 0 else "Cancel"
		if link(label, r.x + 42 * s + text_width(&fonts.body, "Show files") + 44 * s, ly) {cancel_blocked()}
	}
	update_toast(x, &y, w, toast)
	if app.status != "" && time.duration_seconds(time.tick_since(app.status_at)) < STATUS_SECONDS {
		lines := wrap_text(&fonts.body, app.status, w - 60 * s, 2)
		r := toast(x, &y, w, len(lines))
		if app.status_warning {
			glyph(g, .Warning, r.x + 22 * s, r.y + r.h / 2, c.warning)
		} else {
			glyph(g, .Check, r.x + 22 * s, r.y + r.h / 2, c.success)
		}
		for line, i in lines {
			draw_text(g, &fonts.body, line, r.x + 42 * s, r.y + 14 * s + f32(i) * fonts.body.height, c.text)
		}
	}
}

// ---------------------------------------------------------------------------------------------------------------
// Dialogs

// The open dialog, centred over a dimmed window. Escape or a click outside closes it.
draw_dialog :: proc(W, H: f32) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	c := &t.colors
	// The blocked-files dialog belongs to its operation and goes away by itself when that finishes. Close it before
	// drawing anything, so the frame that closes it is a complete frame without the backdrop.
	if app.dialog.kind == .Blocked && (app.blocked.request == 0 || app.blocked.request != app.op.request) {
		// If something else took over `app.op` while the core still waits for the files, nobody could finish that
		// wait any more: cancel it rather than leave the operation hanging behind a closed dialog.
		cancel_blocked()
		close_dialog()
		return
	}
	draw_slot(g, .Dialog_Backdrop, {0, 0, W, H})
	w, h: f32
	switch app.dialog.kind {
	case .None:
	case .Versions: w, h = min(W - 80 * s, 640 * s), min(H - 80 * s, 520 * s)
	case .Delete, .Remove_Content, .Delete_Save, .Delete_Server, .Delete_Backup, .Delete_Skin: w, h = min(W - 80 * s, 560 * s), 220 * s
	case .Rename_Skin: w, h = min(W - 80 * s, 560 * s), 240 * s
	case .Server: w, h = min(W - 80 * s, 560 * s), 390 * s
	case .Duplicate: w, h = min(W - 80 * s, 560 * s), 252 * s
	case .Restore_Backup: w, h = min(W - 80 * s, 620 * s), 260 * s
	case .Export: w, h = min(W - 80 * s, 560 * s), 320 * s
	case .New_Instance: w, h = min(W - 80 * s, 860 * s), min(H - 80 * s, 540 * s)
	case .Report_Problem: w, h = min(W - 80 * s, 820 * s), min(H - 80 * s, 660 * s)
	case .Launch_Check: w, h = min(W - 80 * s, 760 * s), min(H - 80 * s, 560 * s)
	case .Blocked: w, h = min(W - 80 * s, 760 * s), min(H - 80 * s, 244 * s + 4 * fonts.body.height + 68 * s * f32(max(1, len(app.blocked.files))))
	case .Sign_In: w, h = min(W - 80 * s, 620 * s), min(H - 80 * s, 400 * s if app.login_url != "" else 330 * s)
	case .Reauth: w, h = min(W - 80 * s, 640 * s), min(H - 80 * s, 330 * s)
	}
	panel := Rect{(W - w) / 2, (H - h) / 2, w, h}
	if app.dialog.kind == .Blocked {
		// The operation keeps waiting without the dialog: Escape sends it to the background (the toast brings it
		// back) and a stray click outside does nothing.
		if ui.escape {
			hide_blocked()
			return
		}
	} else if app.dialog.kind == .Sign_In {
		// Closing the dialog is cancelling the operation; a click outside alone never hides an active sign-in.
		if ui.escape {
			cancel_microsoft_signin()
			return
		}
	} else if ui.escape || (ui.mouse_pressed && !contains(panel, ui.mouse)) {
		close_dialog()
		return
	}
	draw_slot(g, .Dialog, panel)
	inner := inset(panel, 24 * s)

	switch app.dialog.kind {
	case .None:
	case .New_Instance:
		dialog_new_instance(panel)
	case .Report_Problem:
		dialog_report_problem(inner)
	case .Launch_Check:
		dialog_launch_check(inner)
	case .Blocked:
		dialog_blocked(inner)
	case .Sign_In:
		dialog_sign_in(inner)
	case .Reauth:
		dialog_reauth(inner)
	case .Rename_Skin:
		dialog_rename_skin(inner)
	case .Delete_Skin:
		dialog_delete_skin(inner)
	case .Server:
		dialog_server(inner)
	case .Delete_Server:
		page_title(fit_text(&fonts.title, concat({"Remove ", app.dialog.title, "?"}), inner.w), inner)
		muted("It is removed from this instance's server list. The server itself isn't affected.", inner.x, inner.y + fonts.title.height + 28 * s)
		by := inner.y + inner.h - 42 * s
		if button(g, fonts, t, "Remove", {inner.x + inner.w - 120 * s, by, 120 * s, 42 * s}, .Primary) {
			app.servers.request = send(struct {
				op, instance: string,
				index:        int,
			} {"remove_server", app.dialog.instance, app.dialog.server_index})
			app.servers.loaded = false
			close_dialog()
		}
		if button(g, fonts, t, "Cancel", {inner.x + inner.w - 232 * s, by, 100 * s, 42 * s}, .Ghost) {
			close_dialog()
		}
	case .Restore_Backup:
		page_title("Restore backup?", inner)
		y := inner.y + fonts.title.height + 24 * s
		muted(fit_text(&fonts.body, backup_label(app.dialog.project_id, app.dialog.title), inner.w), inner.x, y)
		muted("A new copy keeps the current world as it is. Replacing moves the current world to the Recycle Bin first.", inner.x, y + fonts.body.height + 8 * s)
		by := inner.y + inner.h - 42 * s
		send_restore :: proc(mode: string) {
			replace(&app.saves.restoring, app.dialog.title)
			app.saves.restore = send(struct {op, instance, world, backup, mode: string} {"restore_backup", app.dialog.instance, app.dialog.project_id, app.dialog.title, mode})
		}
		if button(g, fonts, t, "Restore as new", {inner.x + inner.w - 150 * s, by, 150 * s, 42 * s}, .Primary) && app.saves.restore == 0 {
			send_restore("copy")
			close_dialog()
		}
		if button(g, fonts, t, "Replace existing", {inner.x + inner.w - 314 * s, by, 152 * s, 42 * s}, .Secondary) && app.saves.restore == 0 {
			send_restore("replace")
			close_dialog()
		}
		if button(g, fonts, t, "Cancel", {inner.x + inner.w - 404 * s, by, 78 * s, 42 * s}, .Ghost) {
			close_dialog()
		}
	case .Delete_Backup:
		page_title("Delete backup?", inner)
		y := inner.y + fonts.title.height + 28 * s
		muted(fit_text(&fonts.body, backup_label(app.dialog.project_id, app.dialog.title), inner.w), inner.x, y)
		muted("The zip goes to the Recycle Bin, so you can still restore it from there.", inner.x, y + fonts.body.height + 6 * s)
		by := inner.y + inner.h - 42 * s
		if button(g, fonts, t, "Delete", {inner.x + inner.w - 120 * s, by, 120 * s, 42 * s}, .Primary) {
			app.saves.request = send(struct {op, instance, world, backup: string} {"delete_backup", app.dialog.instance, app.dialog.project_id, app.dialog.title})
			close_dialog()
		}
		if button(g, fonts, t, "Cancel", {inner.x + inner.w - 232 * s, by, 100 * s, 42 * s}, .Ghost) {
			close_dialog()
		}
	case .Delete_Save:
		world := app.dialog.project_id == "world"
		page_title(fit_text(&fonts.title, concat({"Delete ", app.dialog.title, "?"}), inner.w), inner)
		y := inner.y + fonts.title.height + 28 * s
		muted("It goes to the Recycle Bin, so you can still restore it from there." if !world else "The world goes to the Recycle Bin, so you can still restore it from there.", inner.x, y)
		if world {muted("Tip: \"Back up\" first if you want a copy that stays with this instance.", inner.x, y + fonts.body.height + 6 * s)}
		by := inner.y + inner.h - 42 * s
		if button(g, fonts, t, "Delete", {inner.x + inner.w - 120 * s, by, 120 * s, 42 * s}, .Primary) {
			app.saves.request = send(struct {op, instance, kind, name: string} {"delete_save", app.dialog.instance, app.dialog.project_id, app.dialog.title})
			close_dialog()
		}
		if button(g, fonts, t, "Cancel", {inner.x + inner.w - 232 * s, by, 100 * s, 42 * s}, .Ghost) {
			close_dialog()
		}
	case .Duplicate:
		page_title(concat({"Duplicate ", app.dialog.title}), inner)
		y := inner.y + fonts.title.height + 28 * s
		muted(fit_text(&fonts.body, "The copy gets its own folder and shares store-backed content by hard link.", inner.w), inner.x, y)
		y += fonts.body.height + 20 * s
		muted("Include worlds and backups", inner.x, y + 8 * s)
		app.duplicate_worlds = toggle("duplicate-worlds", app.duplicate_worlds, {inner.x + inner.w - 52 * s, y, 48 * s, 30 * s})
		by := inner.y + inner.h - 42 * s
		if button(g, fonts, t, "Duplicate", {inner.x + inner.w - 132 * s, by, 132 * s, 42 * s}, .Primary) {
			op_start(send(struct {op, instance: string, include_worlds: bool} {"duplicate_instance", app.dialog.instance, app.duplicate_worlds}), "Duplicating instance")
			close_dialog()
		}
		if button(g, fonts, t, "Cancel", {inner.x + inner.w - 244 * s, by, 100 * s, 42 * s}, .Ghost) {
			close_dialog()
		}
	case .Export:
		page_title(concat({"Export ", app.dialog.title}), inner)
		muted("Choose what goes into the .mrpack. Content hosted on Modrinth is always referenced when possible.", inner.x, inner.y + fonts.title.height + 20 * s)
		y := inner.y + fonts.title.height + 58 * s
		draw_text(g, &fonts.body, "Configs and pack files", inner.x, y + 9 * s, c.text)
		muted("config, defaultconfigs, kubejs and scripts", inner.x, y + 13 * s + fonts.body.height)
		app.export_configs = toggle("export-configs", app.export_configs, {inner.x + inner.w - 52 * s, y, 48 * s, 42 * s})
		y += 58 * s
		draw_text(g, &fonts.body, "Local content files", inner.x, y + 9 * s, c.text)
		muted("mods, resource packs and shaders not hosted on Modrinth", inner.x, y + 13 * s + fonts.body.height)
		app.export_local = toggle("export-local", app.export_local, {inner.x + inner.w - 52 * s, y, 48 * s, 42 * s})
		by := inner.y + inner.h - 42 * s
		if button(g, fonts, t, "Export...", {inner.x + inner.w - 132 * s, by, 132 * s, 42 * s}, .Primary) && app.op.request == 0 {
			if path, picked := file_dialog(save = true, default_name = concat({app.dialog.instance, ".mrpack"})); picked {
				op_start(send(struct {
					op, instance, path: string,
					options:           struct {include_configs, include_local_files: bool},
				} {"export_modpack", app.dialog.instance, path, {include_configs = app.export_configs, include_local_files = app.export_local}}), "Exporting modpack")
				close_dialog()
			}
		}
		if button(g, fonts, t, "Cancel", {inner.x + inner.w - 244 * s, by, 100 * s, 42 * s}, .Ghost) {
			close_dialog()
		}
	case .Remove_Content:
		page_title(fit_text(&fonts.title, concat({"Remove ", app.dialog.title, "?"}), inner.w), inner)
		y := inner.y + fonts.title.height + 28 * s
		file_line := concat({"The file ", app.dialog.file_name, " is deleted from this instance."})
		muted(fit_text(&fonts.body, file_line, inner.w), inner.x, y)
		first, count := content_dependents(app.dialog.project_id)
		dependents := ""
		if count == 1 {
			dependents = concat({"Required by ", first, ". Removing it can break installed content."})
		} else if count > 1 {
			dependents = fmt.tprintf("Required by %s and %d more. Removing it can break installed content.", first, count - 1)
		}
		if dependents != "" {muted(fit_text(&fonts.body, dependents, inner.w), inner.x, y + fonts.body.height + 6 * s)}
		by := inner.y + inner.h - 42 * s
		if button(g, fonts, t, "Remove", {inner.x + inner.w - 120 * s, by, 120 * s, 42 * s}, .Danger) {
			send(struct {op, instance, kind, file_name: string} {"remove_content", app.dialog.instance, app.dialog.file_kind, app.dialog.file_name})
			close_dialog()
		}
		if button(g, fonts, t, "Cancel", {inner.x + inner.w - 232 * s, by, 100 * s, 42 * s}, .Ghost) {
			close_dialog()
		}
	case .Delete:
		page_title(concat({"Delete ", app.dialog.title, "?"}), inner)
		y := inner.y + fonts.title.height + 28 * s
		muted(fit_text(&fonts.body, "This removes the instance folder: its worlds, mods, settings and screenshots.", inner.w), inner.x, y)
		muted("It can't be undone.", inner.x, y + fonts.body.height + 6 * s)
		by := inner.y + inner.h - 42 * s
		if button(g, fonts, t, "Delete", {inner.x + inner.w - 120 * s, by, 120 * s, 42 * s}, .Primary) {
			op_start(send(struct {op, instance: string} {"delete_instance", app.dialog.instance}), "Deleting instance")
			close_dialog()
		}
		if button(g, fonts, t, "Cancel", {inner.x + inner.w - 232 * s, by, 100 * s, 42 * s}, .Ghost) {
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
			_, hovered, _ := interact(id(concat({"version:", v.id})), row, focusable = false)
			if hovered {draw_slot(g, .Row_Hover, row)}
			label := v.number if v.kind == "release" else concat({v.number, "  (", v.kind, ")"})
			draw_text(g, &fonts.body, fit_text(&fonts.body, label, row.w - 160 * s), row.x + 10 * s, row.y + 8 * s, c.text)
			muted(fit_text(&fonts.body, concat({v.games, "  ·  ", v.loaders, "  ·  ", v.date}), row.w - 160 * s), row.x + 10 * s, row.y + 10 * s + fonts.body.height)
			if button(g, fonts, t, "Install", {row.x + row.w - 120 * s, row.y + 10 * s, 110 * s, 36 * s}, .Secondary, v.id) && app.op.request == 0 {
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
		if button(g, fonts, t, "Close", {inner.x + inner.w - 110 * s, inner.y + inner.h - 42 * s, 110 * s, 42 * s}) {
			close_dialog()
		}
	}
}

// ---------------------------------------------------------------------------------------------------------------
// Shared pieces

// Microsoft sign-in in progress. The browser/PKCE flow may finish by itself; the device code remains visible as
// the manual path, and Cancel stops both in the core.
dialog_sign_in :: proc(inner: Rect) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	c := &t.colors
	if app.login_url != "" {
		// First-party sign-in: the browser lands on a fixed Microsoft page at the end, so the user copies its
		// address back here. The core validates the paste (state, code, decline) and reports by event.
		page_title("Sign in with Microsoft", inner)
		y := inner.y + fonts.title.height + 14 * s
		intro := "Sign in with Microsoft in the browser window that opened. When the browser finishes, it lands on a blank page. Copy that page's full address and paste it below."
		for line in wrap_text(&fonts.body, intro, inner.w, 3) {
			muted(line, inner.x, y)
			y += fonts.body.height + 2 * s
		}
		y += 12 * s

		// The URL the browser opened, for when it didn't (copy it into one manually).
		draw_slot(g, .Input, {inner.x, y, inner.w, 40 * s})
		draw_text(g, &fonts.mono, fit_text(&fonts.mono, app.login_url, inner.w - 20 * s), inner.x + 10 * s, y + (40 * s - fonts.mono.height) / 2, c.text_muted)
		y += 40 * s + 20 * s

		submitted := false
		if app.login_paste_accepted {
			muted("Finishing sign-in...", inner.x, y + 12 * s)
		} else {
			submitted = text_field(g, fonts, t, &app.login_paste, "Paste the page address here", {inner.x, y, inner.w, 44 * s})
		}
		y += 44 * s + 8 * s
		if app.login_paste_error != "" {
			for line in wrap_text(&fonts.body, app.login_paste_error, inner.w, 2) {
				draw_text(g, &fonts.body, line, inner.x, y, c.danger)
				y += fonts.body.height + 2 * s
			}
		} else if !app.login_paste_accepted {
			muted("The address starts with https://login.live.com/oauth20_desktop.srf", inner.x, y)
		}

		by := inner.y + inner.h - 42 * s
		bx := inner.x + inner.w
		bw := f32(120 * s)
		bx -= bw
		confirm := "Confirm"
		if app.login_paste_request != 0 {confirm = "Checking..."}
		if button(g, fonts, t, confirm, {bx, by, bw, 42 * s}, .Primary, "", nil, true, "button:signin-confirm") || submitted {
			submit_login_paste()
		}
		bw = 104 * s
		bx -= bw + 8 * s
		if button(g, fonts, t, "Cancelling..." if app.msa_cancel != 0 else "Cancel", {bx, by, bw, 42 * s}, .Ghost, "", nil, true, "button:signin-cancel") {
			cancel_microsoft_signin()
		}
		bw = 108 * s
		bx -= bw + 8 * s
		if button(g, fonts, t, "Copy link", {bx, by, bw, 42 * s}, .Secondary, "", nil, true, "button:signin-copy") {
			if copy_to_clipboard(app.login_url) {
				set_status("Copied sign-in link")
			} else {
				replace(&app.error, "Couldn't copy the sign-in link")
			}
		}
		bw = 128 * s
		bx -= bw + 8 * s
		if button(g, fonts, t, "Open page", {bx, by, bw, 42 * s}, .Secondary, "", Icon.External, true, "button:signin-open") {
			open_path(app.login_url)
		}
		return
	}

	page_title("Sign in with Microsoft", inner)
	y := inner.y + fonts.title.height + 18 * s
	intro := "A browser window may open for Microsoft sign-in. You can also open the device page and enter this code; whichever sign-in finishes first is used."
	for line in wrap_text(&fonts.body, intro, inner.w, 3) {
		muted(line, inner.x, y)
		y += fonts.body.height + 2 * s
	}
	y += 16 * s
	if app.device_code != "" {
		code_w := text_width(&fonts.mono, app.device_code)
		draw_slot(g, .Input, {inner.x, y, inner.w, 54 * s})
		draw_text(g, &fonts.mono, app.device_code, inner.x + (inner.w - code_w) / 2, y + (54 * s - fonts.mono.height) / 2, c.text)
		y += 54 * s + 12 * s
		muted("The code expires if sign-in is left unfinished.", inner.x, y)
	} else {
		muted("Talking to Microsoft...", inner.x, y + 10 * s)
	}

	by := inner.y + inner.h - 42 * s
	bx := inner.x + inner.w
	bw := f32(120 * s)
	bx -= bw
	if button(g, fonts, t, "Cancelling..." if app.msa_cancel != 0 else "Cancel", {bx, by, bw, 42 * s}, .Ghost, "", nil, true, "button:signin-cancel") {
		cancel_microsoft_signin()
	}
	if app.device_code != "" {
		bw = 104 * s
		bx -= bw + 8 * s
		if button(g, fonts, t, "Copy", {bx, by, bw, 42 * s}, .Secondary, "", nil, true, "button:signin-copy") {
			if copy_to_clipboard(app.device_code) {
				set_status("Copied sign-in code")
			} else {
				replace(&app.error, "Couldn't copy the sign-in code")
			}
		}
		bw = 128 * s
		bx -= bw + 8 * s
		if button(g, fonts, t, "Open page", {bx, by, bw, 42 * s}, .Primary, "", Icon.External, true, "button:signin-open") {
			open_path(app.device_uri)
		}
	}
}

// Prompt for an account whose refresh token is revoked or belongs to another application. `auth_launched`
// distinguishes a stopped launch from a game that is already running on its still-valid Minecraft token.
dialog_reauth :: proc(inner: Rect) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	c := &t.colors
	page_title("Sign in again", inner)
	y := inner.y + fonts.title.height + 18 * s
	draw_text(g, &fonts.strong, fit_text(&fonts.strong, concat({app.dialog.title, " needs Microsoft sign-in again"}), inner.w), inner.x, y, c.text)
	y += fonts.strong.height + 10 * s
	if app.dialog.detail != "" {
		for line in wrap_text(&fonts.body, app.dialog.detail, inner.w, 3) {
			muted(line, inner.x, y)
			y += fonts.body.height + 2 * s
		}
	}
	y += 8 * s
	state := "Minecraft is running with its current token. Sign in again before the next launch." if app.dialog.auth_launched else "This launch was stopped. Sign in again, then launch it again."
	for line in wrap_text(&fonts.body, state, inner.w, 2) {
		muted(line, inner.x, y)
		y += fonts.body.height + 2 * s
	}

	by := inner.y + inner.h - 42 * s
	if button(g, fonts, t, "Sign in again", {inner.x + inner.w - 154 * s, by, 154 * s, 42 * s}, .Primary, "", nil, true, "button:reauth-signin") {
		account := strings.clone(app.dialog.account, context.temp_allocator)
		start_microsoft_signin(account)
	}
	if button(g, fonts, t, "Later", {inner.x + inner.w - 252 * s, by, 86 * s, 42 * s}, .Ghost, "", nil, true, "button:reauth-later") {
		close_dialog()
	}
}

// CurseForge files that need a manual download. Ferro never downloads them itself: it opens each file's page, and
// the core picks a file up from the watched folder once its name, size and fingerprint match.
dialog_blocked :: proc(inner: Rect) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	c := &t.colors
	b := &app.blocked
	missing := blocked_missing()
	page_title("Download from CurseForge", inner)
	y := inner.y + fonts.title.height + 18 * s
	intro := wrap_text(&fonts.body, "The authors of these files don't allow launchers to download them. Download each one from its CurseForge page; ferro picks it up as soon as it lands in the folder below and checks it is the exact file CurseForge lists.", inner.w, 3)
	for line in intro {
		muted(line, inner.x, y)
		y += fonts.body.height + 2 * s
	}
	folder := b.folders[0] if len(b.folders) > 0 else ""
	if folder != "" {
		y += 6 * s
		muted(fit_text(&fonts.body, concat({"Watching ", folder}), inner.w), inner.x, y)
		y += fonts.body.height
	}
	y += 14 * s

	list := Rect{inner.x, y, inner.w, inner.y + inner.h - 70 * s - fonts.body.height - y}
	offset := scroll_begin(g, "blocked", list)
	ry := list.y + offset
	row_h := 60 * s
	for f in b.files {
		row := Rect{list.x, ry, list.w - 12 * s, row_h}
		draw_slot(g, .Panel, row)
		if f.found {
			glyph(g, .Check, row.x + 22 * s, row.y + row_h / 2, c.success)
		} else {
			glyph(g, .External, row.x + 22 * s, row.y + row_h / 2, c.text_muted)
		}
		tw := row.w - 44 * s - 150 * s
		draw_text(g, &fonts.strong, fit_text(&fonts.strong, f.title, tw), row.x + 44 * s, row.y + 10 * s, c.text)
		state := "found and verified" if f.found else "waiting"
		muted(fit_text(&fonts.body, concat({f.file_name, "  ·  ", format_bytes(f.size), "  ·  ", state}), tw), row.x + 44 * s, row.y + 12 * s + fonts.strong.height)
		if !f.found && button(g, fonts, t, "Open page", {row.x + row.w - 140 * s, row.y + (row_h - 36 * s) / 2, 128 * s, 36 * s}, .Secondary, f.file_name, Icon.External) {
			open_path(f.page_url)
		}
		ry += row_h + 8 * s
	}
	scroll_end(g, t, "blocked", list, ry - offset - list.y)

	by := inner.y + inner.h - 42 * s
	if missing == 0 {
		muted("All files found. Continuing...", inner.x, by - 8 * s - fonts.body.height)
	} else {
		muted(fit_text(&fonts.body, fmt.tprintf("%d of %d still missing. Continue in background to keep using ferro while it waits.", missing, len(b.files)), inner.w), inner.x, by - 8 * s - fonts.body.height)
	}
	// Right to left: Cancel, Continue in background, Open all pages, Open folder.
	bx := inner.x + inner.w
	bw := f32(120 * s)
	bx -= bw
	if button(g, fonts, t, "Cancelling..." if b.cancel != 0 else "Cancel", {bx, by, bw, 42 * s}, .Ghost) {
		cancel_blocked()
	}
	bw = text_width(&fonts.body, "Continue in background") + 40 * s
	bx -= bw + 8 * s
	if button(g, fonts, t, "Continue in background", {bx, by, bw, 42 * s}, .Secondary) {
		hide_blocked()
		return
	}
	if missing > 1 {
		bw = 156 * s
		bx -= bw + 8 * s
		if button(g, fonts, t, "Open all pages", {bx, by, bw, 42 * s}, .Secondary) {
			for f in b.files {
				if !f.found {open_path(f.page_url)}
			}
		}
	}
	bw = 148 * s
	bx -= bw + 8 * s
	if folder != "" && bx >= inner.x && button(g, fonts, t, "Open folder", {bx, by, bw, 42 * s}, .Ghost, icon = Icon.Folder) {
		open_path(folder)
	}
}

// Automation ids for per-problem fixes must be unique even when several rows have the same check id.
launch_check_fix_automation :: proc(p: Launch_Check_Problem, index: int) -> string {
	key := p.project_id
	if key == "" {key = fmt.tprintf("%d", index)}
	return concat({"button:fix-", p.id, "-", key})
}

// The pre-launch checklist. "Launch anyway" is deliberate and applies to blocking problems too: the user can
// override after seeing exactly what will go wrong, matching the CLI's --ignore-checks escape hatch.
dialog_launch_check :: proc(inner: Rect) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	c := &t.colors
	inst_name := app.dialog.title
	page_title(fit_text(&fonts.title, concat({"Before launching ", inst_name}), inner.w), inner)
	muted("Ferro found these problems. Blocking ones are very likely to stop the game starting; warnings never block it.", inner.x, inner.y + fonts.title.height + 18 * s)

	list := Rect{inner.x, inner.y + fonts.title.height + 48 * s, inner.w, 0}
	list.h = inner.y + inner.h - 62 * s - list.y
	offset := scroll_begin(g, "launch-check", list)
	y := list.y + offset
	row_h := 82 * s
	for p, problem_index in app.dialog.problems {
		row := Rect{list.x, y, list.w - 12 * s, row_h}
		draw_slot(g, .Panel, row)
		blocking := p.severity == "blocking"
		col := c.danger if blocking else c.warning
		glyph(g, .Warning, row.x + 24 * s, row.y + 25 * s, col)
		sev := "Blocking" if blocking else "Warning"
		sev_w := text_width(&fonts.body, sev) + 18 * s
		chip := Rect{row.x + 42 * s, row.y + 11 * s, sev_w, 22 * s}
		draw_slot(g, .Input, chip)
		draw_text(g, &fonts.body, sev, chip.x + 9 * s, chip.y + (chip.h - fonts.body.height) / 2, col)
		tx := chip.x + chip.w + 10 * s
		action_label := ""
		switch p.action {
		case "install_project": action_label = concat({"Install ", p.project})
		case "open_settings": action_label = "Open settings"
		case "pick_java": action_label = "Choose Java"
		}
		action_w := min(text_width(&fonts.body, action_label) + 48 * s, 240 * s) if action_label != "" else 0
		text_w := row.x + row.w - tx - action_w - 28 * s
		draw_text(g, &fonts.strong, fit_text(&fonts.strong, p.title, text_w), tx, row.y + 12 * s, c.text)
		for line, i in wrap_text(&fonts.body, p.detail, text_w, 2) {
			muted(line, tx, row.y + 16 * s + fonts.strong.height + f32(i) * fonts.body.height)
		}
		if action_label != "" {
			ar := Rect{row.x + row.w - action_w - 12 * s, row.y + 12 * s, action_w, 36 * s}
			icon := Icon.Add if p.action == "install_project" else (Icon.Java if p.action == "pick_java" else Icon.Settings)
			if button(g, fonts, t, fit_text(&fonts.body, action_label, action_w - 48 * s), ar, .Secondary, icon = icon, automation = launch_check_fix_automation(p, problem_index)) && app.op.request == 0 {
				switch p.action {
				case "install_project":
					op_start(send(struct {op, instance, project_id: string} {"install_content", app.dialog.instance, p.project_id}), concat({"Installing ", p.project}), p.project_id)
					close_dialog()
				case "open_settings", "pick_java":
					for candidate, index in app.instances {
						if candidate.id == app.dialog.instance {
							open_instance(index)
							app.tab = .Settings
						}
					}
					close_dialog()
				}
			}
		}
		y += row_h + 8 * s
	}
	scroll_end(g, t, "launch-check", list, y - offset - list.y)

	by := inner.y + inner.h - 42 * s
	if button(g, fonts, t, "Launch anyway", {inner.x + inner.w - 152 * s, by, 152 * s, 42 * s}, .Primary, icon = Icon.Play, automation = "button:launch-anyway") {
		close_dialog()
		start_launch(true)
	}
	if button(g, fonts, t, "Cancel", {inner.x + inner.w - 264 * s, by, 100 * s, 42 * s}, .Ghost, automation = "button:launch-cancel") {
		close_dialog()
	}
}

// Page heading, with the `page.title` underline when a theme gives it a fill.
page_title :: proc(text: string, r: Rect, font: ^Font = nil) {
	g, fonts, s := &app.gfx, &app.fonts, ui.scale
	f := font if font != nil else &fonts.title
	shown := fit_text(f, text, r.w)
	w := draw_text(g, f, shown, r.x, r.y, slot_text(.Page_Title))
	if style(.Page_Title).fill.a > 0 {
		draw_slot(g, .Page_Title, {r.x, r.y + f.height + 4 * s, w * 0.9 + 16 * s, 4 * s}, seed_of(text))
	}
}

// A list entry (theme editor, settings sections): label with hover and selected states.
nav_item :: proc(key, label, detail: string, r: Rect, selected: bool) -> bool {
	g, fonts, s := &app.gfx, &app.fonts, ui.scale
	clicked, hovered, _ := interact(id(concat({"nav:", key})), r)
	slot: Slot = .Nav_Item_Selected if selected else (.Nav_Item_Hover if hovered else .Nav_Item)
	draw_slot(g, slot, r, seed_of(key))
	pad := 12 * s
	draw_text(g, &fonts.body, fit_text(&fonts.body, label, r.w - 2 * pad), r.x + pad, r.y + (r.h - fonts.body.height) / 2, slot_text(slot))
	if detail != "" {
		dw := text_width(&fonts.body, detail)
		muted(fit_text(&fonts.body, detail, r.w / 2), r.x + r.w - pad - min(dw, r.w / 2), r.y + (r.h - fonts.body.height) / 2)
	}
	return clicked
}

muted :: proc(text: string, x, y: f32) -> f32 {
	return draw_text(&app.gfx, &app.fonts.body, text, x, y, app.theme.colors.text_muted)
}

// Small capitals heading above a group of rows.
section_label :: proc(text: string, x, y: f32) {
	draw_text(&app.gfx, &app.fonts.strong, text, x, y, app.theme.colors.text_muted)
}

// A settings-style row on the `panel` slot: optional icon, title and description; returns the area on the right
// for the control (`control_w` wide).
setting_row :: proc(r: Rect, title, description: string, control_w: f32, icon: Maybe(Icon) = nil) -> Rect {
	g, fonts, s := &app.gfx, &app.fonts, ui.scale
	c := &app.theme.colors
	draw_slot(g, .Panel, r)
	x := r.x + 18 * s
	if ic, has := icon.?; has {
		glyph(g, ic, x + 8 * s, r.y + r.h / 2, c.text_muted)
		x += 34 * s
	}
	text_w := r.w - (x - r.x) - control_w - 36 * s
	block := fonts.strong.height + 4 * s + (fonts.body.height if description != "" else 0)
	ty := r.y + (r.h - block) / 2
	draw_text(g, &fonts.strong, fit_text(&fonts.strong, title, text_w), x, ty, c.text)
	if description != "" {
		muted(fit_text(&fonts.body, description, text_w), x, ty + fonts.strong.height + 4 * s)
	}
	return {r.x + r.w - 18 * s - control_w, r.y + (r.h - 36 * s) / 2, control_w, 36 * s}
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

// "26.3 · Fabric"
instance_detail :: proc(inst: Instance) -> string {
	if inst.loader == "vanilla" {
		return concat({inst.minecraft, "  ·  Vanilla"})
	}
	return concat({inst.minecraft, "  ·  ", loader_label(inst.loader)})
}

loader_label :: proc(loader: string) -> string {
	switch loader {
	case "fabric": return "Fabric"
	case "quilt": return "Quilt"
	case "neoforge": return "NeoForge"
	case "forge": return "Forge"
	}
	return "Vanilla"
}

loader_kind_index :: proc(kind: string) -> int {
	switch kind {
	case "fabric": return 1
	case "quilt": return 2
	case "neoforge": return 3
	case "forge": return 4
	}
	return 0
}

format_playtime :: proc(seconds: i64) -> string {
	switch {
	case seconds <= 0: return "None yet"
	case seconds < 60: return "Under a minute"
	case seconds < 3600: return fmt.tprintf("%dm", seconds / 60)
	case seconds < 86400: return fmt.tprintf("%dh %dm", seconds / 3600, seconds % 3600 / 60)
	}
	return fmt.tprintf("%dd %dh", seconds / 86400, seconds % 86400 / 3600)
}

format_last_played :: proc(unix: i64) -> string {
	if unix <= 0 {
		return "Never"
	}
	now := time.time_to_unix(time.now())
	// Calendar days in local time would need the time zone; whole 24-hour periods are close enough here.
	days := (now - unix) / 86400
	switch {
	case now - unix < 3600: return "Just now"
	case days == 0: return "Today"
	case days == 1: return "Yesterday"
	case days < 30: return fmt.tprintf("%d days ago", days)
	case days < 365: return fmt.tprintf("%d months ago", days / 30)
	}
	return fmt.tprintf("%d years ago", days / 365)
}

// Hue derived from the instance id, so each card keeps its own colour.
instance_tint :: proc(inst: Instance, alpha: f32) -> Color {
	h := f32(id(inst.id) % 360)
	return hsv_to_rgb(h, 0.55, 0.62, alpha)
}

// Card body for an instance: slot background, tint and icon. Text is left to the caller.
instance_cover :: proc(inst: Instance, r: Rect, slot: Slot) {
	g, s := &app.gfx, ui.scale
	draw_slot(g, slot, r, seed_of(inst.id))
	st := style(.Card)
	if st.strength > 0 && st.image == "" {
		tint := instance_tint(inst, st.strength)
		clear := tint
		clear.a = 0
		bw := st.border_width * s
		gradient(g, inset(r, bw), tint, clear, max(st.radius * s - bw, 0))
	}
	if inst.icon_url != "" {
		draw_icon(g, inst.icon_url, r.x + 14 * s, r.y + 14 * s)
	}
}

// Sends the real launch after the pre-launch check has either passed or been explicitly overridden.
start_launch :: proc(ignore_checks: bool) {
	server := app.launch.server
	app.launch.request = send(struct {
		op, instance: string,
		server:        Maybe(string),
		ignore_checks: bool,
	} {"launch", app.launch.instance, server if server != "" else nil, ignore_checks})
}

// Launches an instance after its pre-launch check (or reports why it can't).
modpack_update_running :: proc() -> bool {
	return app.op.request != 0 && app.op_project == "modpack-update"
}

launch_instance :: proc(inst: Instance, server := "") {
	if app.launch.request != 0 || app.launch.check_request != 0 || modpack_update_running() {
		return
	}
	replace(&app.error, "")
	app.launch.done, app.launch.total = 0, 0
	replace(&app.launch.stage, "")
	replace(&app.launch.instance, inst.id)
	replace(&app.launch.server, server)
	app.launch.check_request = send(struct {op, instance: string} {"check_launch", inst.id})
}

launch_label :: proc(inst: Instance) -> string {
	if modpack_update_running() {return "Updating..."}
	if app.launch.check_request != 0 && app.launch.instance == inst.id {return "Checking..."}
	if app.launch.request != 0 && app.launch.instance == inst.id {return "Preparing..."}
	if app.launch.running && app.launch.instance == inst.id {return "Running"}
	return "Launch"
}
