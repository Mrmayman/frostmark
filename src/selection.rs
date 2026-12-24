//! Text selection across the whole document.
//!
//! Every text is a [`SelectableRich`], and a [`SelectionArea`] around all of them
//! handles the events and knows what is selected. It reaches the texts with widget
//! operations, which visit them in document order, and gives each one its part of
//! the selection to draw. All of this stays inside the widget tree, so dragging
//! only redraws: the app's `view` is never rebuilt for it.

use std::any::Any;
use std::ops::Range;

use iced_core::time::{Duration, Instant};
use iced_core::widget::{Id, Operation, Tree, Widget, tree};
use iced_core::{
    Clipboard, Color, Element, Event, Layout, Length, Point, Rectangle, Shell, Size, Vector,
    clipboard, keyboard, layout, mouse, overlay, renderer, window,
};
use widget::Renderer;

mod block;
mod rich;

use block::{Block, TextPosition};
pub use rich::SelectableRich;

pub type FAutoScroll<M> = Box<dyn Fn(f32) -> M>;

/// A position in the whole area. The order of the fields makes positions
/// compare in reading order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Position {
    /// Index of the text, in document order
    block: usize,
    text: TextPosition,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Selection {
    /// Where the selection started
    anchor: Position,
    /// Where the mouse is now, which may be before `anchor`
    head: Position,
}

impl Selection {
    /// The part of the block at `index` that is selected, if any.
    /// `end` is the position after the block's last character.
    fn range_in(&self, index: usize, end: TextPosition) -> Option<Range<TextPosition>> {
        let first = self.anchor.min(self.head);
        let last = self.anchor.max(self.head);

        if index < first.block || index > last.block {
            return None;
        }

        let from = if index == first.block {
            first.text
        } else {
            TextPosition::START
        };
        let to = if index == last.block { last.text } else { end };

        // Empty lines in the middle count, or they would be missing when copying
        let is_middle = first.block < index && index < last.block;
        (from < to || is_middle).then_some(from..to)
    }
}

/// Calls a function with every [`Block`] in document order.
struct ForEachBlock<F> {
    index: usize,
    f: F,
}

impl<F: FnMut(usize, Rectangle, &mut Block) + Send> Operation for ForEachBlock<F> {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        operate(self);
    }

    fn custom(&mut self, _id: Option<&Id>, bounds: Rectangle, state: &mut dyn Any) {
        if let Some(block) = state.downcast_mut::<Block>() {
            (self.f)(self.index, bounds, block);
            self.index += 1;
        }
    }
}

/// Joins the selected text of every block: one line per block, except for
/// blocks that are side by side (e.g. table cells), which are separated by a space.
#[derive(Default)]
struct SelectedText {
    text: String,
    previous: Option<Rectangle>,
}

impl SelectedText {
    fn push(&mut self, bounds: Rectangle, block: &Block) {
        let Some(text) = block.selected_text() else {
            return;
        };

        if let Some(previous) = self.previous.replace(bounds) {
            // Lines right below each other may overlap a bit because of rounding
            let same_row = bounds.y + 1.0 < previous.y + previous.height
                && previous.y + 1.0 < bounds.y + bounds.height;
            if !same_row {
                self.text.push('\n');
            } else if !self.text.ends_with(' ') {
                // List markers already end with a space
                self.text.push(' ');
            }
        }
        self.text.push_str(&text);
    }
}

/// Lets the user select and copy every [`SelectableRich`] inside `content`.
pub struct SelectionArea<'a, Message, Theme> {
    content: Element<'a, Message, Theme, Renderer>,
    version: u64,
    color: Color,
    on_auto_scroll: Option<FAutoScroll<Message>>,
}

impl<'a, Message, Theme> SelectionArea<'a, Message, Theme> {
    /// - `version` identifies the document shown: the selection is dropped when it changes.
    /// - `on_auto_scroll` is called while a selection is dragged past the top or
    ///   bottom edge of the visible area, with the distance to scroll.
    pub fn new(
        content: Element<'a, Message, Theme, Renderer>,
        version: u64,
        color: Color,
        on_auto_scroll: Option<FAutoScroll<Message>>,
    ) -> Self {
        Self {
            content,
            version,
            color,
            on_auto_scroll,
        }
    }

    fn for_each_block(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        f: impl FnMut(usize, Rectangle, &mut Block) + Send,
    ) {
        self.content.as_widget_mut().operate(
            &mut tree.children[0],
            layout,
            renderer,
            &mut ForEachBlock { index: 0, f },
        );
    }

    /// The text position closest to `point`, or `None` if there is no text.
    fn position_at(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        point: Point,
    ) -> Option<Position> {
        let mut closest: Option<((f32, f32), Position)> = None;

        self.for_each_block(tree, layout, renderer, |index, bounds, block| {
            // Height first, so that pointing past the end of a short line picks that line
            let distance = (
                distance_outside(point.y, bounds.y, bounds.height).abs(),
                distance_outside(point.x, bounds.x, bounds.width).abs(),
            );

            if closest.is_none_or(|(best, _)| distance < best) {
                let text = block.hit(bounds, point);
                closest = Some((distance, Position { block: index, text }));
            }
        });

        closest.map(|(_, position)| position)
    }

    /// Changes the selection and tells every text which part of it to draw.
    fn select(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        shell: &mut Shell<'_, Message>,
        selection: Option<Selection>,
    ) {
        let state = tree.state.downcast_mut::<State>();
        if state.selection == selection {
            return;
        }
        state.selection = selection;

        let color = self.color;
        self.for_each_block(tree, layout, renderer, |index, _, block| {
            block.selected = selection
                .and_then(|selection| selection.range_in(index, block.end()))
                .map(|range| (range, color));
        });
        shell.request_redraw();
    }

    /// Extends the selection to the mouse, if it's being dragged.
    fn drag(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        shell: &mut Shell<'_, Message>,
    ) {
        let state = tree.state.downcast_ref::<State>();

        // Not the event's position: that one ignores how far we are scrolled
        if state.is_dragging
            && let Some(selection) = state.selection
            && let Some(point) = cursor.land().position()
            && let Some(head) = self.position_at(tree, layout, renderer, point)
        {
            let selection = Selection { head, ..selection };
            self.select(tree, layout, renderer, shell, Some(selection));
        }
    }

    /// A selection with all the text, or `None` if there isn't any.
    fn everything(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
    ) -> Option<Selection> {
        let mut end = None;
        self.for_each_block(tree, layout, renderer, |block, _, state| {
            end = Some(Position {
                block,
                text: state.end(),
            });
        });

        end.map(|head| Selection {
            anchor: Position {
                block: 0,
                text: TextPosition::START,
            },
            head,
        })
    }

    /// Selects the word around `position`.
    fn select_word(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        shell: &mut Shell<'_, Message>,
        position: Position,
    ) {
        let TextPosition { line, byte } = position.text;
        let mut word = byte..byte;
        self.for_each_block(tree, layout, renderer, |index, _, block| {
            if index == position.block {
                word = word_at(block.line(line), byte);
            }
        });

        let at = |byte| Position {
            text: TextPosition { line, byte },
            ..position
        };
        let selection = Selection {
            anchor: at(word.start),
            head: at(word.end),
        };
        self.select(tree, layout, renderer, shell, Some(selection));
    }
}

#[derive(Default)]
struct State {
    version: u64,
    selection: Option<Selection>,
    is_dragging: bool,
    is_focused: bool,
    last_click: Option<mouse::Click>,
    auto_scroll: AutoScroll,
}

impl<Message, Theme> Widget<Message, Theme, Renderer> for SelectionArea<'_, Message, Theme> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State {
            version: self.version,
            ..State::default()
        })
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        self.content
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        operation: &mut dyn Operation,
    ) {
        self.content
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        // The document changed, so the old positions mean nothing now
        let state = tree.state.downcast_mut::<State>();
        if state.version != self.version {
            state.version = self.version;
            state.is_dragging = false;
            self.select(tree, layout, renderer, shell, None);
        }

        // Links and checkboxes go first
        self.content.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );

        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                self.select(tree, layout, renderer, shell, None);

                let point = cursor
                    .position_over(layout.bounds())
                    .filter(|_| !shell.is_event_captured());

                let state = tree.state.downcast_mut::<State>();
                state.is_dragging = false;
                let Some(point) = point else {
                    state.is_focused = false;
                    return;
                };

                state.is_focused = true;

                let click = mouse::Click::new(point, mouse::Button::Left, state.last_click);
                state.last_click = Some(click);
                shell.capture_event();

                let Some(position) = self.position_at(tree, layout, renderer, point) else {
                    return;
                };

                if click.kind() == mouse::click::Kind::Double {
                    self.select_word(tree, layout, renderer, shell, position);
                } else {
                    tree.state.downcast_mut::<State>().is_dragging = true;
                    let selection = Selection {
                        anchor: position,
                        head: position,
                    };
                    self.select(tree, layout, renderer, shell, Some(selection));
                }
            }
            Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                self.drag(tree, layout, cursor, renderer, shell);

                // Auto-scroll starts on a redraw, even if the selection didn't change
                if tree.state.downcast_ref::<State>().is_dragging {
                    shell.request_redraw();
                }
            }
            Event::Window(window::Event::RedrawRequested(now)) => {
                // The text may have scrolled under a mouse that isn't moving
                self.drag(tree, layout, cursor, renderer, shell);

                let state = tree.state.downcast_mut::<State>();
                if let Some(on_auto_scroll) = &self.on_auto_scroll
                    && let Some(distance) = state.auto_scroll.step(
                        state.is_dragging,
                        layout.bounds(),
                        cursor,
                        viewport,
                        *now,
                        shell,
                    )
                {
                    shell.publish(on_auto_scroll(distance));
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                tree.state.downcast_mut::<State>().is_dragging = false;
            }
            Event::Keyboard(keyboard::Event::KeyPressed {
                key,
                physical_key,
                modifiers,
                ..
            }) if modifiers.command()
                && !shell.is_event_captured()
                && tree.state.downcast_ref::<State>().is_focused =>
            {
                match key.to_latin(*physical_key) {
                    Some('c') => {
                        let mut selected = SelectedText::default();
                        self.for_each_block(tree, layout, renderer, |_, bounds, block| {
                            selected.push(bounds, block);
                        });
                        if !selected.text.is_empty() {
                            clipboard.write(clipboard::Kind::Standard, selected.text);
                            shell.capture_event();
                        }
                    }
                    Some('a') => {
                        let all = self.everything(tree, layout, renderer);
                        self.select(tree, layout, renderer, shell, all);
                        shell.capture_event();
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        let interaction = self.content.as_widget().mouse_interaction(
            &tree.children[0],
            layout,
            cursor,
            viewport,
            renderer,
        );

        if interaction == mouse::Interaction::None && cursor.is_over(layout.bounds()) {
            mouse::Interaction::Text
        } else {
            interaction
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        self.content.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, Theme, Renderer>> {
        self.content.as_widget_mut().overlay(
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}

impl<'a, Message, Theme> From<SelectionArea<'a, Message, Theme>>
    for Element<'a, Message, Theme, Renderer>
where
    Message: 'a,
    Theme: 'a,
{
    fn from(area: SelectionArea<'a, Message, Theme>) -> Self {
        Element::new(area)
    }
}

/// Bytes of the word in `line` that contains or touches the position `byte`.
fn word_at(line: &str, byte: usize) -> Range<usize> {
    let is_word = |c: &char| c.is_alphanumeric() || *c == '_';
    let (before, after) = line.split_at_checked(byte).unwrap_or((line, ""));

    let left: usize = before
        .chars()
        .rev()
        .take_while(is_word)
        .map(char::len_utf8)
        .sum();
    let right: usize = after.chars().take_while(is_word).map(char::len_utf8).sum();

    before.len() - left..before.len() + right
}

/// Auto-scroll speed: points per second for each point the mouse is outside the visible area, so
/// moving it further away scrolls faster.
const AUTO_SCROLL_SPEED: f32 = 10.0;
/// Time between two steps.
const AUTO_SCROLL_INTERVAL: Duration = Duration::from_millis(16);

#[derive(Debug, Default)]
struct AutoScroll {
    last_step: Option<Instant>,
}

impl AutoScroll {
    /// Call this on every redraw. If the mouse is above or below `viewport` and
    /// there is something left to scroll, returns the distance to scroll now and
    /// asks for another redraw to take the next step.
    fn step<Message>(
        &mut self,
        is_dragging: bool,
        bounds: Rectangle,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        now: Instant,
        shell: &mut Shell<'_, Message>,
    ) -> Option<f32> {
        let last_step = self.last_step.take();
        if !is_dragging {
            return None;
        }

        let point = cursor.land().position()?;
        let outside = distance_outside(point.y, viewport.y, viewport.height);
        // How much is left to scroll in each direction
        let up = (viewport.y - bounds.y).max(0.0);
        let down = (bounds.y + bounds.height - viewport.y - viewport.height).max(0.0);
        if (outside <= 0.0 || down < 1.0) && (outside >= 0.0 || up < 1.0) {
            return None;
        }

        // A late redraw shouldn't make the text jump
        let elapsed = last_step.map_or(AUTO_SCROLL_INTERVAL, |last| {
            now.saturating_duration_since(last)
                .min(AUTO_SCROLL_INTERVAL * 3)
        });

        self.last_step = Some(now);
        shell.request_redraw_at(now + AUTO_SCROLL_INTERVAL);
        Some((outside * AUTO_SCROLL_SPEED * elapsed.as_secs_f32()).clamp(-up, down))
    }
}

/// How far `value` is from the segment that starts at `start`: negative before
/// it, positive after it and 0 inside.
fn distance_outside(value: f32, start: f32, length: f32) -> f32 {
    (value - start).min(0.0) + (value - start - length).max(0.0)
}
