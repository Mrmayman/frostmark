use std::ops::Range;

use iced_core::text::{Alignment, LineHeight, Paragraph as _, Renderer as _, Shaping, Wrapping};
use iced_core::{
    Color, Font, Pixels, Point, Rectangle, Renderer as _, Size, Text, alignment, renderer, text,
};
use widget::{
    Renderer,
    graphics::text::{Paragraph as GraphicsParagraph, cosmic_text},
};

type Paragraph = <Renderer as text::Renderer>::Paragraph;

/// Access to the lines of a paragraph, which `iced`'s own trait doesn't give.
trait Lines {
    fn buffer(&self) -> Option<&cosmic_text::Buffer>;
}

impl Lines for GraphicsParagraph {
    fn buffer(&self) -> Option<&cosmic_text::Buffer> {
        Some(self.buffer())
    }
}

/// The null renderer, used when `iced` has no renderer feature enabled.
impl Lines for () {
    fn buffer(&self) -> Option<&cosmic_text::Buffer> {
        None
    }
}

/// A position inside one text. Lines are the ones in the source: wrapping
/// doesn't create new ones, but a line break does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct TextPosition {
    pub line: usize,
    pub byte: usize,
}

impl TextPosition {
    pub const START: Self = Self { line: 0, byte: 0 };
}

/// A text that can show a selection.
#[derive(Default)]
pub struct Block {
    pub paragraph: Paragraph,
    /// Selected part and the color to draw it with
    pub selected: Option<(Range<TextPosition>, Color)>,
}

impl Block {
    /// Replaces the text. Shaping it is expensive, so when the text is still
    /// the same use [`Self::resize`] instead.
    pub fn set_spans<Link>(
        &mut self,
        renderer: &Renderer,
        spans: &[text::Span<'_, Link, Font>],
        bounds: Size,
    ) {
        let settings = settings(renderer, bounds);
        self.paragraph = Paragraph::with_spans(settings.with_content(spans));
    }

    /// Adapts the text to new bounds, if they changed. Returns `false` if that
    /// isn't enough and the text has to be set again.
    pub fn resize(&mut self, renderer: &Renderer, bounds: Size) -> bool {
        match self.paragraph.compare(settings(renderer, bounds)) {
            text::Difference::None => true,
            text::Difference::Bounds => {
                self.paragraph.resize(bounds);
                true
            }
            text::Difference::Shape => false,
        }
    }

    /// Draws the background of the selected text.
    pub fn draw_selection(&self, renderer: &mut Renderer, bounds: Rectangle) {
        let (Some((Range { start, end }, color)), Some(buffer)) =
            (&self.selected, Lines::buffer(&self.paragraph))
        else {
            return;
        };
        let offset = bounds.position() - Point::ORIGIN;
        let from = cosmic_text::Cursor::new(start.line, start.byte);
        let to = cosmic_text::Cursor::new(end.line, end.byte);

        for run in buffer.layout_runs() {
            if !(start.line..=end.line).contains(&run.line_i) {
                continue;
            }
            if let Some((x, width)) = run.highlight(from, to) {
                let region = Rectangle {
                    x,
                    y: run.line_top,
                    width,
                    height: run.line_height,
                };
                renderer.fill_quad(
                    renderer::Quad {
                        bounds: region + offset,
                        ..Default::default()
                    },
                    *color,
                );
            }
        }
    }

    pub fn selected_text(&self) -> Option<String> {
        let (Range { start, end }, _) = self.selected.as_ref()?;
        let last_line = end.line.min(self.end().line);

        let lines: Vec<&str> = (start.line..=last_line)
            .filter_map(|index| {
                let line = self.line(index);
                let from = if index == start.line { start.byte } else { 0 };
                let to = if index == end.line {
                    end.byte
                } else {
                    line.len()
                };
                line.get(from..to)
            })
            .collect();

        Some(lines.join("\n"))
    }

    pub fn line(&self, index: usize) -> &str {
        Lines::buffer(&self.paragraph)
            .and_then(|buffer| buffer.lines.get(index))
            .map_or("", |line| line.text())
    }

    /// The position after the last character.
    pub fn end(&self) -> TextPosition {
        let lines = Lines::buffer(&self.paragraph).map_or(0, |buffer| buffer.lines.len());
        let line = lines.saturating_sub(1);
        TextPosition {
            line,
            byte: self.line(line).len(),
        }
    }

    /// The text position closest to `point`.
    pub fn hit(&self, bounds: Rectangle, point: Point) -> TextPosition {
        // `Paragraph::hit_test` doesn't say which line was hit, the buffer does
        Lines::buffer(&self.paragraph)
            .and_then(|buffer| buffer.hit(point.x - bounds.x, point.y - bounds.y))
            .map_or(TextPosition::START, |cursor| TextPosition {
                line: cursor.line,
                byte: cursor.index,
            })
    }
}

/// How every selectable text is laid out.
fn settings(renderer: &Renderer, bounds: Size) -> Text<(), Font> {
    Text {
        content: (),
        bounds,
        size: renderer.default_size(),
        line_height: LineHeight::default(),
        font: renderer.default_font(),
        align_x: Alignment::Default,
        align_y: alignment::Vertical::Top,
        shaping: Shaping::Advanced,
        wrapping: Wrapping::default(),
    }
}

/// Distance from the top of a line to its baseline.
pub fn baseline(size: Pixels, line_height: LineHeight) -> f32 {
    size.0 + (line_height.to_absolute(size).0 - size.0) / 2.0
}
