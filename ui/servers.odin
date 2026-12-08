package ferro_ui

// The Servers tab of an instance: entries from minecraft/servers.dat, their live Server List Ping status,
// add/edit/remove, and joining a server directly.

import "core:encoding/json"
import "core:fmt"
import "core:strings"

Server_Info :: struct {
	index:          int,
	name, address:  string,
	motd, version:  string,
	players_online: int,
	players_max:    int,
	latency_ms:     int,
	online:         bool,
	has_icon:       bool,
	hidden:         bool,
}

Servers_View :: struct {
	instance: string,
	request:  u64,
	loaded:   bool,
	entries:  [dynamic]Server_Info,
	store:    Store,
	generation: int,
}

servers_request :: proc(instance: string) {
	if app.servers.instance != instance {clear(&app.servers.entries)}
	replace(&app.servers.instance, instance)
	app.servers.loaded = false
	app.servers.request = send(struct {op, instance: string} {"list_servers", instance})
}

on_servers :: proc(e: json.Object, request: u64) {
	v := &app.servers
	if request != v.request || jstr(e, "instance") != v.instance {return}
	v.generation += 1
	a := store_reset(&v.store)
	clear(&v.entries)
	for x in jarr(e, "servers") {
		o := x.(json.Object) or_continue
		append(&v.entries, Server_Info {
			index = int(jnum(o, "index")),
			name = strings.clone(jstr(o, "name"), a),
			address = strings.clone(jstr(o, "address"), a),
			motd = strings.clone(jstr(o, "motd"), a),
			version = strings.clone(jstr(o, "version"), a),
			players_online = int(jnum(o, "players_online")),
			players_max = int(jnum(o, "players_max")),
			latency_ms = int(jnum(o, "latency_ms")),
			online = jbool(o, "online"),
			has_icon = jbool(o, "has_icon"),
			hidden = jbool(o, "hidden"),
		})
	}
	v.loaded = true
	v.request = 0
}

server_icon_key :: proc(instance: string, index: int) -> string {
	return fmt.tprintf("server-icon://%s/%d#%d", instance, index, app.servers.generation)
}

open_server_dialog :: proc(inst: Instance, index: int) {
	editing := index >= 0
	open_dialog(.Server, "Edit server" if editing else "Add server", inst.id)
	app.dialog.server_index = index
	if editing {
		for server in app.servers.entries {
			if server.index == index {
				field_set(&app.server_name, server.name)
				field_set(&app.server_address, server.address)
			}
		}
	} else {
		field_set(&app.server_name, "")
		field_set(&app.server_address, "")
	}
}

tab_servers :: proc(r: Rect, inst: Instance) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	c := &t.colors
	v := &app.servers
	if v.instance != inst.id {servers_request(inst.id)}

	muted(fmt.tprintf("%d servers", len(v.entries)) if v.loaded else "", r.x + 2 * s, r.y + (40 * s - fonts.body.height) / 2)
	if button(g, fonts, t, "Add server", {r.x + r.w - 150 * s, r.y, 150 * s, 40 * s}, .Primary, icon = Icon.Add) {
		open_server_dialog(inst, -1)
	}
	if icon_button(.Refresh, {r.x + r.w - 198 * s, r.y, 40 * s, 40 * s}, "servers-refresh") {
		servers_request(inst.id)
	}

	list := Rect{r.x, r.y + 56 * s, r.w, r.h - 56 * s}
	if len(v.entries) == 0 {
		muted("Pinging servers..." if !v.loaded else "No servers yet. Add one to join it straight from here.", list.x + 2 * s, list.y + 8 * s)
		return
	}
	row_h := 76 * s
	offset := scroll_begin(g, "servers", list)
	y := list.y + offset
	for server in v.entries {
		row := Rect{list.x, y, list.w - 12 * s, row_h}
		y += row_h + 8 * s
		visible := row.y <= list.y + list.h && row.y + row.h >= list.y
		_, hovered, _ := interact(id(concat({"server:", fmt.tprint(server.index)})), row)
		if visible {
			draw_slot(g, .Card_Hover if hovered else .Card, row)
			cell := f32(app.icons.cell)
			icon := Rect{row.x + 12 * s, row.y + (row_h - cell) / 2, cell, cell}
			if server.has_icon {
				draw_icon(g, server_icon_key(inst.id, server.index), icon.x, icon.y)
			} else {
				fill(g, icon, c.surface_hover, style(.Icon).radius * s)
				glyph(g, .Grid, icon.x + icon.w / 2, icon.y + icon.h / 2, c.text_muted)
			}
			tx := icon.x + icon.w + 16 * s
			right_w := 246 * s
			tw := row.w - (tx - row.x) - right_w
			name := server.name
			if server.hidden {name = concat({name, "  ·  hidden"})}
			draw_text(g, &fonts.strong, fit_text(&fonts.strong, name, tw), tx, row.y + 13 * s, c.text)
			muted(fit_text(&fonts.body, server.address, tw), tx, row.y + 16 * s + fonts.strong.height)

			status: string
			color := c.text_muted
			if !v.loaded {
				status = "Pinging..."
			} else if server.online {
				status = server.motd
				if status == "" {status = "Online"}
				status = fmt.tprintf("%s  ·  %d/%d players  ·  %s  ·  %d ms", status, server.players_online, server.players_max, server.version, server.latency_ms)
				color = c.success
			} else {
				status = "Offline"
				color = c.danger
			}
			motd_w := row.w - (tx - row.x) - right_w
			draw_text(g, &fonts.body, fit_text(&fonts.body, status, motd_w), tx, row.y + row_h - 10 * s - fonts.body.height, color)
		}

		busy := v.request != 0
		by := row.y + (row_h - 38 * s) / 2
		bx := row.x + row.w - 12 * s - 38 * s
		if icon_button(.Delete, {bx, by, 38 * s, 38 * s}, fmt.tprintf("server-del-%d", server.index), framed = false, draw = visible) && !busy {
			open_dialog(.Delete_Server, server.name, inst.id)
			app.dialog.server_index = server.index
		}
		bx -= 42 * s
		if icon_button(.Edit, {bx, by, 38 * s, 38 * s}, fmt.tprintf("server-edit-%d", server.index), framed = false, draw = visible) && !busy {
			open_server_dialog(inst, server.index)
		}
		bx -= 100 * s
		label := "Updating..." if modpack_update_running() else ("Checking..." if app.launch.check_request != 0 && app.launch.instance == inst.id else ("Preparing..." if app.launch.request != 0 && app.launch.instance == inst.id else ("Running" if app.launch.running && app.launch.instance == inst.id else "Join")))
		if button(g, fonts, t, label, {bx, by, 92 * s, 38 * s}, .Primary, fmt.tprintf("join-%d", server.index), icon = Icon.Play, draw = visible) && label == "Join" {
			launch_instance(inst, server.address)
		}
	}
	scroll_end(g, t, "servers", list, y - offset - list.y)
}

dialog_server :: proc(inner: Rect) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	page_title(app.dialog.title, inner)
	y := inner.y + fonts.title.height + 28 * s
	muted("Name", inner.x, y)
	name_submit := text_field(g, fonts, t, &app.server_name, "My server", {inner.x, y + 24 * s, inner.w, 42 * s})
	y += 88 * s
	muted("Address", inner.x, y)
	address_submit := text_field(g, fonts, t, &app.server_address, "play.example.com[:25565]", {inner.x, y + 24 * s, inner.w, 42 * s})
	y += 88 * s
	name := strings.trim_space(strings.to_string(app.server_name.text))
	address := strings.trim_space(strings.to_string(app.server_address.text))
	can_save := len(name) > 0 && len(address) > 0
	muted("Icons, texture-pack choices and hidden flags on existing servers are kept.", inner.x, y)
	by := inner.y + inner.h - 42 * s
	if (button(g, fonts, t, "Save", {inner.x + inner.w - 120 * s, by, 120 * s, 42 * s}, .Primary) || name_submit || address_submit) && can_save {
		if app.dialog.server_index >= 0 {
			app.servers.request = send(struct {
				op, instance, name, address: string,
				index:                         int,
			} {"update_server", app.dialog.instance, name, address, app.dialog.server_index})
		} else {
			app.servers.request = send(struct {op, instance, name, address: string} {"add_server", app.dialog.instance, name, address})
		}
		app.servers.loaded = false
		close_dialog()
	}
	if button(g, fonts, t, "Cancel", {inner.x + inner.w - 232 * s, by, 100 * s, 42 * s}, .Ghost) {
		close_dialog()
	}
}
