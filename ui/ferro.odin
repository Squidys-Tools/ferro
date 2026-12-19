package ferro_ui

// Bridge to the Rust core (ferro.dll / libferro.dylib, CORE_LIBRARY per platform).
// Commands go out as JSON, events come back as JSON.

import "core:dynlib"
import "core:encoding/json"
import "core:strings"

Ferro_API :: struct {
	create:      proc "c" (root: cstring, err: ^cstring) -> rawptr,
	destroy:     proc "c" (k: rawptr),
	send:        proc "c" (k: rawptr, json: cstring) -> u64,
	poll:        proc "c" (k: rawptr) -> cstring,
	free_string: proc "c" (s: cstring),
	wait_handle: proc "c" (k: rawptr) -> rawptr, // Win32 event handle on Windows, pipe read-end fd (cast) on macOS
	version:     proc "c" () -> cstring,
	__handle:    dynlib.Library,
}

Core :: struct {
	api:    Ferro_API,
	handle: rawptr,
	wait:   rawptr,
}

core_open :: proc(c: ^Core) -> (err: string, ok: bool) {
	if _, loaded := dynlib.initialize_symbols(&c.api, CORE_LIBRARY, "ferro_"); !loaded {
		return concat({"could not load ", CORE_LIBRARY, " (build it with `cargo build --release -p ferro-ffi`)"}), false
	}
	cerr: cstring
	c.handle = c.api.create(nil, &cerr)
	if c.handle == nil {
		msg := strings.clone_from_cstring(cerr) if cerr != nil else "ferro core failed to start"
		if cerr != nil {c.api.free_string(cerr)}
		return msg, false
	}
	c.wait = c.api.wait_handle(c.handle)
	return "", true
}

core_close :: proc(c: ^Core) {
	if c.handle != nil {
		c.api.destroy(c.handle)
		c.handle = nil
	}
}

// Sends any struct with an `op` field; returns the request id (0 if the core is not running).
core_send :: proc(c: ^Core, command: any) -> u64 {
	if c.handle == nil {
		return 0
	}
	data, err := json.marshal(command, allocator = context.temp_allocator)
	if err != nil {
		return 0
	}
	return c.api.send(c.handle, strings.clone_to_cstring(string(data), context.temp_allocator))
}

// Next event as a parsed JSON object (temp-allocated), or ok = false when the queue is empty.
core_poll :: proc(c: ^Core) -> (event: json.Object, ok: bool) {
	if c.handle == nil {
		return
	}
	raw := c.api.poll(c.handle)
	if raw == nil {
		return
	}
	defer c.api.free_string(raw)
	value, err := json.parse_string(string(raw), allocator = context.temp_allocator)
	if err != nil {
		return
	}
	return value.(json.Object) or_return, true
}

jstr :: proc(o: json.Object, key: string) -> string {
	return o[key].(json.String) or_else ""
}

jnum :: proc(o: json.Object, key: string) -> f64 {
	#partial switch v in o[key] {
	case json.Integer:
		return f64(v)
	case json.Float:
		return v
	}
	return 0
}

jbool :: proc(o: json.Object, key: string) -> bool {
	return o[key].(json.Boolean) or_else false
}

jarr :: proc(o: json.Object, key: string) -> json.Array {
	return o[key].(json.Array) or_else nil
}
