package ferro_ui

// Home: the selected instance large over the `hero` slot, ready to launch, and a row of recently played
// instances underneath. Picking a card makes it the one on top.

import "core:slice"

// Instance indices, most recently played first (never-played ones keep their alphabetical order).
recent_instances :: proc() -> []int {
	order := make([]int, len(app.instances), context.temp_allocator)
	for &v, i in order {v = i}
	slice.stable_sort_by(order, proc(a, b: int) -> bool {
		return app.instances[a].last_played > app.instances[b].last_played
	})
	return order
}

page_home :: proc(r: Rect, W, H: f32) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	c := &t.colors
	inst, ok := selected_instance()
	x := r.x + 12 * s

	cards_h := clamp(H * 0.24, 130 * s, 190 * s)
	cards_y := r.y + r.h - cards_h
	if !ok {
		cards_y = r.y + r.h
	}

	// Hero text, bottom-aligned above the cards.
	row_y := cards_y - 48 * s - 40 * s
	if !ok {
		row_y = r.y + r.h * 0.55
		y := row_y - fonts.hero.height - fonts.body.height - 40 * s
		draw_text(g, &fonts.hero, "Welcome to ferro", x, y, slot_text(.Page_Title))
		muted("Create an instance, or install a modpack, to get started.", x, y + fonts.hero.height + 12 * s)
		if button(g, fonts, t, "New instance", {x, row_y, 160 * s, 42 * s}, .Primary, icon = Icon.Add) {open_new_instance()}
		if button(g, fonts, t, "Browse modpacks", {x + 172 * s, row_y, 180 * s, 42 * s}) {open_browse(3)}
		return
	}

	stats := concat({"Last played ", format_last_played(inst.last_played), "  ·  ", format_playtime(inst.play_seconds), " played"})
	if inst.last_played == 0 {stats = "Not played yet"}
	sub_y := row_y - 16 * s - fonts.body.height
	muted(fit_text(&fonts.body, stats, r.w * 0.6), x, sub_y)
	draw_text(g, &fonts.strong, instance_detail(inst), x, sub_y - fonts.strong.height - 6 * s, c.text_muted)
	title_y := sub_y - fonts.strong.height - 10 * s - fonts.hero.height
	draw_text(g, &fonts.hero, fit_text(&fonts.hero, inst.name, r.w * 0.8), x, title_y, slot_text(.Page_Title))

	label := launch_label(inst)
	if button(g, fonts, t, label, {x, row_y, 150 * s, 42 * s}, .Primary, "home", Icon.Play if label == "Launch" else nil) && label == "Launch" {
		launch_instance(inst)
	}
	if icon_button(.Sliders, {x + 160 * s, row_y, 42 * s, 42 * s}, "home-open") {open_instance(app.selected)}
	if icon_button(.Folder, {x + 210 * s, row_y, 42 * s, 42 * s}, "home-folder") {open_path(inst.dir)}

	// Recently played, plus a tile that opens the full list.
	gap := 16 * s
	all_w := 96 * s
	card_w := (r.w - all_w - gap * 3) / 3
	recent := recent_instances()
	for index, n in recent[:min(3, len(recent))] {
		card := Rect{r.x + f32(n) * (card_w + gap), cards_y, card_w, cards_h}
		it := app.instances[index]
		clicked, hovered, _ := interact(id(concat({"recent:", it.id})), card)
		slot: Slot = .Card_Selected if index == app.selected else (.Card_Hover if hovered else .Card)
		instance_cover(it, card, slot)
		draw_text(g, &fonts.title, fit_text(&fonts.title, it.name, card.w - 32 * s), card.x + 18 * s, card.y + card.h - 18 * s - fonts.body.height - fonts.title.height - 2 * s, c.text)
		muted(instance_detail(it), card.x + 18 * s, card.y + card.h - 16 * s - fonts.body.height)
		if clicked {
			if ui.double {open_instance(index)} else {app.selected = index}
		}
	}
	all := Rect{r.x + r.w - all_w, cards_y, all_w, cards_h}
	clicked, hovered, _ := interact(id("recent:all"), all)
	draw_slot(g, .Card_Hover if hovered else .Card, all)
	glyph(g, .Grid, all.x + all.w / 2, all.y + all.h / 2 - 10 * s, c.text)
	label_w := text_width(&fonts.body, "All")
	muted("All", all.x + (all.w - label_w) / 2, all.y + all.h / 2 + 12 * s)
	if clicked {navigate(.Instances)}
}
