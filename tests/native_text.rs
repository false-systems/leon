#[path = "../src/fonts.rs"]
mod fonts;

fn main() {
    let app = gpui::Application::headless();
    let text = app.text_system();
    fonts::load(&text);
    let names = text.all_font_names();
    for family in ["Geist", "Geist Mono"] {
        let id = text.resolve_font(&gpui::font(family));
        // GPUI's no-op backend accepts fonts but returns one box for every letter.
        // Compare ink bounds, not advances: the latter are equal for monospace.
        let width = |ch| {
            text.typographic_bounds(id, gpui::px(24.), ch)
                .unwrap()
                .size
                .width
        };
        assert!(width('W') > width('i'), "{family} has placeholder glyphs");
        assert!(names.iter().any(|name| name == family), "missing {family}");
    }
}
