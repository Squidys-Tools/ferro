package ferro_ui

// Shared application state and the platform-neutral pieces of the shell: the App struct, theme
// application, game-mode enter/leave orchestration and small utilities. The windowing half of this
// file is per-platform: main_windows.odin (Win32 message loop) and main_darwin.odin (AppKit runloop).
// Platform services the shared code calls (clipboard, dialogs, window commands, timers) live in
// platform_windows.odin / platform_darwin.odin; see keys.odin for the neutral key codes.

import "core:path/filepath"
import "core:strings"
import "core:time"

App :: struct {
	hwnd:            rawptr, // win.HWND on Windows (cast at use); unused on macOS
	gfx:             Gfx,
	fonts:           Fonts,
	theme:           Theme,
	themes_dir:      string,
	theme_names:     []string,
	theme_watch:     rawptr, // win.HANDLE change notification on Windows; unused on macOS (mtime poll)
	theme_file:      string,
	core:            Core,
	core_error:      string,
	dirty:           bool,
	page:            Page,
	history:         [dynamic]Page,
	tab:             Tab,
	menu:            Menu,
	menu_anchor:     Rect,
	section:         Section,
	status:          string,
	status_queue:    [dynamic]Queued_Status,
	status_warning:  bool, // the current status toast is a warning (something partly failed), not a success
	status_at:       time.Tick,
	error:           string,
	error_log:       string, // instance whose crash the error toast is about ("View log")
	logs:            Log_View,
	saves:           Saves_View,
	servers:         Servers_View,
	server_name:     Text_Field,
	server_address:  Text_Field,
	thumbs:          Thumbs,
	root_dir:        string,
	version:         string,
	demo:            bool, // the core runs on generated demo data (`ferro demo`)
	curseforge:      bool, // this build (or config) has a CurseForge API key, or runs on demo data
	check_updates:   bool,
	update:          Update_View,
	// window chrome: the top bar doubles as the title bar, except over these rects
	chrome_hot:      [dynamic]Rect,
	topbar_h:        f32,
	tracking_mouse:  bool,
	// instances and accounts
	instances:       [dynamic]Instance,
	instances_store: Store,
	selected:        int,
	pending_select:  string,
	accounts:        [dynamic]Account,
	accounts_store:  Store,
	default_account: string,
	versions:        [dynamic]string,
	versions_store:  Store,
	launch:          Launch,
	// new instance dialog and the instances page
	new_name:        Text_Field,
	version_index:   int,
	loader_index:    int,
	new_step:        int,
	new_type:        New_Type,
	instances_filter: int,
	instances_group: string,
	instances_sort: Instance_Sort,
	instances_search: Text_Field,
	content_search:  Text_Field,
	import_path:     string,
	import_candidates: [dynamic]Import_Candidate,
	import_store:    Store,
	import_request:  u64,
	import_loading:  bool,
	import_extra:    string,
	duplicate_worlds: bool,
	// settings page
	offline_name:    Text_Field,
	skins:           Skins_View,
	skin_art:        Skin_Art,
	skin_name:       Text_Field,
	skin_account:    string,
	device_code:     string,
	device_uri:      string,
	msa_request:     u64,
	msa_cancel:      u64,
	// First-party sign-in (no configured application id): the sign-in URL to open/copy, and the pasted
	// redirect address the flow waits for. login_paste_error explains why the last paste was refused;
	// login_paste_accepted means the core took it and sign-in is finishing.
	login_url:            string,
	login_paste:          Text_Field,
	login_paste_request:  u64,
	login_paste_error:    string,
	login_paste_accepted: bool,
	msa:             bool, // this build/config has a Microsoft application id (demo data uses a fake one)
	offline_allowed: bool, // a currently stored Microsoft account has verified Minecraft ownership
	on_launch:       On_Launch,
	config_loaded:   bool,
	// content and Modrinth
	content:         [dynamic]Content_Entry,
	content_store:   Store,
	content_for:     string,
	updates:         [dynamic]Update_Info,
	updates_store:   Store,
	updates_checked: bool,
	modpack_update:  Modpack_Update,
	modpack_store:   Store,
	modpack_checked: bool,
	modpack_for:     string,
	export_configs:  bool,
	export_local:    bool,
	hits:            [dynamic]Hit,
	hits_store:      Store,
	hits_total:      int,
	search_field:    Text_Field,
	browse_kind:     int,
	browse_source:   int, // index into BROWSE_SOURCES
	browse_target:   string,
	search_req:      u64,
	search_key:      string,
	search_loading:  bool,
	op:              Operation,
	op_label:        string,
	op_project:      string,
	op_stage:        string,
	icons:           Icons,
	dialog:          Dialog,
	blocked:         Blocked_Files,
	diag:            Diagnostics_View,
	clean_result:    string,
	form:            Instance_Form,
	// Java runtimes and detected installations
	java_runtimes:   [dynamic]Java_Runtime,
	java_installs:   [dynamic]Java_Install,
	java_store:      Store,
	java_loaded:     bool,
	java_request:    u64,
	// game mode
	game_mode:       bool,
	images:          Images,
	editor:          Editor,
	animation_ms:    int,
	motion:          bool, // OS "show animations" setting
	transition:      Transition,
}

app: App

replace :: proc(dst: ^string, src: string) {
	delete(dst^)
	dst^ = strings.clone(src)
}

// ---------------------------------------------------------------------------------------------------------------
// Theme

// Switches to a theme by id: the built-in `ferro-dark`, or `<themes_dir>/<id>.json`. A file that can't be read
// keeps the current theme (editors often save in several partial writes).
apply_theme :: proc(name: string) -> bool {
	theme: Theme
	if name == "" || name == DEFAULT_THEME_ID {
		theme = default_theme()
	} else {
		path, _ := filepath.join({app.themes_dir, concat({name, ".json"})}, context.temp_allocator)
		loaded, ok := theme_load(path)
		if !ok {
			return false
		}
		theme = loaded
	}
	set_theme(theme)
	id := name if name != "" else DEFAULT_THEME_ID
	if id != app.theme_file {replace(&app.theme_file, id)}
	app.dirty = true
	return true
}

// Swaps in a built theme. Fonts are rebaked only when they changed (the editor rebuilds on every edit).
set_theme :: proc(theme: Theme) {
	fonts_changed := theme.font_family != app.theme.font_family || theme.title_family != app.theme.title_family || theme.mono_family != app.theme.mono_family || theme.font_size != app.theme.font_size || theme.title_size != app.theme.title_size || app.fonts.body.height == 0
	images_changed := false
	for st, slot in theme.slots {
		if st.image != app.theme.slots[slot].image {images_changed = true}
	}
	theme_destroy(&app.theme)
	app.theme = theme
	if fonts_changed {rebake_fonts()}
	if images_changed {images_reset()}
	apply_title_bar()
	app.dirty = true
}

// Applies and remembers a theme the user picked.
choose_theme :: proc(id: string) {
	if apply_theme(id) {
		send(struct {op, theme: string} {"set_config", app.theme_file})
	} else {
		replace(&app.error, concat({"Theme `", id, "` couldn't be read; keeping ", app.theme.name}))
	}
}

// Called when the core says where theme files live: list them and start watching for edits.
set_themes_dir :: proc(dir: string) {
	if dir == app.themes_dir {
		return
	}
	replace(&app.themes_dir, dir)
	refresh_theme_list()
	theme_watch_start()
}

refresh_theme_list :: proc() {
	for n in app.theme_names {delete(n)}
	delete(app.theme_names)
	app.theme_names = theme_list(app.themes_dir)
}

// A theme file changed (the platform watcher noticed); reload the list and the active theme.
theme_files_changed :: proc() {
	refresh_theme_list()
	if !app.game_mode {apply_theme(strings.clone(app.theme_file, context.temp_allocator))}
}

// Bakes the font atlas and uploads it; the CPU copy is freed straight away since only the GPU needs it.
rebake_fonts :: proc() {
	if app.gfx.device == nil {
		return
	}
	fonts, ok := fonts_bake(app.theme, ui.scale)
	if !ok {
		return
	}
	gfx_set_atlas(&app.gfx, fonts.pixels, u32(fonts.atlas_size), u32(fonts.atlas_size))
	delete(fonts.pixels)
	fonts.pixels = nil
	app.fonts = fonts
	perf_font_baked(fonts.atlas_size)
}

// ---------------------------------------------------------------------------------------------------------------
// Game mode: while the game runs, the launcher gives back its window, GPU device and caches, keeping only the
// core (to notice the game exiting) and a way back in (tray icon on Windows, the Dock icon on macOS).

enter_game_mode :: proc() {
	if app.game_mode {
		return
	}
	app.game_mode = true
	// No frames run while hidden, so a request waiting on one would never be answered.
	if control.stage != .Idle {control_fail("the window was hidden because the game started")}
	platform_game_mode_enter()
	game_mode_release()
	free_all(context.temp_allocator)
}

// Drops everything memory- or GPU-heavy; gfx_init plus the matching resets bring it all back.
game_mode_release :: proc() {
	gfx_shutdown(&app.gfx)
	icons_reset()
	thumbs_reset()
	skin_art_reset()
	images_reset()
}

leave_game_mode :: proc() {
	if !app.game_mode {
		return
	}
	app.game_mode = false
	if !gfx_init(&app.gfx, gfx_target()) {
		replace(&app.core_error, concat({gpu_api_name, " could not be restarted"}))
	}
	rebake_fonts()
	platform_game_mode_show()
	app.dirty = true
}

// The per-frame wake for timer-driven housekeeping, shaped by what Windows' WM_TIMER handler did:
// repeating timers are the log poll and (macOS) the theme-file mtime poll; everything else is one-shot.
timer_fired :: proc(id: u64) {
	if id != LOG_POLL_TIMER && id != THEME_WATCH_TIMER {ui_timer_kill(id)}
	if id == THEME_WATCH_TIMER {theme_watch_poll()}
	advance_status_queue()
	app.dirty = true
}

// Chrome button commands, handled per platform by platform_window_command.
Window_Command :: enum {
	Minimize,
	Maximize,
	Restore,
	Close,
}

// Timer ids. Windows fires them as WM_TIMER wparams, macOS as main-loop deadlines; both end in timer_fired.
TOAST_TIMER       :: u64(1)
THEME_WATCH_TIMER :: u64(4) // macOS only: the theme-folder mtime poll (Windows has a directory watch instead)
