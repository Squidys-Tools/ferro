package ferro_ui

// Panel animations: page/tab changes and dialogs fade and slide in over `app.animation_ms` (0 = instant, the
// default). Windows' "show animations" setting off disables them too.

import "core:fmt"
import "core:time"
import win "core:sys/windows"

Transition :: struct {
	key:         string,
	start:       time.Tick,
	dialog:      Dialog_Kind,
	dialog_from: time.Tick,
}

motion_allowed :: proc() -> bool {
	enabled: win.BOOL = true
	win.SystemParametersInfoW(0x1042, 0, &enabled, 0) // SPI_GETCLIENTAREAANIMATION
	return bool(enabled)
}

// 0 -> 1 with an ease-out curve; keeps the window redrawing until it reaches 1.
progress_since :: proc(start: time.Tick) -> f32 {
	if app.animation_ms <= 0 || !app.motion {
		return 1
	}
	t := f32(time.duration_milliseconds(time.tick_since(start))) / f32(app.animation_ms)
	if t >= 1 {
		return 1
	}
	app.dirty = true
	u := 1 - t
	return 1 - u * u * u
}

// Starts a transition whenever the page, tab or selected instance changes; returns the current progress.
page_transition :: proc() -> f32 {
	key := fmt.tprintf("%v|%v|%d", app.page, app.tab, app.selected)
	if key != app.transition.key {
		replace(&app.transition.key, key)
		app.transition.start = time.tick_now()
	}
	return progress_since(app.transition.start)
}

dialog_transition :: proc() -> f32 {
	if app.dialog.kind != app.transition.dialog {
		app.transition.dialog = app.dialog.kind
		app.transition.dialog_from = time.tick_now()
	}
	return progress_since(app.transition.dialog_from)
}
