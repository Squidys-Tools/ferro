package ferro_ui

// Files dropped onto the window. A modpack archive starts the New instance import flow; `.jar`/`.zip` files go
// into the open instance, where the core decides whether they are mods, resource packs or shader packs.

import "core:os"
import "core:strings"

// The verification harness can't fake WM_DROPFILES cross-process (the HGLOBAL belongs to the sender), so it
// writes one path per line here and posts DROP_TEST_MESSAGE. Both routes end in handle_drop_paths.
run_drop_test_hook :: proc() {
	list := os.get_env("FERRO_TEST_DROP_FILE", context.temp_allocator)
	if list == "" {return}
	data, err := os.read_entire_file(list, context.temp_allocator)
	if err != nil {return}
	lines := strings.split(string(data), "\n", context.temp_allocator)
	paths := make([dynamic]string, context.temp_allocator)
	for line in lines {
		path := strings.trim_space(line)
		if path != "" {append(&paths, path)}
	}
	handle_drop_paths(paths[:])
}

handle_drop_paths :: proc(paths: []string) {
	// Every drop that installs something starts an operation (and a modpack opens the New instance dialog), which
	// would take over a running one and close the CurseForge download dialog while its files are still awaited.
	if len(paths) > 0 && op_busy("dropping files") {
		app.dirty = true
		return
	}
	for path in paths {
		ext := strings.to_lower(strings.trim_prefix(file_ext(path), "."), context.temp_allocator)
		// Outside an instance a .zip can only be a modpack (a CurseForge export); on an instance page it is content.
		if ext == "mrpack" || (ext == "zip" && app.page != .Instance) {
			// Same flow as New instance -> Import, pre-filled with the dropped file.
			open_new_instance()
			app.new_type = .Import
			replace(&app.import_path, path)
			new_instance_next()
			continue
		}
		if ext == "png" {
			if app.page == .Settings && app.section == .Skins {
				import_skin_file(path)
			} else {
				set_status(concat({"Open Settings > Skins before dropping ", file_name(path)}))
			}
			continue
		}
		if ext != "jar" && ext != "zip" {
			set_status(concat({"Can't install ", file_name(path), ": drop a .mrpack, .jar or .zip"}))
			continue
		}
		if app.page != .Instance {
			set_status(concat({"Open an instance before dropping ", file_name(path)}))
			continue
		}
		inst, ok := selected_instance()
		if !ok {
			set_status("Open an instance before dropping content")
			continue
		}
		op_start(send(struct {op, instance, path: string} {"install_local_content", inst.id, path}), concat({"Installing ", file_name(path)}))
	}
	app.dirty = true
}

file_ext :: proc(path: string) -> string {
	name := file_name(path)
	if i := strings.last_index(name, "."); i >= 0 {return name[i + 1:]}
	return ""
}

file_name :: proc(path: string) -> string {
	path := strings.trim_suffix(path, "\\")
	if i := strings.last_index_any(path, "\\/"); i >= 0 {return path[i + 1:]}
	return path
}
