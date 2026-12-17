package ferro_ui

// UI-side copies of core state, and the handler that applies core events to them.

import "base:runtime"
import "core:encoding/json"
import "core:fmt"
import vmem "core:mem/virtual"
import "core:strings"

Import_External_Link :: struct {
	path, target: string,
	size: u64,
	size_capped, refused: bool,
}

Import_Candidate :: struct {
	source, path, source_root, profile, name, minecraft, loader, loader_version, error: string,
	size: u64,
	warnings: [dynamic]string,
	external_links: [dynamic]Import_External_Link,
	selected, include_external_links: bool,
}

Import_Selection :: struct {
	source, path: string,
	source_root, profile: Maybe(string),
	name: string,
	external_links: [dynamic]Import_External_Link,
	approved_external_links: [dynamic]Import_External_Link,
	include_external_links: bool,
}

Import_Command :: struct {
	op: string,
	instances: [dynamic]Import_Selection,
}

// Import instances can carry several independent warnings (one per skipped link, for example). Queue each one so
// a later toast does not hide the rest, but keep one noisy instance from monopolising the toast queue.
import_warning_details :: proc(name: string, warnings: []string) -> [dynamic]string {
	details := make([dynamic]string, context.temp_allocator)
	shown := min(len(warnings), 5)
	for i in 0..<shown {
		if warnings[i] == "" {continue}
		append(&details, concat({name, ": ", warnings[i]}))
	}
	if len(warnings) > shown {
		append(&details, fmt.tprintf("%s: +%d more", name, len(warnings) - shown))
	}
	return details
}

Instance :: struct {
	id, name, minecraft, loader, loader_version, dir, modpack, icon_url, group: string,
	last_played, play_seconds, created:                                  i64, // unix seconds; seconds; unix seconds
	sessions:                                                            int,
}

Account :: struct {
	uuid, name, kind: string,
	needs_reauth, ownership_verified: bool,
}

Content_Entry :: struct {
	file_name, kind, title, version, project_id, icon_url, source: string,
	enabled, dependency, duplicate_disabled:         bool,
	requires:                                        [dynamic]string,
}

Update_Info :: struct {
	file_name, kind, version, project_id, version_id: string,
}

Modpack_Change :: struct {
	action, path: string,
}

Modpack_Update :: struct {
	instance, title, current_version, new_version_id, new_version_number, minecraft, loader: string,
	changes: [dynamic]Modpack_Change,
}

Hit :: struct {
	project_id, title, description, author, icon_url: string,
	downloads:                              u64,
}

// A long-running core request (install, update, modpack) whose progress the UI shows.
Operation :: struct {
	request: u64,
	label:   string, // static text, e.g. "Installing"
	done:    u64,
	total:   u64,
}

Launch :: struct {
	request:       u64,
	check_request: u64,
	instance:      string, // id of the instance being launched or last launched
	server:        string, // direct-join address to keep across the pre-launch check
	stage:         string,
	done:    u64,
	total:   u64,
	running: bool,
}

Version_Row :: struct {
	id, number, kind, games, loaders, date: string,
}

// CurseForge files whose authors don't allow launcher downloads. While `request` waits, the core watches `folders`
// (read-only) and reports each file as found once a file with the expected name, size and fingerprint shows up.
Blocked_File :: struct {
	title, file_name, page_url: string,
	size:                       u64,
	found:                      bool,
}

Blocked_Files :: struct {
	request: u64,
	files:   [dynamic]Blocked_File,
	folders: [dynamic]string,
	store:   Store,
	cancel:  u64, // the cancel_blocked request, so a second click doesn't send another
	hidden:  bool, // sent to the background: the core keeps waiting, a toast brings the dialog back
}

Launch_Check_Problem :: struct {
	id, severity, title, detail, action, project_id, project: string,
}

Dialog_Kind :: enum {
	None,
	Versions, // pick a version of `project_id` to install
	Delete, // confirm deleting `instance`
	Remove_Content, // confirm removing content `file_name` (a `file_kind`) from `instance`
	Duplicate, // copy `instance`, optionally including worlds
	New_Instance,
	Delete_Save, // confirm moving world/screenshot `title` of `instance` to the Recycle Bin; `project_id` is the kind
	Server, // add/edit a multiplayer server
	Delete_Server, // confirm removing `title` from servers.dat
	Restore_Backup, // choose how to restore backup `title` of world `project_id`
	Delete_Backup, // confirm moving backup `title` of world `project_id` to the Recycle Bin
	Rename_Skin, // rename the skin whose id is `project_id`
	Delete_Skin, // confirm deleting the skin whose id is `project_id`
	Export, // export options for `instance`
	Report_Problem, // redacted diagnostics preview, zip export, and GitCafe issue link
	Launch_Check, // pre-launch problems for `instance`; details live in `problems`
	Blocked, // CurseForge files to download by hand for the running operation; details live in `app.blocked`
	Sign_In, // browser/device Microsoft sign-in in progress (`msa_request` owns the state)
	Reauth, // an existing Microsoft account needs interactive sign-in again
}

Dialog :: struct {
	kind:       Dialog_Kind,
	project_id: string,
	title:      string,
	instance:   string, // target instance; empty for a modpack (which creates its own)
	account:    string,
	file_name:  string, // content file for Remove_Content
	file_kind:  string, // content kind for Remove_Content
	request:    u64,
	server_index: int,
	loading:    bool,
	rows:       [dynamic]Version_Row,
	problems:   [dynamic]Launch_Check_Problem,
	detail:     string, // extra explanation for account re-authentication
	auth_launched: bool, // the game still started with its current token
	store:      Store,
}

open_dialog :: proc(kind: Dialog_Kind, title: string, instance := "", project_id := "", file_name := "", file_kind := "") {
	a := store_reset(&app.dialog.store)
	app.dialog.kind = kind
	app.dialog.title = strings.clone(title, a)
	app.dialog.instance = strings.clone(instance, a)
	app.dialog.project_id = strings.clone(project_id, a)
	app.dialog.account = ""
	app.dialog.file_name = strings.clone(file_name, a)
	app.dialog.file_kind = strings.clone(file_kind, a)
	app.dialog.server_index = -1
	app.dialog.loading = kind == .Versions
	clear(&app.dialog.rows)
	clear(&app.dialog.problems)
	app.dialog.detail = ""
	app.dialog.auth_launched = false
	if kind == .Duplicate {app.duplicate_worlds = true}
	ui.focus = 0
	scroll_reset("versions")
	scroll_reset("launch-check")
	if kind == .Versions {
		app.dialog.request = send(struct {
			op, project_id: string,
			instance:       Maybe(string),
		} {"list_project_versions", project_id, instance if instance != "" else nil})
	}
}

set_blocked_files :: proc(request: u64, e: json.Object) {
	b := &app.blocked
	a := store_reset(&b.store)
	if b.request != request {
		b.cancel = 0
		b.hidden = false
	}
	b.request = request
	clear(&b.files)
	clear(&b.folders)
	for v in jarr(e, "files") {
		o := v.(json.Object) or_continue
		append(&b.files, Blocked_File {
			title = strings.clone(jstr(o, "title"), a),
			file_name = strings.clone(jstr(o, "file_name"), a),
			page_url = strings.clone(jstr(o, "page_url"), a),
			size = u64(jnum(o, "size")),
			found = jbool(o, "found"),
		})
	}
	for v in jarr(e, "folders") {
		if s, ok := v.(json.String); ok {append(&b.folders, strings.clone(s, a))}
	}
	if app.dialog.kind != .Blocked && !b.hidden && blocked_missing() > 0 {
		if app.dialog.kind != .None {close_dialog()}
		open_dialog(.Blocked, "Download from CurseForge")
	}
}

blocked_missing :: proc() -> (n: int) {
	for f in app.blocked.files {
		if !f.found {n += 1}
	}
	return
}

// The running operation is waiting for CurseForge files (whether its dialog is open or hidden).
blocked_waiting :: proc() -> bool {
	return app.blocked.request != 0 && app.blocked.request == app.op.request && blocked_missing() > 0
}

// Sends the dialog to the background; the core keeps watching the folder and the toast brings it back.
hide_blocked :: proc() {
	app.blocked.hidden = true
	if app.dialog.kind == .Blocked {close_dialog()}
}

show_blocked :: proc() {
	app.blocked.hidden = false
	if app.dialog.kind != .None {close_dialog()}
	open_dialog(.Blocked, "Download from CurseForge")
}

// Stops waiting: the core cancels the operation and reports the cancellation as an error we turn into a status.
cancel_blocked :: proc() {
	if app.blocked.request != 0 && app.blocked.cancel == 0 {
		app.blocked.cancel = send(struct {op: string, target: u64} {"cancel_blocked", app.blocked.request})
	}
}

close_dialog :: proc() {
	app.dialog.kind = .None
	app.dialog.request = 0
	app.diag.request = 0
	app.diag.loading = false
	// Dialog rows and their strings are only valid while the dialog is open. The row backing arrays use the ordinary
	// allocator rather than the dialog arena, so keeping them after close retains the largest dialog ever shown.
	delete(app.dialog.rows)
	app.dialog.rows = nil
	delete(app.dialog.problems)
	app.dialog.problems = nil
	store_reset(&app.dialog.store)
}

format_bytes :: proc(n: u64) -> string {
	switch {
	case n < 1024:
		return fmt.tprintf("%d B", n)
	case n >= 1 << 30:
		return fmt.tprintf("%.1f GB", f64(n) / f64(1 << 30))
	case n >= 1 << 20:
		return fmt.tprintf("%.1f MB", f64(n) / f64(1 << 20))
	}
	return fmt.tprintf("%.0f KB", f64(n) / 1024)
}

On_Launch :: enum {
	Keep_Open,
	Hide,
	Exit,
}

Instance_Sort :: enum {
	Name,
	Last_Played,
	Date_Created,
	Play_Time,
}

INSTANCE_SORT_LABELS := [Instance_Sort]string {
	.Name         = "Name",
	.Last_Played  = "Last played",
	.Date_Created = "Date created",
	.Play_Time    = "Play time",
}

INSTANCE_SORT_IDS := [Instance_Sort]string {
	.Name         = "name",
	.Last_Played  = "last_played",
	.Date_Created = "date_created",
	.Play_Time    = "play_time",
}

ON_LAUNCH_IDS := [On_Launch]string {
	.Keep_Open = "keep_open",
	.Hide      = "hide",
	.Exit      = "exit",
}

// A list of strings that are all freed together when the list is replaced.
Store :: struct {
	arena: vmem.Arena,
}

store_reset :: proc(s: ^Store) -> runtime.Allocator {
	vmem.arena_free_all(&s.arena)
	return vmem.arena_allocator(&s.arena)
}

store_allocator :: proc(s: ^Store) -> runtime.Allocator {
	return vmem.arena_allocator(&s.arena)
}

selected_instance :: proc() -> (Instance, bool) {
	if app.selected < len(app.instances) {
		return app.instances[app.selected], true
	}
	return {}, false
}

send :: proc(command: any) -> u64 {
	return core_send(&app.core, command)
}

// True (with a status explaining why) while an operation is running or the CurseForge download dialog is waiting.
// Starting another operation would replace `app.op`, and the blocked dialog belongs to the operation it was opened
// for, so whatever would start one checks this first.
op_busy :: proc(what: string) -> bool {
	if app.op.request == 0 && app.dialog.kind != .Blocked {return false}
	if app.dialog.kind == .Blocked || blocked_waiting() {
		set_status(concat({"Download the CurseForge files or cancel before ", what}), warning = true)
	} else {
		set_status(concat({app.op.label if app.op.label != "" else "Busy", ": wait for it to finish before ", what}), warning = true)
	}
	return true
}

op_start :: proc(request: u64, label: string, project := "") {
	replace(&app.op_label, label)
	app.op = {request = request, label = app.op_label}
	replace(&app.op_project, project)
	replace(&app.op_stage, "")
	replace(&app.error, "")
}

refresh_all :: proc() {
	send(struct {op: string} {"get_config"})
	send(struct {op: string} {"list_instances"})
	send(struct {op: string} {"list_accounts"})
	send(struct {op: string, snapshots: bool} {"list_versions", false})
}

request_content :: proc(instance: string) {
	replace(&app.content_for, instance)
	clear(&app.content)
	clear(&app.updates)
	app.updates_checked = false
	app.modpack_update.instance = ""
	app.modpack_checked = false
	replace(&app.modpack_for, "")
	send(struct {op, instance: string} {"list_content", instance})
}

search :: proc(instance: string, kind: string, offset: int) {
	query := strings.trim_space(strings.to_string(app.search_field.text))
	app.search_req = send(struct {
		op, query, kind: string,
		instance:        Maybe(string),
		offset:          int,
		source:          string,
	} {"search", query, kind, instance if instance != "" else nil, offset, BROWSE_SOURCE_IDS[app.browse_source]})
	replace(&app.search_key, browse_search_key(instance, kind))
	app.search_loading = true
	if offset == 0 {scroll_reset("results")}
}

// Starts browser/device Microsoft sign-in, optionally replacing the account that needs it.
start_microsoft_signin :: proc(account := "") {
	if !app.msa {
		replace(&app.error, "Microsoft sign-in isn't available in this build.")
		return
	}
	if app.msa_request != 0 {
		open_dialog(.Sign_In, "Sign in with Microsoft")
		return
	}
	replace(&app.error, "")
	app.msa_cancel = 0
	app.msa_request = send(struct {
		op:      string,
		account: Maybe(string),
	} {"login_microsoft", account if account != "" else nil})
	open_dialog(.Sign_In, "Sign in with Microsoft")
}

cancel_microsoft_signin :: proc() {
	if app.msa_request != 0 && app.msa_cancel == 0 {
		app.msa_cancel = send(struct {op: string, target: u64} {"cancel_login", app.msa_request})
	}
}

finish_microsoft_signin :: proc() {
	app.msa_request = 0
	app.msa_cancel = 0
	replace(&app.device_code, "")
	replace(&app.device_uri, "")
	replace(&app.login_url, "")
	replace(&app.login_paste_error, "")
	strings.builder_reset(&app.login_paste.text)
	app.login_paste_request = 0
	app.login_paste_accepted = false
	if app.dialog.kind == .Sign_In {close_dialog()}
}

// Sends the pasted redirect address to the waiting first-party sign-in. The core validates it and either
// accepts (ok event) or answers with the exact reason it couldn't be used, shown next to the field.
submit_login_paste :: proc() {
	if app.msa_request == 0 || app.login_paste_request != 0 || app.login_paste_accepted {return}
	text := strings.trim_space(strings.to_string(app.login_paste.text))
	if text == "" {
		replace(&app.login_paste_error, "Paste the browser page's address first; it appears once Microsoft sign-in finishes there.")
		return
	}
	replace(&app.login_paste_error, "")
	app.login_paste_request = send(struct {
		op:     string,
		target: u64,
		text:   string,
	} {"login_paste", app.msa_request, text})
}

handle_event :: proc(e: json.Object) {
	request := u64(jnum(e, "request"))
	kind := jstr(e, "type")
	perf_core_event(kind)
	switch kind {
	case "instances":
		first_load := len(app.instances) == 0 && app.pending_select == ""
		previous := app.instances[app.selected].id if app.selected < len(app.instances) else ""
		target := strings.clone(app.pending_select if app.pending_select != "" else previous, context.temp_allocator)
		replace(&app.pending_select, "")
		a := store_reset(&app.instances_store)
		clear(&app.instances)
		for v in jarr(e, "instances") {
			o := v.(json.Object) or_continue
			append(&app.instances, Instance {
				id = strings.clone(jstr(o, "id"), a),
				name = strings.clone(jstr(o, "name"), a),
				minecraft = strings.clone(jstr(o, "minecraft"), a),
				loader = strings.clone(jstr(o, "loader"), a),
				loader_version = strings.clone(jstr(o, "loader_version"), a),
				dir = strings.clone(jstr(o, "dir"), a),
				modpack = strings.clone(jstr(o, "modpack"), a),
				icon_url = strings.clone(jstr(o, "icon_url"), a),
				group = strings.clone(jstr(o, "group"), a),
				created = i64(jnum(o, "created")),
				last_played = i64(jnum(o, "last_played")),
				play_seconds = i64(jnum(o, "play_seconds")),
				sessions = int(jnum(o, "sessions")),
			})
		}
		app.selected = 0
		for inst, i in app.instances {
			if inst.id == target {app.selected = i}
		}
		// At startup, Home shows the instance played most recently.
		if first_load && len(app.instances) > 0 {app.selected = recent_instances()[0]}
		// A relaunch after an update reopens the instance page it was on.
		app.update.restore_instance = false
	case "instance_created":
		o := e["instance"].(json.Object) or_else nil
		app.tab = .Overview
		navigate(.Instance)
		replace(&app.pending_select, jstr(o, "id"))
		strings.builder_reset(&app.new_name.text)
		send(struct {op: string} {"list_instances"})
		if request == app.op.request {
			duplicating := app.op.label == "Duplicating instance"
			updated := app.op_project == "modpack-update"
			app.op.request = 0
			if updated {
				set_status(concat({"Updated ", jstr(o, "name")}))
				app.modpack_update.instance = ""
				app.modpack_checked = false
				replace(&app.content_for, "")
			} else {
				set_status(concat({"Duplicated as " if duplicating else "Created ", jstr(o, "name")}))
			}
		}
	case "import_candidates":
		if request != app.import_request {return}
		a := store_reset(&app.import_store)
		clear(&app.import_candidates)
		for v in jarr(e, "instances") {
			o := v.(json.Object) or_continue
			candidate := Import_Candidate {
				source = strings.clone(jstr(o, "source"), a),
				path = strings.clone(jstr(o, "path"), a),
				source_root = strings.clone(jstr(o, "source_root"), a),
				profile = strings.clone(jstr(o, "profile"), a),
				name = strings.clone(jstr(o, "name"), a),
				minecraft = strings.clone(jstr(o, "minecraft"), a),
				loader = strings.clone(jstr(o, "loader"), a),
				loader_version = strings.clone(jstr(o, "loader_version"), a),
				error = strings.clone(jstr(o, "error"), a),
				size = u64(jnum(o, "size")),
			}
			for w in jarr(o, "warnings") {
				append(&candidate.warnings, strings.clone(w.(json.String) or_else "", a))
			}
			for v in jarr(o, "external_links") {
				link := v.(json.Object) or_continue
				append(&candidate.external_links, Import_External_Link {
					path = strings.clone(jstr(link, "path"), a),
					target = strings.clone(jstr(link, "target"), a),
					size = u64(jnum(link, "size")),
					size_capped = jbool(link, "size_capped"),
					refused = jbool(link, "refused"),
				})
			}
			append(&app.import_candidates, candidate)
		}
		app.import_loading = false
		app.import_request = 0
	case "instances_imported":
		if request == app.op.request {
			app.op.request = 0
			count := len(jarr(e, "instances"))
			warnings := 0
			details := make([dynamic]string, context.temp_allocator)
			for v in jarr(e, "instances") {
				o := v.(json.Object) or_continue
				name := "Instance"
				if inst := o["instance"].(json.Object) or_else nil; inst != nil {
					if n := jstr(inst, "name"); n != "" {name = n}
				}
				texts := make([dynamic]string, context.temp_allocator)
				for w in jarr(o, "warnings") {
					append(&texts, w.(json.String) or_else "")
				}
				warnings += len(texts)
				for detail in import_warning_details(name, texts[:]) {
					append(&details, detail)
				}
			}
			errors := len(jarr(e, "errors"))
			if count > 0 {
				msg := fmt.tprintf("Imported %d instance%s", count, "s" if count != 1 else "")
				if warnings > 0 {msg = fmt.tprintf("%s with %d warning%s", msg, warnings, "s" if warnings != 1 else "")}
				set_status(msg)
			}
			for detail in details {queue_status(detail)}
			if errors > 0 {queue_status(fmt.tprintf("%d instance%s couldn't be imported", errors, "s" if errors != 1 else ""))}
			send(struct {op: string} {"list_instances"})
		}
	case "content":
		matched := request == app.op.request
		project := ""
		label := ""
		if matched {
			project = app.op_project
			label = app.op.label
			app.op.request = 0
			set_status("Content updated" if label == "Updating" else "Content installed")
		}
		if jstr(e, "instance") != app.content_for {
			return
		}
		if matched {
			if project == "" {
				skipped := jarr(e, "skipped_updates")
				if len(skipped) == 0 {
					clear(&app.updates)
				} else {
					for i := len(app.updates) - 1; i >= 0; i -= 1 {
						keep := false
						for v in skipped {
							if o := v.(json.Object) or_else nil; o != nil && jstr(o, "project_id") == app.updates[i].project_id {keep = true}
						}
						if !keep {ordered_remove(&app.updates, i)}
					}
				}
				for v in skipped {
					if o := v.(json.Object) or_else nil; o != nil {
						title, reason := jstr(o, "title"), jstr(o, "reason")
						if reason != "" {queue_status(concat({"Skipped ", title, ": ", reason}))}
					}
				}
				queue_update_warnings(e, "update_warnings")
			} else {
				remove := -1
				for u, i in app.updates {
					if u.project_id == project {remove = i}
				}
				if remove >= 0 {ordered_remove(&app.updates, remove)}
			}
		}
		a := store_reset(&app.content_store)
		clear(&app.content)
		for v in jarr(e, "entries") {
			o := v.(json.Object) or_continue
			requires := make([dynamic]string, a)
			for r in jarr(o, "requires") {
				if s, ok := r.(json.String); ok {append(&requires, strings.clone(s, a))}
			}
			append(&app.content, Content_Entry {
				file_name = strings.clone(jstr(o, "file_name"), a),
				kind = strings.clone(jstr(o, "kind"), a),
				title = strings.clone(jstr(o, "title"), a),
				version = strings.clone(jstr(o, "version"), a),
				project_id = strings.clone(jstr(o, "project_id"), a),
				icon_url = strings.clone(jstr(o, "icon_url"), a),
				enabled = jbool(o, "enabled"),
				dependency = jbool(o, "dependency"),
				duplicate_disabled = jbool(o, "duplicate_disabled"),
				source = strings.clone(jstr(o, "source"), a),
				requires = requires,
			})
		}
	case "local_content_installed":
		queue_status(concat({"Installed ", jstr(e, "title"), " as ", jstr(e, "kind")}))
	case "modpack_update":
		if request == app.op.request {app.op.request = 0}
		if jstr(e, "instance") == app.content_for || jstr(e, "instance") == app.modpack_update.instance || app.page == .Instance {
			app.modpack_checked = true
			replace(&app.modpack_for, jstr(e, "instance"))
			app.modpack_update.instance = ""
			clear(&app.modpack_update.changes)
			if u, has_update := e["update"].(json.Object); has_update {
				a := store_reset(&app.modpack_store)
				app.modpack_update.instance = strings.clone(jstr(e, "instance"), a)
				app.modpack_update.title = strings.clone(jstr(u, "title"), a)
				app.modpack_update.current_version = strings.clone(jstr(u, "current_version"), a)
				app.modpack_update.new_version_id = strings.clone(jstr(u, "new_version_id"), a)
				app.modpack_update.new_version_number = strings.clone(jstr(u, "new_version_number"), a)
				app.modpack_update.minecraft = strings.clone(jstr(u, "minecraft"), a)
				app.modpack_update.loader = strings.clone(jstr(u, "loader"), a)
				for v in jarr(u, "changes") {
					co := v.(json.Object) or_continue
					append(&app.modpack_update.changes, Modpack_Change{strings.clone(jstr(co, "action"), a), strings.clone(jstr(co, "path"), a)})
				}
			}
		}
	case "updates":
		if request == app.op.request {app.op.request = 0}
		if jstr(e, "instance") != app.content_for {
			return
		}
		// A source that couldn't be checked (CurseForge down, say) is a warning; the other source's updates still show.
		queue_update_warnings(e, "warnings")
		a := store_reset(&app.updates_store)
		clear(&app.updates)
		for v in jarr(e, "updates") {
			o := v.(json.Object) or_continue
			append(&app.updates, Update_Info {
				file_name = strings.clone(jstr(o, "file_name"), a),
				kind = strings.clone(jstr(o, "kind"), a),
				version = strings.clone(jstr(o, "new_version_number"), a),
				project_id = strings.clone(jstr(o, "project_id"), a),
				version_id = strings.clone(jstr(o, "new_version_id"), a),
			})
		}
		// With a source that couldn't be checked, "Up to date" would be wrong: keep offering to check again.
		app.updates_checked = len(jarr(e, "warnings")) == 0
	case "search_results":
		if request != app.search_req {
			return
		}
		a := store_allocator(&app.hits_store)
		if jnum(e, "offset") == 0 {
			a = store_reset(&app.hits_store)
			clear(&app.hits)
		}
		for v in jarr(e, "hits") {
			o := v.(json.Object) or_continue
			append(&app.hits, Hit {
				project_id = strings.clone(jstr(o, "project_id"), a),
				title = strings.clone(jstr(o, "title"), a),
				description = strings.clone(jstr(o, "description"), a),
				author = strings.clone(jstr(o, "author"), a),
				icon_url = strings.clone(jstr(o, "icon_url"), a),
				downloads = u64(jnum(o, "downloads")),
			})
		}
		app.hits_total = int(jnum(e, "total_hits"))
		app.search_loading = false
	case "instance_settings":
		on_instance_settings(e)
	case "java_info":
		on_java_info(e, request)
	case "java_install_info":
		on_java_install(e)
	case "java_requirement":
		on_java_requirement(e, request)
	case "logs":
		on_logs(e)
	case "log_chunk":
		on_log_chunk(e, request)
	case "diagnostics":
		on_diagnostics(e, request)
	case "diagnostics_saved":
		on_diagnostics_saved(e, request)
	case "diagnostics_issue_url":
		on_diagnostics_issue_url(e, request)
	case "saves":
		on_saves(e, request)
	case "servers":
		on_servers(e, request)
	case "skins":
		on_skins(e, request)
	case "skin_preview":
		on_skin_preview(e)
	case "thumbnail":
		on_thumbnail(e)
	case "world_backed_up":
		on_world_backed_up(e, request)
	case "world_restored":
		on_world_restored(e, request)
	case "loader_versions":
		on_loader_versions(e, request)
	case "image":
		on_image(request, int(jnum(e, "width")), int(jnum(e, "height")), jstr(e, "rgba"))
	case "icon":
		on_icon(jstr(e, "url"), int(jnum(e, "size")), jstr(e, "rgba"))
	case "project_versions":
		if request != app.dialog.request {
			return
		}
		a := store_allocator(&app.dialog.store)
		for v in jarr(e, "versions") {
			o := v.(json.Object) or_continue
			join :: proc(arr: json.Array, a: runtime.Allocator) -> string {
				parts := make([dynamic]string, context.temp_allocator)
				for x in arr {append(&parts, x.(json.String) or_else "")}
				return strings.join(parts[:], ", ", a)
			}
			append(&app.dialog.rows, Version_Row {
				id = strings.clone(jstr(o, "id"), a),
				number = strings.clone(jstr(o, "version_number"), a),
				kind = strings.clone(jstr(o, "version_type"), a),
				games = join(jarr(o, "game_versions"), a),
				loaders = join(jarr(o, "loaders"), a),
				date = strings.clone(jstr(o, "date_published")[:min(10, len(jstr(o, "date_published")))], a),
			})
		}
		app.dialog.loading = false
	case "instance_deleted":
		if request == app.op.request {app.op.request = 0}
		freed := e["freed"].(json.Object) or_else nil
		set_status(concat({"Deleted instance, freed ", format_bytes(u64(jnum(freed, "bytes")))}))
		replace(&app.content_for, "")
		app.selected = 0
		app.tab = .Overview
		if app.page == .Instance {go_back()}
		if app.page == .Instance {app.page = .Instances}
		send(struct {op: string} {"list_instances"})
	case "cleaned":
		if request == app.op.request {app.op.request = 0}
		freed := e["freed"].(json.Object) or_else nil
		replace(&app.clean_result, fmt.tprintf("Removed %d unused files, freed %s", u64(jnum(freed, "files")), format_bytes(u64(jnum(freed, "bytes")))))
	case "launcher_update":
		update_event(e, request)
	case "config":
		for id, mode in ON_LAUNCH_IDS {
			if id == jstr(e, "on_launch") {app.on_launch = mode}
		}
		set_themes_dir(jstr(e, "themes_dir"))
		replace(&app.root_dir, jstr(e, "root"))
		app.demo = jbool(e, "demo")
		app.curseforge = jbool(e, "curseforge")
		app.msa = jbool(e, "msa")
		app.check_updates = jbool(e, "check_updates")
		replace(&app.update.channel, jstr(e, "update_channel"))
		app.animation_ms = int(jnum(e, "animation_ms"))
		for id, mode in INSTANCE_SORT_IDS {
			if id == jstr(e, "instances_sort") {app.instances_sort = mode}
		}
		// The saved theme only applies at startup; later config events come from our own changes.
		if theme := jstr(e, "theme"); theme != "" && !app.config_loaded && theme != app.theme_file {
			apply_theme(strings.clone(theme, context.temp_allocator))
		}
		app.config_loaded = true
	case "accounts":
		a := store_reset(&app.accounts_store)
		clear(&app.accounts)
		for v in jarr(e, "accounts") {
			o := v.(json.Object) or_continue
			append(&app.accounts, Account {
				uuid = strings.clone(jstr(o, "uuid"), a),
				name = strings.clone(jstr(o, "name"), a),
				kind = strings.clone(jstr(o, "kind"), a),
				needs_reauth = jbool(o, "needs_reauth"),
				ownership_verified = jbool(o, "ownership_verified"),
			})
		}
		replace(&app.default_account, jstr(e, "default"))
		app.offline_allowed = jbool(e, "offline_allowed")
	case "account_added":
		if request == app.msa_request {finish_microsoft_signin()}
		strings.builder_reset(&app.offline_name.text)
		if o := e["account"].(json.Object) or_else nil; o != nil {set_status(concat({"Added account ", jstr(o, "name")}))}
		send(struct {op: string} {"list_accounts"})
	case "ok":
		if request == app.msa_cancel {app.msa_cancel = 0}
		if request != 0 && request == app.login_paste_request {
			// The core took the paste; the flow is exchanging tokens and the account arrives as its own event.
			app.login_paste_request = 0
			app.login_paste_accepted = true
			return
		}
		if request == app.op.request {
			app.op.request = 0
			set_status("Modpack exported")
		} else {
			send(struct {op: string} {"list_accounts"})
		}
	case "versions":
		a := store_reset(&app.versions_store)
		clear(&app.versions)
		for v in jarr(e, "versions") {
			o := v.(json.Object) or_continue
			append(&app.versions, strings.clone(jstr(o, "id"), a))
		}
		app.version_index = 0
	case "device_code":
		if request != app.msa_request {return}
		replace(&app.device_code, jstr(e, "user_code"))
		replace(&app.device_uri, jstr(e, "verification_uri"))
		if app.dialog.kind != .Sign_In {open_dialog(.Sign_In, "Sign in with Microsoft")}
	case "login_url":
		if request != app.msa_request {return}
		replace(&app.login_url, jstr(e, "url"))
		if app.dialog.kind != .Sign_In {open_dialog(.Sign_In, "Sign in with Microsoft")}
		// The paste is the next thing the user does; focus the field as the flow reaches it.
		ui.focus = id("field:Paste the page address here")
	case "progress":
		stage := jstr(e, "stage")
		done, total := u64(jnum(e, "done")), u64(jnum(e, "total"))
		if request == app.launch.request {
			replace(&app.launch.stage, stage)
			app.launch.done, app.launch.total = done, total
		} else if request == app.op.request {
			replace(&app.op_stage, stage)
			app.op.done, app.op.total = done, total
		}
	case "launch_check":
		from_check := request == app.launch.check_request
		from_launch := request == app.launch.request
		if !from_check && !from_launch {return}
		if from_check {app.launch.check_request = 0}
		if from_launch {app.launch.request = 0}
		rows := jarr(e, "problems")
		if len(rows) == 0 {
			if from_check {start_launch(false)}
			return
		}
		inst, _ := instance_by_id(jstr(e, "instance"))
		open_dialog(.Launch_Check, inst.name, inst.id)
		a := store_allocator(&app.dialog.store)
		for v in rows {
			o := v.(json.Object) or_continue
			action := o["action"].(json.Object) or_else nil
			append(&app.dialog.problems, Launch_Check_Problem {
				id = strings.clone(jstr(o, "id"), a),
				severity = strings.clone(jstr(o, "severity"), a),
				title = strings.clone(jstr(o, "title"), a),
				detail = strings.clone(jstr(o, "detail"), a),
				action = strings.clone(jstr(action, "type"), a),
				project_id = strings.clone(jstr(action, "project_id"), a),
				project = strings.clone(jstr(action, "name"), a),
			})
		}
	case "auth_required":
		if !jbool(e, "launched") && request == app.launch.request {app.launch.request = 0}
		if app.dialog.kind == .Sign_In && app.msa_request != 0 {
			set_status(concat({jstr(e, "name"), " needs Microsoft sign-in again"}), warning = true)
			return
		}
		if app.dialog.kind != .None {close_dialog()}
		open_dialog(.Reauth, jstr(e, "name"))
		a := store_allocator(&app.dialog.store)
		app.dialog.account = strings.clone(jstr(e, "account"), a)
		app.dialog.detail = strings.clone(jstr(e, "reason"), a)
		app.dialog.auth_launched = jbool(e, "launched")
	case "launched":
		t := e["timings"].(json.Object) or_else nil
		inst, _ := instance_by_id(app.launch.instance)
		set_status(fmt.tprintf("%s is running  ·  ready in %d ms", inst.name, u64(jnum(t, "prepare_ms")) + u64(jnum(t, "spawn_ms"))))
		app.launch.request = 0
		app.launch.running = true
		send(struct {op: string} {"list_instances"})
		// The game starts a fresh log; an open Logs tab follows it from the top.
		if app.logs.instance == app.launch.instance {
			app.logs.list_request = send(struct {op, instance: string} {"list_logs", app.logs.instance})
			app.logs.follow = true
			logs_read(0)
		}
		switch app.on_launch {
		case .Keep_Open:
		case .Hide:
			enter_game_mode()
		case .Exit:
			platform_exit()
		}
	case "game_exited":
		code := e["code"]
		if code != nil && jnum(e, "code") != 0 {
			inst, _ := instance_by_id(app.launch.instance)
			replace(&app.error, fmt.tprintf("%s stopped with an error (exit code %d).", inst.name if inst.name != "" else "The game", int(jnum(e, "code"))))
			replace(&app.error_log, app.launch.instance)
		} else {
			set_status("Game closed")
		}
		app.launch.running = false
		send(struct {op: string} {"list_instances"})
		// Pick up the last lines (and crash reports written at exit).
		if app.logs.instance == app.launch.instance {
			app.logs.list_request = send(struct {op, instance: string} {"list_logs", app.logs.instance})
			if app.logs.request == 0 {logs_read(app.logs.end)}
		}
		leave_game_mode()
	case "blocked_files":
		set_blocked_files(request, e)
	case "error":
		message := jstr(e, "message")
		if request == app.msa_request && jstr(e, "kind") == "cancelled" {
			finish_microsoft_signin()
			set_status("Microsoft sign-in cancelled")
			return
		}
		if request != 0 && request == app.login_paste_request {
			// A refused paste is not a sign-in failure: the flow keeps waiting and the field keeps the text.
			app.login_paste_request = 0
			replace(&app.login_paste_error, message)
			return
		}
		if request != 0 && request == app.blocked.request && strings.contains(message, "cancelled while waiting") {
			// The user cancelled on purpose: not an error, and nothing was installed.
			set_status("Cancelled. Nothing was installed.")
			if request == app.op.request {app.op.request = 0}
			app.blocked.request = 0
			app.blocked.cancel = 0
			app.blocked.hidden = false
			if app.dialog.kind == .Blocked {close_dialog()}
			return
		}
		replace(&app.error, message)
		replace(&app.error_log, "")
		if request == app.logs.request {app.logs.request = 0; app.logs.loaded = true}
		if request == app.saves.request {app.saves.request = 0; app.saves.loaded = true}
		if request == app.servers.request {app.servers.request = 0; app.servers.loaded = true}
		if request == app.saves.backup {app.saves.backup = 0; replace(&app.saves.backing, "")}
		if request == app.saves.restore {app.saves.restore = 0; replace(&app.saves.restoring, "")}
		if request == app.launch.request {app.launch.request = 0}
		if request == app.launch.check_request {app.launch.check_request = 0}
		if request == app.op.request {app.op.request = 0}
		if request == app.java_request {app.java_request = 0}
		if request == app.form.java_req {app.form.java_req = 0}
		if request == app.search_req {app.search_loading = false}
		if request == app.dialog.request {app.dialog.loading = false}
		if request == app.import_request {app.import_request = 0; app.import_loading = false}
		if request == app.diag.request {app.diag.request = 0; app.diag.loading = false}
		if request == app.diag.save_request {app.diag.save_request = 0; app.diag.saving = false}
		if request == app.diag.url_request {app.diag.url_request = 0; app.diag.opening = false}
		if request == app.form.request {app.form.saving = false}
		update_restart_failed(request)
		if request == app.msa_request {finish_microsoft_signin()}
		if app.game_mode {leave_game_mode()}
	}
}

// Each warning (a source whose updates couldn't be checked) gets its own toast.
queue_update_warnings :: proc(e: json.Object, field: string) {
	for v in jarr(e, field) {
		if text, ok := v.(json.String); ok && text != "" {queue_status(text, warning = true)}
	}
}
