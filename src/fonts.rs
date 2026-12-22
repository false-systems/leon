use std::borrow::Cow;

pub fn load(text: &gpui::TextSystem) {
    text.add_fonts(vec![
        Cow::Borrowed(include_bytes!("../fonts/Geist.ttf")),
        Cow::Borrowed(include_bytes!("../fonts/GeistMono.ttf")),
    ])
    .expect("embedded Geist fonts");
}
