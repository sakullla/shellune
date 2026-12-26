//! A thin, draggable scrollbar for any scrolling container that tracks a
//! [`ScrollHandle`].
//!
//! GPUI scrolls a container by wheel and touchpad but draws nothing that says how long
//! the content is or where the view sits in it, and a mouse without a wheel had no
//! way to move at all. This element reads the handle the container already tracks -
//! its bounds, offset and maximum offset are written while the container is laid out -
//! and paints a proportional thumb along its right edge:
//!
//! - It is drawn only while there is something to scroll.
//! - Pointing at the strip widens the thumb; pressing on the thumb drags it, pressing
//!   beside it moves the view there and keeps dragging from that point.
//! - It reuses the ink the terminal's scrollback thumb uses, so every scrollbar in the
//!   window reads as the same control.
//!
//! The bar measures its track from the handle's own bounds, not from where it is laid
//! out: it takes no room and needs no wrapper, so adding it never moves the layout it
//! is added to. It must come after the scrolling container in the tree - elements are
//! prepainted in order, so the handle holds this frame's numbers by the time the bar
//! measures itself.

use gpui::{
    App, Bounds, CursorStyle, DispatchPhase, ElementId, Hitbox, HitboxBehavior, IntoElement,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, ScrollHandle, Styled,
    UniformListScrollHandle, Window, canvas, point, px, quad, size,
};

use crate::app::theme::{self, palette};

/// The hit strip along the container's right edge at 100% scale.
pub const TRACK_WIDTH: f32 = 12.0;
/// The thumb at rest at 100% scale.
const THUMB_WIDTH: f32 = 4.0;
/// The thumb while pointed at or dragged at 100% scale.
const THUMB_ACTIVE_WIDTH: f32 = 6.0;
/// The gap between the thumb and the container's right edge at 100% scale.
const THUMB_INSET: f32 = 3.0;
/// The gap between the thumb and the track's top and bottom ends at 100% scale,
/// keeping the thumb clear of rounded panel and dialog corners.
const THUMB_END_INSET: f32 = 6.0;
/// The shortest thumb at 100% scale, so a very long list still has something to grab.
const THUMB_MIN_LENGTH: f32 = 28.0;
/// Layout rounding between a container and its children (such as CJK line heights or
/// fractional zoom metrics) can leave 1-2px of phantom overflow when everything fits.
/// Anything at or below this slack is rounding noise, not scrollable content.
const SCROLL_EPSILON: f32 = 2.5;
/// A thumb that fills virtually the entire track has nothing meaningful to drag.
const MIN_TRAVEL: f32 = 2.0;

/// Handle keyboard navigation inside a bounded preview while its controls have focus.
pub fn scroll_by_key(
    line: Pixels,
    handle: &gpui::ScrollHandle,
    key: &str,
    window: &mut Window,
) -> bool {
    let page = handle.bounds().size.height * 0.85;
    let max = handle.max_offset().height.max(px(0.));
    let mut offset = handle.offset();
    offset.y = match key {
        "up" => offset.y + line,
        "down" => offset.y - line,
        "pageup" => offset.y + page,
        "pagedown" => offset.y - page,
        "home" => px(0.),
        "end" => -max,
        _ => return false,
    }
    .clamp(-max, px(0.));
    handle.set_offset(offset);
    window.refresh();
    true
}

/// The scaled hit-strip width for `metrics`.
#[must_use]
pub fn track_width(metrics: theme::Metrics) -> Pixels {
    metrics.scale(TRACK_WIDTH)
}

/// The scaled hit-strip height for horizontal scrollbars under `metrics`.
#[must_use]
pub fn track_height(metrics: theme::Metrics) -> Pixels {
    metrics.scale(TRACK_WIDTH)
}

/// What the bar remembers between frames.
#[derive(Default)]
struct BarState {
    /// Where on the thumb the pointer grabbed it, while a drag is under way.
    grab: Option<Pixels>,
    /// Whether the pointer is over the strip.
    hovered: bool,
}

/// The measured parts of one frame's bar.
#[derive(Clone, Copy)]
struct Geometry {
    track: Bounds<Pixels>,
    edge_inset: Pixels,
    end_inset: Pixels,
    thumb_top: Pixels,
    thumb_length: Pixels,
    travel: Pixels,
    max: Pixels,
}

impl Geometry {
    fn measure(
        handle: &ScrollHandle,
        track: Bounds<Pixels>,
        metrics: theme::Metrics,
    ) -> Option<Self> {
        Self::measure_values(
            handle.max_offset().height,
            handle.bounds().size.height,
            handle.offset().y,
            track,
            metrics,
        )
    }

    fn measure_values(
        max: Pixels,
        viewport: Pixels,
        offset_y: Pixels,
        track: Bounds<Pixels>,
        metrics: theme::Metrics,
    ) -> Option<Self> {
        let slack = metrics.scale(SCROLL_EPSILON).max(px(SCROLL_EPSILON));
        if max <= slack || viewport <= Pixels::ZERO {
            return None;
        }
        let edge_inset = metrics.scale(THUMB_INSET);
        let end_inset = metrics.scale(THUMB_END_INSET);
        let min_length = metrics.scale(THUMB_MIN_LENGTH);
        let usable = track.size.height - end_inset * 2.0;
        if usable <= min_length {
            return None;
        }
        let ratio = viewport / (viewport + max);
        let thumb_length = (usable * ratio).max(min_length).min(usable);
        let travel = usable - thumb_length;
        if travel < metrics.scale(MIN_TRAVEL).max(px(MIN_TRAVEL)) {
            return None;
        }
        let progress = (-offset_y / max).clamp(0.0, 1.0);
        Some(Self {
            track,
            edge_inset,
            end_inset,
            thumb_top: track.origin.y + end_inset + travel * progress,
            thumb_length,
            travel,
            max,
        })
    }

    fn thumb_contains(&self, y: Pixels) -> bool {
        y >= self.thumb_top && y <= self.thumb_top + self.thumb_length
    }

    /// The offset that puts the thumb's top at `top`.
    fn offset_for(&self, top: Pixels) -> Pixels {
        if self.travel <= Pixels::ZERO {
            return Pixels::ZERO;
        }
        let progress = ((top - self.track.origin.y - self.end_inset) / self.travel).clamp(0.0, 1.0);
        -(self.max * progress)
    }
}

/// A scrollbar for a uniform list.
pub fn for_list(id: impl Into<ElementId>, handle: &UniformListScrollHandle) -> impl IntoElement {
    let base = handle.0.borrow().base_handle.clone();
    bar(id, base)
}

/// A scrollbar for a container scrolled with `overflow_y_scroll` and `track_scroll`.
pub fn bar(id: impl Into<ElementId>, handle: ScrollHandle) -> impl IntoElement {
    bar_in_viewport(id, handle, None)
}

/// Pin a vertical scrollbar to the visible edge of a horizontally scrolling table.
pub(crate) fn bar_in_viewport(
    id: impl Into<ElementId>,
    handle: ScrollHandle,
    horizontal: Option<ScrollHandle>,
) -> impl IntoElement {
    let id = id.into();
    let paint_handle = handle.clone();
    canvas(
        move |_bounds, window: &mut Window, cx: &mut App| {
            let state = window.use_keyed_state(id, cx, |_, _| BarState::default());
            let metrics = theme::metrics();
            let track_w = track_width(metrics);
            let viewport = handle.bounds();
            let right = horizontal
                .as_ref()
                .map_or_else(|| viewport.right(), |outer| outer.bounds().right());
            let track = Bounds::new(
                point(right - track_w, viewport.top()),
                size(track_w, viewport.size.height),
            );
            let geometry = Geometry::measure(&handle, track, metrics);
            let hitbox = geometry
                .map(|_| window.insert_hitbox(track, HitboxBehavior::BlockMouseExceptScroll));
            (state, geometry, hitbox, metrics)
        },
        move |_bounds,
              (state, geometry, hitbox, metrics): (_, Option<Geometry>, Option<Hitbox>, _),
              window,
              cx| {
            let (Some(geometry), Some(hitbox)) = (geometry, hitbox) else {
                return;
            };
            let handle = paint_handle;
            let (dragging, hovered) = {
                let state = state.read(cx);
                (state.grab.is_some(), state.hovered)
            };
            window.set_cursor_style(CursorStyle::Arrow, &hitbox);

            let active = dragging || hovered;
            let width = metrics.scale(if active {
                THUMB_ACTIVE_WIDTH
            } else {
                THUMB_WIDTH
            });
            let ink = if active {
                theme::faded(theme::swatch(palette::TEXT_SECONDARY), 0.78)
            } else {
                theme::faded(theme::swatch(palette::TEXT_MUTED), 0.45)
            };
            let thumb = Bounds::new(
                point(
                    geometry.track.right() - geometry.edge_inset - width,
                    geometry.thumb_top,
                ),
                size(width, geometry.thumb_length),
            );
            window.paint_quad(quad(
                thumb,
                width / 2.0,
                ink,
                Pixels::ZERO,
                gpui::transparent_black(),
                gpui::BorderStyle::default(),
            ));

            // Press: on the thumb it grabs where it was pressed; beside it, the view
            // jumps so the thumb is centred under the pointer and the drag continues.
            {
                let state = state.clone();
                let handle = handle.clone();
                let hitbox = hitbox.clone();
                window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble
                        || event.button != MouseButton::Left
                        || !hitbox.is_hovered(window)
                    {
                        return;
                    }
                    let y = event.position.y;
                    let grab = if geometry.thumb_contains(y) {
                        y - geometry.thumb_top
                    } else {
                        let grab = geometry.thumb_length / 2.0;
                        let offset = handle.offset();
                        handle.set_offset(point(offset.x, geometry.offset_for(y - grab)));
                        grab
                    };
                    state.update(cx, |state, _| state.grab = Some(grab));
                    cx.stop_propagation();
                    window.refresh();
                });
            }
            {
                let state = state.clone();
                let handle = handle.clone();
                let hitbox = hitbox.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble {
                        return;
                    }
                    let (grab, was_hovered) = {
                        let state = state.read(cx);
                        (state.grab, state.hovered)
                    };
                    if let Some(grab) = grab {
                        if event.pressed_button == Some(MouseButton::Left) {
                            let offset = handle.offset();
                            let next_y = geometry.offset_for(event.position.y - grab);
                            cx.stop_propagation();
                            if (next_y - offset.y).abs() > px(0.0) {
                                handle.set_offset(point(offset.x, next_y));
                                window.refresh();
                            }
                        } else {
                            // The button came up outside the window.
                            state.update(cx, |state, _| state.grab = None);
                            window.refresh();
                        }
                        return;
                    }
                    let hovered = hitbox.is_hovered(window);
                    if hovered != was_hovered {
                        state.update(cx, |state, _| state.hovered = hovered);
                        window.refresh();
                    }
                });
            }
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble || event.button != MouseButton::Left {
                    return;
                }
                if state.read(cx).grab.is_some() {
                    state.update(cx, |state, _| state.grab = None);
                    cx.stop_propagation();
                    window.refresh();
                }
            });
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .w(Pixels::ZERO)
    .h(Pixels::ZERO)
}

/// The measured parts of one frame's horizontal bar.
#[derive(Clone, Copy)]
struct HorizontalGeometry {
    track: Bounds<Pixels>,
    edge_inset: Pixels,
    end_inset: Pixels,
    thumb_left: Pixels,
    thumb_length: Pixels,
    travel: Pixels,
    max: Pixels,
}

impl HorizontalGeometry {
    fn measure(
        handle: &ScrollHandle,
        track: Bounds<Pixels>,
        metrics: theme::Metrics,
    ) -> Option<Self> {
        Self::measure_values(
            handle.max_offset().width,
            handle.bounds().size.width,
            handle.offset().x,
            track,
            metrics,
        )
    }

    fn measure_values(
        max: Pixels,
        viewport: Pixels,
        offset_x: Pixels,
        track: Bounds<Pixels>,
        metrics: theme::Metrics,
    ) -> Option<Self> {
        let slack = metrics.scale(SCROLL_EPSILON).max(px(SCROLL_EPSILON));
        if max <= slack || viewport <= Pixels::ZERO {
            return None;
        }
        let edge_inset = metrics.scale(THUMB_INSET);
        let end_inset = metrics.scale(THUMB_END_INSET);
        let min_length = metrics.scale(THUMB_MIN_LENGTH);
        let usable = track.size.width - end_inset * 2.0;
        if usable <= min_length {
            return None;
        }
        let ratio = viewport / (viewport + max);
        let thumb_length = (usable * ratio).max(min_length).min(usable);
        let travel = usable - thumb_length;
        if travel < metrics.scale(MIN_TRAVEL).max(px(MIN_TRAVEL)) {
            return None;
        }
        let progress = (-offset_x / max).clamp(0.0, 1.0);
        Some(Self {
            track,
            edge_inset,
            end_inset,
            thumb_left: track.origin.x + end_inset + travel * progress,
            thumb_length,
            travel,
            max,
        })
    }

    fn thumb_contains(&self, x: Pixels) -> bool {
        x >= self.thumb_left && x <= self.thumb_left + self.thumb_length
    }

    /// The horizontal offset that puts the thumb's left edge at `left`.
    fn offset_for(&self, left: Pixels) -> Pixels {
        if self.travel <= Pixels::ZERO {
            return Pixels::ZERO;
        }
        let progress =
            ((left - self.track.origin.x - self.end_inset) / self.travel).clamp(0.0, 1.0);
        -(self.max * progress)
    }
}

/// A horizontal scrollbar for a container scrolled with `overflow_x_scroll` or
/// `overflow_scroll` and `track_scroll` (R11).
pub fn horizontal_bar(id: impl Into<ElementId>, handle: ScrollHandle) -> impl IntoElement {
    let id = id.into();
    let paint_handle = handle.clone();
    canvas(
        move |_bounds, window: &mut Window, cx: &mut App| {
            let state = window.use_keyed_state(id, cx, |_, _| BarState::default());
            let metrics = theme::metrics();
            let track_h = track_height(metrics);
            let viewport = handle.bounds();
            let track = Bounds::new(
                point(viewport.left(), viewport.bottom() - track_h),
                size(viewport.size.width, track_h),
            );
            let geometry = HorizontalGeometry::measure(&handle, track, metrics);
            let hitbox = geometry
                .map(|_| window.insert_hitbox(track, HitboxBehavior::BlockMouseExceptScroll));
            (state, geometry, hitbox, metrics)
        },
        move |_bounds,
              (state, geometry, hitbox, metrics): (
            _,
            Option<HorizontalGeometry>,
            Option<Hitbox>,
            _,
        ),
              window,
              cx| {
            let (Some(geometry), Some(hitbox)) = (geometry, hitbox) else {
                return;
            };
            let handle = paint_handle;
            let (dragging, hovered) = {
                let state = state.read(cx);
                (state.grab.is_some(), state.hovered)
            };
            window.set_cursor_style(CursorStyle::Arrow, &hitbox);

            let active = dragging || hovered;
            let thickness = metrics.scale(if active {
                THUMB_ACTIVE_WIDTH
            } else {
                THUMB_WIDTH
            });
            let ink = if active {
                theme::faded(theme::swatch(palette::TEXT_SECONDARY), 0.78)
            } else {
                theme::faded(theme::swatch(palette::TEXT_MUTED), 0.45)
            };
            let thumb = Bounds::new(
                point(
                    geometry.thumb_left,
                    geometry.track.bottom() - geometry.edge_inset - thickness,
                ),
                size(geometry.thumb_length, thickness),
            );
            window.paint_quad(quad(
                thumb,
                thickness / 2.0,
                ink,
                Pixels::ZERO,
                gpui::transparent_black(),
                gpui::BorderStyle::default(),
            ));

            {
                let state = state.clone();
                let handle = handle.clone();
                let hitbox = hitbox.clone();
                window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble
                        || event.button != MouseButton::Left
                        || !hitbox.is_hovered(window)
                    {
                        return;
                    }
                    let x = event.position.x;
                    let grab = if geometry.thumb_contains(x) {
                        x - geometry.thumb_left
                    } else {
                        let grab = geometry.thumb_length / 2.0;
                        let offset = handle.offset();
                        handle.set_offset(point(geometry.offset_for(x - grab), offset.y));
                        grab
                    };
                    state.update(cx, |state, _| state.grab = Some(grab));
                    cx.stop_propagation();
                    window.refresh();
                });
            }
            {
                let state = state.clone();
                let handle = handle.clone();
                let hitbox = hitbox.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble {
                        return;
                    }
                    let (grab, was_hovered) = {
                        let state = state.read(cx);
                        (state.grab, state.hovered)
                    };
                    if let Some(grab) = grab {
                        if event.pressed_button == Some(MouseButton::Left) {
                            let offset = handle.offset();
                            let next_x = geometry.offset_for(event.position.x - grab);
                            cx.stop_propagation();
                            if (next_x - offset.x).abs() > px(0.0) {
                                handle.set_offset(point(next_x, offset.y));
                                window.refresh();
                            }
                        } else {
                            state.update(cx, |state, _| state.grab = None);
                            window.refresh();
                        }
                        return;
                    }
                    let hovered = hitbox.is_hovered(window);
                    if hovered != was_hovered {
                        state.update(cx, |state, _| state.hovered = hovered);
                        window.refresh();
                    }
                });
            }
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble || event.button != MouseButton::Left {
                    return;
                }
                if state.read(cx).grab.is_some() {
                    state.update(cx, |state, _| state.grab = None);
                    cx.stop_propagation();
                    window.refresh();
                }
            });
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .w(Pixels::ZERO)
    .h(Pixels::ZERO)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(height: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(0.0), px(100.0)), size(px(TRACK_WIDTH), px(height)))
    }

    #[test]
    fn the_thumb_offset_round_trips_from_top_to_bottom() {
        let geometry = Geometry {
            track: track(412.0),
            edge_inset: px(THUMB_INSET),
            end_inset: px(THUMB_END_INSET),
            thumb_top: px(106.0),
            thumb_length: px(100.0),
            travel: px(300.0),
            max: px(600.0),
        };
        assert_eq!(geometry.offset_for(px(106.0)), px(0.0));
        assert_eq!(geometry.offset_for(px(406.0)), px(-600.0));
        assert_eq!(geometry.offset_for(px(256.0)), px(-300.0));
        assert_eq!(
            geometry.offset_for(px(0.0)),
            px(0.0),
            "a drag above the track stops at the top"
        );
        assert_eq!(
            geometry.offset_for(px(9000.0)),
            px(-600.0),
            "a drag below the track stops at the bottom"
        );
    }

    #[test]
    fn nothing_to_scroll_draws_no_bar() {
        let handle = ScrollHandle::new();
        assert!(Geometry::measure(&handle, track(400.0), theme::Metrics::default()).is_none());
    }

    #[test]
    fn layout_rounding_overflow_draws_no_bar() {
        let metrics = theme::Metrics::default();
        // 1px-2px rounding remainder (e.g. CJK line heights in an empty modal) is not content.
        for phantom in [0.5, 1.0, 2.0, 2.5] {
            assert!(
                Geometry::measure_values(px(phantom), px(237.0), px(0.0), track(237.0), metrics)
                    .is_none(),
                "phantom {phantom}px overflow must not paint a scrollbar"
            );
        }
        // Real overflow still paints a proportional thumb inset cleanly from the ends.
        let geom = Geometry::measure_values(px(120.0), px(240.0), px(0.0), track(240.0), metrics)
            .expect("genuine overflow draws a scrollbar");
        assert!(geom.thumb_top >= px(100.0 + THUMB_END_INSET));
        assert!(geom.travel >= px(MIN_TRAVEL));
    }

    #[test]
    fn track_width_scales_with_metrics() {
        let regular = theme::Metrics::new(theme::Zoom::Regular);
        let compact = theme::Metrics::new(theme::Zoom::Compact);
        assert_eq!(track_width(regular), px(TRACK_WIDTH));
        assert_eq!(track_height(regular), px(TRACK_WIDTH));
        assert!(
            track_width(compact) < track_width(regular),
            "scrollbar hit strip follows the configured scale"
        );
    }

    fn horizontal_track(width: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(50.0), px(200.0)), size(px(width), px(TRACK_WIDTH)))
    }

    #[test]
    fn horizontal_thumb_offset_round_trips_from_left_to_right() {
        let geometry = HorizontalGeometry {
            track: horizontal_track(412.0),
            edge_inset: px(THUMB_INSET),
            end_inset: px(THUMB_END_INSET),
            thumb_left: px(56.0),
            thumb_length: px(100.0),
            travel: px(300.0),
            max: px(600.0),
        };
        assert_eq!(geometry.offset_for(px(56.0)), px(0.0));
        assert_eq!(geometry.offset_for(px(356.0)), px(-600.0));
        assert_eq!(geometry.offset_for(px(206.0)), px(-300.0));
        assert_eq!(geometry.offset_for(px(0.0)), px(0.0));
        assert_eq!(geometry.offset_for(px(9000.0)), px(-600.0));
        assert!(geometry.thumb_contains(px(56.0)));
        assert!(geometry.thumb_contains(px(156.0)));
        assert!(!geometry.thumb_contains(px(55.0)));
    }

    #[test]
    fn horizontal_phantom_overflow_draws_no_bar_and_real_overflow_draws_bar() {
        let metrics = theme::Metrics::default();
        let handle = ScrollHandle::new();
        assert!(HorizontalGeometry::measure(&handle, horizontal_track(300.0), metrics).is_none());
        for phantom in [0.5, 1.0, 2.5] {
            assert!(
                HorizontalGeometry::measure_values(
                    px(phantom),
                    px(240.0),
                    px(0.0),
                    horizontal_track(240.0),
                    metrics,
                )
                .is_none()
            );
        }
        let geom = HorizontalGeometry::measure_values(
            px(240.0),
            px(300.0),
            px(-120.0),
            horizontal_track(300.0),
            metrics,
        )
        .expect("genuine horizontal overflow draws a scrollbar");
        assert!(geom.thumb_left > px(50.0 + THUMB_END_INSET));
        assert!(geom.travel >= px(MIN_TRAVEL));
    }
}
