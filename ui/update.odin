package ferro_ui

// Launcher self-update: the UI only shows the core's `launcher_update` state and asks it to check, simulate or
// restart. Restarting hands the new process this window's state (page, instance, tab, placement, theme) through
// a small JSON file, so it reappears exactly where the old window was.

import "core:dynlib"
import "core:encoding/json"
import "core:fmt"
import "core:os"
import "core:reflect"
import "core:strings"
import win "core:sys/windows"

Update_View :: struct {
	phase, current, channel, version, url, message, reason, updated_from: string,
	done, total:      u64,
	last_check:       i64,
	simulated:        bool,
	check_request:    u64,
	follow_check:     bool, // a click got "Already checking": report the running check's result instead
	restart_request:  u64,
	dismissed:        string, // version whose toast was closed
	announced:        bool, // "Updated to ..." shown once
	confirmed:        bool, // confirm_launcher_update sent after the first frame
	handoff_clicked:  u64, // FILETIME of the Restart click in the old process (0 = normal start)
	restore_instance: bool, // waiting for the instances list to reopen the instance page
	show_maximized:   bool, // the old window was maximized
}

// What the old window passes to the relaunched one. Enum values travel as names so versions can reorder enums.
Handoff_State :: struct {
	page, tab, section, instance, theme, themes_dir: string,
	x, y, w, h:                                       i32,
	maximized:                                        bool,
	clicked_at:                                       u64,
}

CHANNEL_IDS := [2]string{"stable", "nightly"}
CHANNEL_LABELS := [2]string{"Stable", "Nightly"}

// `ferro-ui.exe --update-probe <version>`: the core runs this on a staged update before offering it. It proves the
// staged UI starts and loads the staged ferro.dll of that version, and its first run takes the on-access virus scan
// of the new files off the Restart path (a scanned file stays scanned when the swap renames it). Never shows a window.
update_probe :: proc() {
	if len(os.args) != 3 || os.args[1] != "--update-probe" {return}
	c: Core
	if _, loaded := dynlib.initialize_symbols(&c.api, "ferro.dll", "ferro_"); !loaded {os.exit(2)}
	os.exit(0 if string(c.api.version()) == os.args[2] else 3)
}

update_event :: proc(e: json.Object, request: u64) {
	u := &app.update
	replace(&u.phase, jstr(e, "phase"))
	replace(&u.current, jstr(e, "current"))
	replace(&u.channel, jstr(e, "channel"))
	replace(&u.version, jstr(e, "version"))
	replace(&u.url, jstr(e, "url"))
	replace(&u.message, jstr(e, "message"))
	replace(&u.reason, jstr(e, "reason"))
	replace(&u.updated_from, jstr(e, "updated_from"))
	u.done, u.total = u64(jnum(e, "done")), u64(jnum(e, "total"))
	u.last_check = i64(jnum(e, "last_check"))
	u.simulated = jbool(e, "simulated")
	if u.message == "Already checking for updates" {
		if request != 0 {
			set_status(u.message)
			// The check already running (automatic, or an earlier click) answers this click instead.
			if request == u.check_request {
				u.check_request = 0
				u.follow_check = true
			}
		}
		return
	}
	manual := (request != 0 && request == u.check_request) || (request == 0 && u.follow_check)
	if manual {
		done := true
		switch u.phase {
		case "up_to_date":
			set_status(concat({"ferro ", u.current, " is up to date"}))
		case "error":
			replace(&app.error, concat({"Couldn't check for updates: ", u.message}))
		case "available", "ready":
			replace(&u.dismissed, "")
		case "failed":
			set_status(concat({"ferro ", u.version, " failed to start before, so it isn't offered again. Waiting for a newer version."}), warning = true)
		case:
			done = false // checking or downloading: the result comes later
		}
		if done {
			u.check_request = 0
			u.follow_check = false
		}
	}
	// Errors from automatic checks stay in Settings > Updates; only a failed restart (its own error event) and a
	// check the user asked for raise a toast.
	if u.phase == "restarting" && request != 0 && request == u.restart_request {
		// The new window has drawn its first frame where this one is; leave without a visible gap.
		win.ShowWindow(app.hwnd, win.SW_HIDE)
		win.DestroyWindow(app.hwnd)
		return
	}
	if u.updated_from != "" && !u.announced {
		u.announced = true
		set_status(concat({"Updated to ferro ", u.current, " from ", u.updated_from}))
	}
}

update_check_now :: proc() {
	set_status("Checking for updates...")
	// The newest click is the one that reports; one that gets "Already checking" hands over to the running check.
	app.update.check_request = send(struct {op: string} {"check_launcher_update"})
}

// While the old window waits for the new version's first frame (up to 30 s), nothing in it reacts: a launch or
// install started now would be cut short by the swap, and the core refuses them anyway.
update_restarting :: proc() -> bool {
	return app.update.restart_request != 0
}

update_restart_overlay :: proc(W, H: f32) {
	if !update_restarting() {return}
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	c := &t.colors
	draw_slot(g, .Dialog_Backdrop, {0, 0, W, H})
	w, h := min(W - 80 * s, 440 * s), 112 * s
	panel := Rect{(W - w) / 2, (H - h) / 2, w, h}
	draw_slot(g, .Dialog, panel)
	glyph(g, .Refresh, panel.x + 36 * s, panel.y + 38 * s + fonts.body.height / 2, c.accent)
	title := "Restarting to update"
	if app.update.version != "" {title = concat({"Restarting to install ferro ", app.update.version})}
	draw_text(g, &fonts.strong, fit_text(&fonts.strong, title, w - 84 * s), panel.x + 60 * s, panel.y + 34 * s, c.text)
	draw_text(g, &fonts.body, fit_text(&fonts.body, "ferro reopens right where you are.", w - 84 * s), panel.x + 60 * s, panel.y + 42 * s + fonts.strong.height, c.text_muted)
}

update_simulate :: proc() {
	replace(&app.update.dismissed, "")
	send(struct {op: string} {"simulate_launcher_update"})
}

set_update_channel :: proc(index: int) {
	replace(&app.update.channel, CHANNEL_IDS[index])
	send(struct {op, update_channel: string} {"set_config", CHANNEL_IDS[index]})
}

update_restart :: proc() {
	if app.update.restart_request != 0 || app.update.phase != "ready" {return}
	state := Handoff_State {
		page       = fmt.tprint(app.page),
		tab        = fmt.tprint(app.tab),
		section    = fmt.tprint(app.section),
		theme      = app.theme_file,
		themes_dir = app.themes_dir,
		clicked_at = filetime_now(),
	}
	if inst, ok := selected_instance(); ok {state.instance = inst.id}
	wp := win.WINDOWPLACEMENT{length = size_of(win.WINDOWPLACEMENT)}
	if win.GetWindowPlacement(app.hwnd, &wp) {
		r := wp.rcNormalPosition
		state.x, state.y, state.w, state.h = r.left, r.top, r.right - r.left, r.bottom - r.top
		state.maximized = win.IsZoomed(app.hwnd) == true
	}
	perf_event("update_clicked")
	replace(&app.update.phase, "restarting")
	app.update.restart_request = send(struct {op: string, state: Handoff_State} {"restart_to_update", state})
}

update_restart_failed :: proc(request: u64) {
	if request != 0 && request == app.update.restart_request {
		app.update.restart_request = 0
		if app.update.phase == "restarting" {replace(&app.update.phase, "ready")}
	}
	if request != 0 && request == app.update.check_request {
		app.update.check_request = 0
		app.update.follow_check = false
	}
}

// Runs before the window is shown: a relaunch after an update restores the old window's state.
update_handoff_load :: proc() {
	path, found := os.lookup_env("FERRO_UPDATE_STATE", context.temp_allocator)
	if !found || path == "" {return}
	data, err := os.read_entire_file(path, context.temp_allocator)
	if err != nil {return}
	state: Handoff_State
	if json.unmarshal(data, &state, allocator = context.temp_allocator) != nil {return}
	app.update.handoff_clicked = state.clicked_at
	if state.themes_dir != "" {set_themes_dir(state.themes_dir)}
	if state.theme != "" && state.theme != DEFAULT_THEME_ID {apply_theme(state.theme)}
	if tab, ok := reflect.enum_from_name(Tab, state.tab); ok {app.tab = tab}
	if section, ok := reflect.enum_from_name(Section, state.section); ok {app.section = section}
	if state.instance != "" {replace(&app.pending_select, state.instance)}
	if page, ok := reflect.enum_from_name(Page, state.page); ok && page != .Home {
		append(&app.history, Page.Instances if page == .Instance else Page.Home)
		app.page = page
		app.update.restore_instance = page == .Instance
	}
	if state.w > 0 && state.h > 0 {
		wp := win.WINDOWPLACEMENT{length = size_of(win.WINDOWPLACEMENT), showCmd = u32(win.SW_HIDE)}
		wp.rcNormalPosition = {state.x, state.y, state.x + state.w, state.y + state.h}
		win.SetWindowPlacement(app.hwnd, &wp)
	}
	app.update.show_maximized = state.maximized
}

// After every presented frame: the first one confirms the update (which releases the old process) and records the
// restart time for scripts/perf.ps1.
update_after_present :: proc() {
	if app.update.confirmed || app.core.handle == nil {return}
	app.update.confirmed = true
	if app.update.handoff_clicked != 0 {
		perf_event("update_first_present")
		ms := f64(filetime_now() - app.update.handoff_clicked) / 10_000
		perf_event(fmt.tprintf("update_restart_ms_%d", int(ms)))
	}
	send(struct {op: string} {"confirm_launcher_update"})
}

// Top bar affordance while an update waits; returns the width it took (drawn right-aligned at `right`).
update_topbar_button :: proc(right, h: f32) -> f32 {
	if app.update.phase != "ready" && app.update.phase != "restarting" {return 0}
	g, fonts, s := &app.gfx, &app.fonts, ui.scale
	label := "Restarting..." if app.update.phase == "restarting" else "Restart to update"
	w := text_width(&fonts.body, label) + 50 * s
	bh := 34 * s
	r := Rect{right - w, (h - bh) / 2, w, bh}
	append(&app.chrome_hot, r)
	if button(g, fonts, &app.theme, label, r, .Primary, icon = Icon.Refresh, automation = "top:restart-update") {
		update_restart()
	}
	return w
}

// Toast for a ready or link-only update.
update_toast :: proc(x: f32, y: ^f32, w: f32, toast: proc(x: f32, y: ^f32, w: f32, lines: int) -> Rect) {
	u := &app.update
	if u.version == "" || u.version == u.dismissed {return}
	if u.phase != "ready" && u.phase != "available" {return}
	g, fonts, s := &app.gfx, &app.fonts, ui.scale
	c := &app.theme.colors
	r := toast(x, y, w, 2)
	glyph(g, .Info, r.x + 22 * s, r.y + 14 * s + fonts.body.height / 2, c.accent)
	title := concat({"ferro ", u.version, " is ready" if u.phase == "ready" else " is available"})
	if u.simulated {title = concat({title, " (simulated)"})}
	draw_text(g, &fonts.body, fit_text(&fonts.body, title, r.w - 80 * s), r.x + 42 * s, r.y + 14 * s, c.text)
	ly := r.y + 16 * s + fonts.body.height
	if u.phase == "ready" {
		if link("Restart to update", r.x + 42 * s, ly, Icon.Refresh) {update_restart()}
	} else if link("View release", r.x + 42 * s, ly, Icon.External) {
		open_path(u.url)
		replace(&u.dismissed, u.version)
	}
	if icon_button(.Close, {r.x + r.w - 32 * s, r.y + 8 * s, 24 * s, 24 * s}, "dismiss-update", framed = false) {
		replace(&u.dismissed, u.version)
	}
}

// Settings > General > Updates. Returns the new y.
update_settings :: proc(body: Rect, ry: f32, w, row_h: f32) -> f32 {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	u := &app.update
	y := ry
	channel := 1 if u.channel == "nightly" else 0
	ctl := setting_row({body.x, y, w, row_h}, "Update channel", "Stable: tested releases, checked daily. Nightly: built from main about every 6 hours, checked hourly; newer stable releases are offered too.", 220 * s, Icon.Sliders)
	chosen := segmented(g, fonts, t, CHANNEL_LABELS[:], channel, ctl, key = "update-channel")
	if chosen != channel {set_update_channel(chosen)}
	y += row_h + 10 * s
	ctl = setting_row({body.x, y, w, row_h}, "Automatically check for updates", "New versions download in the background and install when you choose Restart to update.", 52 * s, Icon.Refresh)
	check := toggle("check-updates", app.check_updates, ctl)
	if check != app.check_updates {set_check_updates(check)}
	y += row_h + 10 * s

	title, detail: string
	switch u.phase {
	case "checking": title = "Checking for updates..."
	case "downloading":
		title = concat({"Downloading ferro ", u.version})
		if u.total > 0 {title = fmt.tprintf("%s  ·  %d%%", title, u.done * 100 / u.total)}
	case "ready": title = concat({"ferro ", u.version, " is ready to install"})
	case "restarting": title = "Restarting..."
	case "available": title = concat({"ferro ", u.version, " is available"})
	case "up_to_date": title = "ferro is up to date"
	case "error": title = "Couldn't check for updates"
	case "failed": title = concat({"ferro ", u.version, " couldn't be installed"})
	case: title = "Updates"
	}
	current := u.current if u.current != "" else app.version
	detail = concat({"Installed ", current, "  ·  last checked ", strings.to_lower(format_last_played(u.last_check), context.temp_allocator)})
	if (u.phase == "error" || u.phase == "available") && u.message != "" {detail = u.message}
	// A version that didn't start was rolled back and is skipped; a newer release installs as usual.
	if u.phase == "failed" {
		why := u.message if u.message != "" else "it didn't start"
		detail = concat({"Rolled back to ", current, ": ", why, ". Skipped until a newer version."})
	}
	if u.reason != "" && u.phase != "error" {detail = concat({detail, "  ·  ", u.reason})}
	ready := u.phase == "ready"
	label := "Restart to update" if ready else "Check for updates"
	ctl = setting_row({body.x, y, w, row_h}, title, detail, text_width(&fonts.body, label) + 56 * s, Icon.Info)
	if u.phase == "downloading" && u.total > 0 {
		progress_bar(g, {ctl.x, ctl.y + ctl.h + 6 * s, ctl.w, 3 * s}, u.done, u.total)
	}
	if ready {
		if button(g, fonts, t, label, ctl, .Primary, icon = Icon.Refresh) {update_restart()}
	} else if u.phase == "available" && u.url != "" {
		if button(g, fonts, t, "View release", ctl, .Secondary, icon = Icon.External) {open_path(u.url)}
	} else if button(g, fonts, t, label, ctl, .Secondary) {
		update_check_now()
	}
	y += row_h + 10 * s
	return y
}
