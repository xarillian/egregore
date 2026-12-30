//! Checks the weights at which the bundled fonts are drawn, without the fonts of this machine.

use super::{DEFAULT_FONT, DEFAULT_UI_FONT, bundled_fonts};
use gpui::prelude::*;
use gpui::{
    Context, Font, FontStyle, FontWeight, HeadlessAppContext, PlatformTextSystem, TextSystem, Window, div, font, px,
    size,
};
use gpui_wgpu::CosmicTextSystem;
use std::sync::Arc;

const WEIGHTS: [FontWeight; 4] = [FontWeight::NORMAL, FontWeight::MEDIUM, FontWeight::SEMIBOLD, FontWeight::BOLD];

struct Sample(Font);

impl Render for Sample {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().bg(gpui::white()).text_color(gpui::black()).font(self.0.clone()).child("Nothing needs you 12")
    }
}

fn platform_with_the_bundled_fonts() -> Arc<CosmicTextSystem> {
    let platform = Arc::new(CosmicTextSystem::new_without_system_fonts(DEFAULT_FONT));
    platform.add_fonts(bundled_fonts()).unwrap();
    platform
}

fn paint(font: Font) -> image::RgbaImage {
    let platform = platform_with_the_bundled_fonts();
    let mut cx = HeadlessAppContext::with_platform(platform, Arc::new(()), gpui_platform::current_headless_renderer);
    let window = cx.open_window(size(px(320.), px(40.)), |_, cx| cx.new(|_| Sample(font))).unwrap();
    cx.update_window(window.into(), |_, window, cx| {
        let _ = window.draw(cx);
        window.render_to_image().unwrap()
    })
    .unwrap()
}

/// Returns how much black text covers the white background.
fn ink(image: &image::RgbaImage) -> u64 {
    image.pixels().map(|pixel| u64::from(255 - pixel[0])).sum()
}

#[test]
fn text_at_weight_600_looks_different_from_regular_text() {
    for family in [DEFAULT_UI_FONT, DEFAULT_FONT] {
        // Execute
        let regular = paint(font(family));
        let semibold = paint(Font { weight: FontWeight::SEMIBOLD, ..font(family) });

        // Assert
        assert!(ink(&regular) > 0, "{family} drew nothing");
        assert!(ink(&semibold) > ink(&regular), "{family} is no bolder at 600 than at 400");
    }
}

#[test]
fn the_bundled_fonts_have_a_face_for_each_weight_from_regular_to_bold() {
    // Setup
    let platform = platform_with_the_bundled_fonts();
    let faces = [font(DEFAULT_UI_FONT), font(DEFAULT_FONT), font(DEFAULT_FONT).italic()];

    for face in faces {
        for weight in WEIGHTS {
            // Execute
            let font_id = platform.font_id(&Font { weight, ..face.clone() }).unwrap();

            // Assert
            let found = platform.font_weight_and_style(font_id).unwrap();
            assert_eq!(found, (weight, face.style), "{} at {weight:?}", face.family);
        }
    }
}

#[test]
fn bold_and_italic_terminal_text_keeps_the_cell_width_of_regular_text() {
    // Setup
    let system = TextSystem::new(platform_with_the_bundled_fonts());
    let cell_width = |weight, style| {
        let font_id = system.resolve_font(&Font { weight, style, ..font(DEFAULT_FONT) });
        system.advance(font_id, px(14.), 'M').unwrap().width
    };
    let regular = cell_width(FontWeight::NORMAL, FontStyle::Normal);

    for style in [FontStyle::Normal, FontStyle::Italic] {
        for weight in WEIGHTS {
            // Execute
            let width = cell_width(weight, style);

            // Assert
            assert_eq!(width, regular, "{style:?} at {weight:?}");
        }
    }
}
