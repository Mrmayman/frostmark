use iced_core::text::{self, Paragraph as _};
use iced_core::widget::text::{self as widget_text, Catalog};
use iced_core::widget::{Operation, Tree, Widget, tree};
use iced_core::{
    Clipboard, Color, Element, Event, Font, Layout, Length, Padding, Point, Rectangle,
    Renderer as _, Shell, Size, Vector, layout, mouse, renderer,
};
use widget::{Renderer, text_editor};

use super::block::{Block, baseline};

type Span<'a, Link> = text::Span<'a, Link, Font>;

/// Rich text whose links publish a `Message` when clicked.
///
/// Adapted from [`widget::text::Rich`]. It only draws the selection: which part is
/// selected is decided by the [`SelectionArea`](super::SelectionArea) around it, so
/// that a selection can span several texts.
pub struct SelectableRich<'a, Message: Clone + 'static, Theme> {
    spans: Vec<Span<'a, Message>>,
    width: Length,
    padding: Padding,
    /// Draws a box around the text
    decoration: Option<fn(&Theme) -> text_editor::Style>,
    hovered_link: Option<usize>,
}

impl<'a, Message: Clone + 'static, Theme> SelectableRich<'a, Message, Theme> {
    pub fn new(spans: Vec<Span<'a, Message>>) -> Self {
        Self {
            spans,
            width: Length::Shrink,
            padding: Padding::ZERO,
            decoration: None,
            hovered_link: None,
        }
    }

    /// Shows the text like a [`widget::TextEditor`], for code blocks.
    pub fn code_block(mut self) -> Self
    where
        Theme: text_editor::Catalog,
    {
        self.width = Length::Fill;
        self.padding = Padding::new(5.0);
        self.decoration = Some(|theme| {
            let class = <Theme as text_editor::Catalog>::default();
            text_editor::Catalog::style(theme, &class, text_editor::Status::Active)
        });
        self
    }

    /// The link under the mouse, if any.
    fn link_at(&self, block: &Block, bounds: Rectangle, cursor: mouse::Cursor) -> Option<usize> {
        let position = cursor.position_in(bounds)?;
        let span = block.paragraph.hit_span(position)?;

        self.spans.get(span)?.link.is_some().then_some(span)
    }
}

struct State<Link> {
    spans: Vec<Span<'static, Link>>,
    span_pressed: Option<usize>,
    block: Block,
}

impl<Message, Theme> Widget<Message, Theme, Renderer> for SelectableRich<'_, Message, Theme>
where
    Message: Clone + 'static,
    Theme: Catalog,
{
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State<Message>>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::<Message> {
            spans: Vec::new(),
            span_pressed: None,
            block: Block::default(),
        })
    }

    fn size(&self) -> Size<Length> {
        Size::new(self.width, Length::Shrink)
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let state = tree.state.downcast_mut::<State<Message>>();
        let limits = limits.shrink(self.padding);

        let text = layout::sized(&limits, self.width, Length::Shrink, |limits| {
            let bounds = limits.max();

            let is_same = state.spans == self.spans;
            if !is_same || !state.block.resize(renderer, bounds) {
                state.block.set_spans(renderer, &self.spans, bounds);
                state.spans = self.spans.iter().cloned().map(Span::to_static).collect();
            }

            state.block.paragraph.min_bounds()
        });

        layout::Node::new(text.size().expand(self.padding))
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        _renderer: &Renderer,
        operation: &mut dyn Operation,
    ) {
        let state = tree.state.downcast_mut::<State<Message>>();
        operation.custom(None, layout.bounds().shrink(self.padding), &mut state.block);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_mut::<State<Message>>();

        let hovered_link = self.link_at(&state.block, layout.bounds().shrink(self.padding), cursor);
        if self.hovered_link != hovered_link {
            self.hovered_link = hovered_link;
            shell.request_redraw();
        }

        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                if hovered_link.is_some() {
                    state.span_pressed = hovered_link;
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                let pressed = state.span_pressed.take();

                if pressed.is_some()
                    && pressed == hovered_link
                    && let Some(link) = pressed.and_then(|span| self.spans[span].link.clone())
                {
                    shell.publish(link);
                }
            }
            _ => {}
        }
    }

    fn mouse_interaction(
        &self,
        _tree: &Tree,
        _layout: Layout<'_>,
        _cursor: mouse::Cursor,
        _viewport: &Rectangle,
        _renderer: &Renderer,
    ) -> mouse::Interaction {
        if self.hovered_link.is_some() {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::None
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        defaults: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        if !layout.bounds().intersects(viewport) {
            return;
        }
        let bounds = layout.bounds().shrink(self.padding);

        let block = &tree.state.downcast_ref::<State<Message>>().block;
        let offset = bounds.position() - Point::ORIGIN;
        let mut style = Catalog::style(theme, &<Theme as Catalog>::default());

        if let Some(decoration) = self.decoration {
            let decoration = decoration(theme);
            style.color = Some(decoration.value);
            renderer.fill_quad(
                renderer::Quad {
                    bounds: layout.bounds(),
                    border: decoration.border,
                    ..Default::default()
                },
                decoration.background,
            );
        }

        // Backgrounds of highlighted text (`<mark>`)
        for (index, span) in self.spans.iter().enumerate() {
            if let Some(highlight) = span.highlight {
                for region in block.paragraph.span_bounds(index) {
                    renderer.fill_quad(
                        renderer::Quad {
                            bounds: region + offset,
                            border: highlight.border,
                            ..Default::default()
                        },
                        highlight.background,
                    );
                }
            }
        }

        block.draw_selection(renderer, bounds);

        // Underlines and strikethroughs
        for (index, span) in self.spans.iter().enumerate() {
            let underline = span.underline || self.hovered_link == Some(index);
            if !underline && !span.strikethrough {
                continue;
            }

            let size = span.size.unwrap_or(block.paragraph.size());
            let color: Color = span.color.or(style.color).unwrap_or(defaults.text_color);
            let baseline = baseline(size, span.line_height.unwrap_or_default());

            for region in block.paragraph.span_bounds(index) {
                let mut line = |y: f32| {
                    let position = region.position() + offset + Vector::new(0.0, y);
                    renderer.fill_quad(
                        renderer::Quad {
                            bounds: Rectangle::new(position, Size::new(region.width, 1.0)),
                            ..Default::default()
                        },
                        color,
                    );
                };

                if underline {
                    line(baseline - size.0 * 0.08);
                }
                if span.strikethrough {
                    line(baseline - size.0 / 2.0);
                }
            }
        }

        widget_text::draw(
            renderer,
            defaults,
            bounds,
            &block.paragraph,
            style,
            viewport,
        );
    }
}

impl<'a, Message, Theme> From<SelectableRich<'a, Message, Theme>>
    for Element<'a, Message, Theme, Renderer>
where
    Message: Clone + 'static,
    Theme: Catalog + 'a,
{
    fn from(text: SelectableRich<'a, Message, Theme>) -> Self {
        Element::new(text)
    }
}
