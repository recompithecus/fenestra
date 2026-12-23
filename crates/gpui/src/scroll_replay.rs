//! Frames in which only a scroll view moved.
//!
//! A scroll view that replays ([`crate::Div::replay_scroll`]) paints its
//! content unclipped by the view: all of it, or, when it culls
//! ([`crate::Div::cull_offscreen`]), a band around the view. The frame keeps
//! what it painted, its primitives and the hitboxes its content inserted.
//! When a scroll moves nothing but scroll offsets, the next frame is not
//! drawn: the last one is shown with the content moved and clipped to the
//! view again, as long as each band covers its view. The views do not
//! render, lay out or paint, and the moved hitboxes take the scroll that
//! follows.
//!
//! A replaying view inside another, such as a row that scrolls sideways in
//! a list, splits the outer one's content into segments around its own:
//! each segment moves by the offsets of every view it is in, so the row
//! moves sideways alone and up and down with the list.
//!
//! What the content registered with the bounds it had, such as mouse
//! listeners, is not moved. So before any mouse event but a scroll reaches
//! a frame that was shown moved, the window draws it for real; it also does
//! so shortly after the scrolling stops, and whenever anything else asks
//! for a frame.

use crate::{
    App, Bounds, ContentMask, EntityId, Pixels, Point, Window,
    geometry::PrecisePixels,
    point,
    scene::{RegionMove, SceneRegion},
    window::frame_records::FrameRecordId,
};
use smallvec::SmallVec;
use std::{cell::RefCell, ops::Range, rc::Rc, time::Duration};

/// How long after the last moved frame the window draws one for real.
const SETTLE: Duration = Duration::from_millis(150);

/// How far past its view, each way, a replaying view that does not cull
/// paints its content.
const UNBOUNDED_EXTENT: Pixels = Pixels(16_384.);

/// A scroll view some content moves with.
#[derive(Clone)]
struct Scroller {
    /// The view's scroll offset.
    offset: Rc<RefCell<Point<PrecisePixels>>>,
    /// The offset the content was painted at.
    painted: Point<Pixels>,
    /// The view's own clip.
    clip: ContentMask<Pixels>,
    /// From where to where, in the window, a culling view's content is
    /// painted all; `None` when the view paints all of it.
    band: Option<(Pixels, Pixels)>,
}

impl Scroller {
    /// How far to move the content for the view to be at its offset, in
    /// whole device pixels: none when the band does not cover the view
    /// there.
    fn delta(&self, scale_factor: f32) -> Option<Point<Pixels>> {
        let offset = self.offset.borrow().map(Pixels::from);
        let device = |delta: Pixels| {
            let delta = Pixels(f32::from(delta) * scale_factor).round();
            Pixels(f32::from(delta) / scale_factor)
        };
        let delta = point(
            device(offset.x - self.painted.x),
            device(offset.y - self.painted.y),
        );
        if let Some((top, bottom)) = self.band {
            let view = self.clip.bounds;
            if offset.x != self.painted.x
                || view.top() - delta.y < top
                || view.bottom() - delta.y > bottom
            {
                return None;
            }
        }
        Some(delta)
    }
}

/// Content of scroll views, as a frame recorded it: what one view painted
/// between the views inside it.
pub(crate) struct ScrollRegion {
    /// The views it moves with, the outermost first.
    scrollers: SmallVec<[Scroller; 2]>,
    /// The view the scroll views were rendered by.
    view: EntityId,
    /// How far it is shown moved from where it was painted.
    shown: Point<Pixels>,
    /// Where it shows: within each of its views.
    pub(crate) clip: ContentMask<Pixels>,
    /// The unclipped hitboxes its content inserted, in the frame's region hitboxes.
    hitbox_store: Range<usize>,
    pub(crate) scene: Option<SceneRegion>,
    /// Whether its painting began.
    painting: bool,
    movable: bool,
}

impl ScrollRegion {
    /// How far to move it for its views to be at their offsets, and where
    /// it then shows: none when a band does not cover its view there.
    fn moved(&self, scale_factor: f32) -> Option<(Point<Pixels>, ContentMask<Pixels>)> {
        let mut delta = Point::default();
        let mut clip: Option<ContentMask<Pixels>> = None;
        for scroller in &self.scrollers {
            // A view moves with the views it is in.
            let view = ContentMask {
                bounds: moved(scroller.clip.bounds, delta),
            };
            clip = Some(clip.map_or(view, |clip| clip.intersect(&view)));
            delta = delta + scroller.delta(scale_factor)?;
        }
        Some((delta, clip?))
    }

    fn moves_with(&self, offset: &Rc<RefCell<Point<PrecisePixels>>>) -> bool {
        self.scrollers
            .iter()
            .any(|scroller| Rc::ptr_eq(&scroller.offset, offset))
    }

    /// Whether `offset` is the innermost view it moves with.
    fn content_of(&self, offset: &Rc<RefCell<Point<PrecisePixels>>>) -> bool {
        self.scrollers
            .last()
            .is_some_and(|scroller| Rc::ptr_eq(&scroller.offset, offset))
    }

    fn replayable(&self) -> bool {
        self.movable && self.scene.as_ref().is_some_and(|scene| scene.movable)
    }
}

/// A hitbox inside a scroll region: its location in [`FrameRecords`] and its
/// unclipped bounds and mask as inserted.
pub(crate) struct RegionHitbox {
    record: FrameRecordId,
    index: usize,
    bounds: Bounds<Pixels>,
    mask: ContentMask<Pixels>,
}

impl Window {
    /// Prepaints a replaying scroll view's children in `f`, scrolled to
    /// `offset`, as content painted all within `band` (or all of it when
    /// `None`). Inside another such view, it splits that one's content.
    pub(crate) fn prepaint_scroll_region<R>(
        &mut self,
        offset: &Rc<RefCell<Point<PrecisePixels>>>,
        painted: Point<Pixels>,
        band: Option<(Pixels, Pixels)>,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let clip = self.content_mask();
        let outer = self.recording_region.take();
        let mut scrollers = match outer {
            Some(outer) => {
                self.end_scroll_segment(outer);
                self.rendered_frame.scroll_regions[outer].scrollers.clone()
            }
            None => SmallVec::new(),
        };
        scrollers.push(Scroller {
            offset: offset.clone(),
            painted,
            clip,
            band,
        });
        self.begin_scroll_segment(scrollers.clone());
        let result = self.with_replaced_content_mask(region_mask(clip, band), f);
        if let Some(segment) = self.recording_region.take() {
            self.end_scroll_segment(segment);
        }
        if outer.is_some() {
            // The outer view's content after this one.
            scrollers.pop();
            self.begin_scroll_segment(scrollers);
        }
        result
    }

    fn begin_scroll_segment(&mut self, scrollers: SmallVec<[Scroller; 2]>) {
        let clip = scrollers
            .iter()
            .map(|scroller| scroller.clip)
            .reduce(|clip, view| clip.intersect(&view))
            .unwrap_or_default();
        let hitbox_store = self.rendered_frame.region_hitboxes.len();
        self.recording_region = Some(self.rendered_frame.scroll_regions.len());
        self.rendered_frame.scroll_regions.push(ScrollRegion {
            scrollers,
            view: self.current_view(),
            shown: Point::default(),
            clip,
            hitbox_store: hitbox_store..hitbox_store,
            scene: None,
            painting: false,
            movable: true,
        });
    }

    fn end_scroll_segment(&mut self, index: usize) {
        let hitbox_store = self.rendered_frame.region_hitboxes.len();
        let region = &mut self.rendered_frame.scroll_regions[index];
        region.hitbox_store.end = hitbox_store;
    }

    /// Paints the children of the scroll view `offset` belongs to in `f`:
    /// into its segments, when its prepaint recorded them.
    pub(crate) fn paint_scroll_region(
        &mut self,
        offset: &Rc<RefCell<Point<PrecisePixels>>>,
        f: impl FnOnce(&mut Self),
    ) {
        let outer = self.painting_region;
        let first = self
            .rendered_frame
            .scroll_regions
            .iter()
            .position(|region| !region.painting && region.content_of(offset));
        let Some(first) =
            first.filter(|_| outer.is_some() || !self.rendered_frame.scene.in_region())
        else {
            return f(self);
        };
        if let Some(outer) = outer {
            self.end_scene_segment(outer);
        }
        let (clip, band) = {
            let scroller = self.rendered_frame.scroll_regions[first]
                .scrollers
                .last()
                .expect("a segment moves with its view");
            (scroller.clip, scroller.band)
        };
        self.begin_scene_segment(first);
        self.with_replaced_content_mask(region_mask(clip, band), f);
        if let Some(segment) = self.painting_region.take() {
            self.end_scene_segment(segment);
        }
        if let Some(outer) = outer {
            // The outer view's content after this one.
            let next = {
                let regions = &self.rendered_frame.scroll_regions;
                let level = regions[outer].scrollers.len();
                let outer_offset = &regions[outer].scrollers[level - 1].offset;
                regions.iter().position(|region| {
                    !region.painting
                        && region.scrollers.len() == level
                        && region.content_of(outer_offset)
                })
            };
            if let Some(next) = next {
                self.begin_scene_segment(next);
            }
        }
    }

    fn begin_scene_segment(&mut self, index: usize) {
        let scale_factor = self.scale_factor();
        let region = &mut self.rendered_frame.scroll_regions[index];
        region.painting = true;
        let clip = region.clip.scale(scale_factor);
        if self.rendered_frame.records.is_at_root() {
            self.rendered_frame.scene.begin_region(clip);
        } else {
            let generation = self.rendered_frame.records.generation();
            self.rendered_frame
                .records
                .push_scroll_region_marker(generation, index, true);
        }
        self.painting_region = Some(index);
    }

    fn end_scene_segment(&mut self, index: usize) {
        self.painting_region = None;
        if self.rendered_frame.records.is_at_root() {
            self.rendered_frame.scroll_regions[index].scene =
                self.rendered_frame.scene.end_region();
        } else {
            let generation = self.rendered_frame.records.generation();
            self.rendered_frame
                .records
                .push_scroll_region_marker(generation, index, false);
        }
    }

    /// Notes that what is being prepainted can't be moved later, when a
    /// region is being recorded.
    pub(crate) fn pin_scroll_region(&mut self) {
        if let Some(index) = self.recording_region {
            self.rendered_frame.scroll_regions[index].movable = false;
        }
    }

    /// The bounds and mask to give a hitbox inserted with `mask`: clipped
    /// to the region being recorded, if any, which keeps them unclipped.
    pub(crate) fn region_hitbox_mask(
        &mut self,
        record: FrameRecordId,
        hitbox_index: usize,
        bounds: Bounds<Pixels>,
        mask: ContentMask<Pixels>,
    ) -> ContentMask<Pixels> {
        let Some(index) = self.recording_region else {
            return mask;
        };
        self.rendered_frame.region_hitboxes.push(RegionHitbox {
            record,
            index: hitbox_index,
            bounds,
            mask,
        });
        mask.intersect(&self.rendered_frame.scroll_regions[index].clip)
    }

    /// Asks for the scroll view `offset` belongs to, which just moved, to
    /// be shown moved in the next frame instead of drawn. False when it
    /// can't be, and its view has to render.
    pub(crate) fn request_scroll_replay(
        &mut self,
        offset: &Rc<RefCell<Point<PrecisePixels>>>,
    ) -> bool {
        let scale_factor = self.scale_factor();
        let mut regions = self
            .rendered_frame
            .scroll_regions
            .iter()
            .filter(|region| region.moves_with(offset))
            .peekable();
        let replayable = regions.peek().is_some()
            && regions.all(|region| region.replayable() && region.moved(scale_factor).is_some());
        if replayable && self.invalidator.not_drawing() {
            self.scroll_replay_pending = true;
            self.invalidator.set_dirty(
                true,
                #[cfg(feature = "profiler")]
                || self.window_profiler.now(),
            );
            return true;
        }
        false
    }

    /// Shows the rendered frame with its scroll views moved to their
    /// offsets, if it can be; false when it has to be drawn.
    pub(crate) fn replay_scroll(&mut self, cx: &mut App) -> bool {
        let scale_factor = self.scale_factor();
        let frame = &mut self.rendered_frame;
        // Every region shown moved, as each is shown from where it was
        // painted; none when none moved since the last frame.
        let mut changed = false;
        let mut moves = Vec::new();
        for (index, region) in frame.scroll_regions.iter().enumerate() {
            let moved = region.moved(scale_factor);
            let delta = moved.map(|(delta, _)| delta);
            changed |= delta != Some(region.shown);
            if delta == Some(Point::default()) && region.shown == Point::default() {
                continue;
            }
            let (Some((delta, clip)), Some(scene)) = (moved, region.scene.clone()) else {
                return false;
            };
            if !region.replayable() {
                return false;
            }
            moves.push((index, delta, clip, scene));
        }
        if !changed {
            return true;
        }
        if !frame.scene.can_move_regions() {
            return false;
        }
        let mut scene_moves = Vec::with_capacity(moves.len());
        for (index, delta, clip, scene) in moves {
            let region = &mut frame.scroll_regions[index];
            region.shown = delta;
            for rh in &frame.region_hitboxes[region.hitbox_store.clone()] {
                if let Some(hitbox) = frame.records.hitbox_mut(rh.record, rh.index) {
                    hitbox.bounds = moved(rh.bounds, delta);
                    hitbox.content_mask = ContentMask {
                        bounds: moved(rh.mask.bounds, delta),
                    }
                    .intersect(&clip);
                }
            }
            scene_moves.push(RegionMove {
                region: scene,
                delta: delta.scale(scale_factor),
                clip: clip.scale(scale_factor),
            });
        }
        frame.scene.move_regions(&scene_moves);
        self.scroll_replayed = true;
        self.settle_scroll_replay(cx);
        true
    }

    /// Before a frame is drawn for real over one shown moved: the views
    /// whose content moved render again, cached or not.
    pub(crate) fn redraw_scroll_regions(&mut self) {
        if !std::mem::take(&mut self.scroll_replayed) {
            return;
        }
        let views: Vec<EntityId> = self
            .rendered_frame
            .scroll_regions
            .iter()
            .map(|region| region.view)
            .collect();
        for view in views {
            self.mark_view_dirty(view);
        }
    }

    /// Draws the frame for real once no scroll has moved it for a while.
    fn settle_scroll_replay(&mut self, cx: &mut App) {
        let executor = cx.background_executor().clone();
        self.scroll_replayed_at = executor.now();
        if self.scroll_settle.is_some() {
            return;
        }
        self.scroll_settle = Some(self.spawn(cx, async move |cx| {
            loop {
                let Ok(wait) = cx.update(|window, _| {
                    SETTLE.saturating_sub(executor.now() - window.scroll_replayed_at)
                }) else {
                    return;
                };
                if wait.is_zero() {
                    break;
                }
                executor.timer(wait).await;
            }
            cx.update(|window, _| {
                window.scroll_settle = None;
                if window.scroll_replayed {
                    window.invalidator.set_dirty(
                        true,
                        #[cfg(feature = "profiler")]
                        || window.window_profiler.now(),
                    );
                }
            })
            .ok();
        }));
    }
}

fn moved(bounds: Bounds<Pixels>, delta: Point<Pixels>) -> Bounds<Pixels> {
    Bounds::new(bounds.origin + delta, bounds.size)
}

/// The view's clip, stretched over `band`, or every way when there is none.
fn region_mask(clip: ContentMask<Pixels>, band: Option<(Pixels, Pixels)>) -> ContentMask<Pixels> {
    let view = clip.bounds;
    let (left, right, top, bottom) = match band {
        Some((top, bottom)) => (view.left(), view.right(), top, bottom),
        None => (
            view.left() - UNBOUNDED_EXTENT,
            view.right() + UNBOUNDED_EXTENT,
            view.top() - UNBOUNDED_EXTENT,
            view.bottom() + UNBOUNDED_EXTENT,
        ),
    };
    ContentMask {
        bounds: Bounds::from_corners(Point::new(left, top), Point::new(right, bottom)),
    }
}
