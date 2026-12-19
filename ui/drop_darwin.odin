package ferro_ui

// File drops on macOS: the view registers for the legacy filenames pasteboard type (still what
// Finder puts down for document drags and the simplest readback) and draggingEntered/performDragOperation
// (installed in main_darwin.odin) route here. Everything ends in the shared handle_drop_paths.

import ObjC "core:sys/darwin/ObjectiveC"
import NS "vendor:darwin/AppKit"

perform_file_drop :: proc(sender: ObjC.id) -> bool {
	pool := NS.AutoreleasePool.alloc()->init()
	defer pool->drain()
	info := cast(^NS.DraggingInfo)sender
	pasteboard := info->draggingPasteboard()
	if pasteboard == nil {
		return false
	}
	list := pasteboard->propertyListForType(NS.AT("NSFilenamesPboardType"))
	if list == nil {
		return false
	}
	array := cast(^NS.Array)list
	count := array->count()
	if count == 0 {
		return false
	}
	paths := make([dynamic]string, context.temp_allocator)
	for i in 0 ..< count {
		item := cast(^NS.String)array->objectAtIndex(i)
		if item != nil {
			append(&paths, item->odinString())
		}
	}
	if len(paths) == 0 {
		return false
	}
	handle_drop_paths(paths[:])
	return true
}
