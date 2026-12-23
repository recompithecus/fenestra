// todo("windows"): remove
#![cfg_attr(windows, allow(dead_code))]

mod bounds_tree;

use bounds_tree::BoundsTree;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    AtlasTextureId, AtlasTile, Background, Bounds, Corners, Edges, Hsla, Path, PathCurve, PathTile,
    Pixels, Point, ScaledPixels, TimedTransformation, TransformationMatrix, path::PathTiles,
};
use smallvec::SmallVec;
use std::{
    borrow::Cow, collections::VecDeque, fmt::Debug, iter::Peekable, ops::Range, rc::Rc, slice,
    time::Duration,
};

#[expect(missing_docs)]
pub type DrawOrder = u32;

/// Indicates which region of the window is visible. Content falling outside of this mask will not be
/// rendered. Currently, only rectangular content masks are supported, but we give the mask its own type
/// to leave room to support more complex shapes in the future.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct ContentMask<P: Clone + Debug + Default + PartialEq> {
    /// The bounds
    pub bounds: Bounds<P>,
}

impl ContentMask<Pixels> {
    /// Scale the content mask's pixel units by the given scaling factor.
    pub fn scale(&self, factor: f32) -> ContentMask<ScaledPixels> {
        ContentMask {
            bounds: self.bounds.scale(factor),
        }
    }

    /// Intersect the content mask with the given content mask.
    pub fn intersect(&self, other: &Self) -> Self {
        let bounds = self.bounds.intersect(&other.bounds);
        ContentMask { bounds }
    }
}

/// A boolean stored as a `u32` so that GPU-facing structs contain no
/// compiler-inserted padding bytes, which would be undefined behavior to
/// reinterpret as `&[u8]` when writing instance buffers. Guaranteed to be
/// `0` or `1` by construction; shaders read it as a `u32`/`uint`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
#[repr(transparent)]
pub struct PaddedBool32(u32);

impl From<bool> for PaddedBool32 {
    fn from(value: bool) -> Self {
        PaddedBool32(value as u32)
    }
}

impl PaddedBool32 {
    /// The wrapped boolean.
    pub fn as_bool(self) -> bool {
        self.0 != 0
    }
}

struct Layer {
    primitives: SmallVec<[Range<usize>; 1]>,
    bounds: Bounds<ScaledPixels>,
    max_kind: PrimitiveKind,
    max_shared_kind: PrimitiveKind,
    /// Whether a native view was painted in the layer, which then can't be
    /// drawn as one: what was painted after the view has to cover it.
    has_native_view: bool,
}

#[derive(Default)]
#[expect(missing_docs)]
pub struct Scene {
    /// Transient buffer holding primitives only while nested layers are open.
    layer_primitives: Vec<Primitive>,
    /// Index into `region_primitives` for each entry in `layer_primitives` recorded
    /// while a scroll region is active.
    layer_region_indices: Vec<Option<usize>>,
    primitive_bounds: BoundsTree,
    /// The drawing order among what the region being painted holds.
    region_bounds: BoundsTree,
    /// The highest drawing order given so far.
    max_order: DrawOrder,
    /// What is added to the drawing order of what is painted after a
    /// region, to draw it over all of the region.
    order_shift: DrawOrder,
    layer_stack: Vec<usize>,
    layers: VecDeque<Layer>,
    /// First-seen `(NativeViewId, HitboxId)` pairs in exact paint order, used by
    /// `keep_first_painted_native_views` when a native view is painted more than once.
    native_view_paint_order: SmallVec<[(NativeViewId, HitboxId); 4]>,
    pub shadows: Vec<Shadow>,
    pub quads: Vec<Quad>,
    pub paths: Vec<PaintedPath>,
    pub underlines: Vec<Underline>,
    pub monochrome_sprites: Vec<MonochromeSprite>,
    pub subpixel_sprites: Vec<SubpixelSprite>,
    pub polychrome_sprites: Vec<PolychromeSprite>,
    pub surfaces: Vec<PaintSurface>,
    pub backdrop_blurs: Vec<BackdropBlur>,
    pub native_views: Vec<PaintNativeView>,
    animations: Vec<SpriteAnimation>,
    /// What scroll views painted, unclipped by the view, as
    /// [`SceneRegion::store`] ranges say.
    region_primitives: Vec<Primitive>,
    /// The scroll view being painted, while one is.
    active_region: Option<ActiveRegion>,
    /// Reusable scratch buffer for index-keyed sorting in [`Self::finish`].
    sort_keys: Vec<(u64, u32)>,
    /// Pre-sorted static and moving primitive segments for [`Self::move_regions`].
    replay_cache: Option<ReplayCache>,
}

#[derive(Default)]
struct ReplaySegment {
    shadows: Vec<Shadow>,
    quads: Vec<Quad>,
    paths: Vec<PaintedPath>,
    underlines: Vec<Underline>,
    monochrome_sprites: Vec<MonochromeSprite>,
    subpixel_sprites: Vec<SubpixelSprite>,
    polychrome_sprites: Vec<PolychromeSprite>,
    surfaces: Vec<PaintSurface>,
    backdrop_blurs: Vec<BackdropBlur>,
}

impl ReplaySegment {
    fn push(&mut self, primitive: &Primitive) {
        match primitive {
            Primitive::Shadow(shadow) => self.shadows.push(*shadow),
            Primitive::Quad(quad) => self.quads.push(*quad),
            Primitive::Path(path) => self.paths.push(path.clone()),
            Primitive::Underline(underline) => self.underlines.push(*underline),
            Primitive::MonochromeSprite(sprite) => self.monochrome_sprites.push(*sprite),
            Primitive::SubpixelSprite(sprite) => self.subpixel_sprites.push(*sprite),
            Primitive::PolychromeSprite(sprite) => self.polychrome_sprites.push(*sprite),
            Primitive::Surface(surface) => self.surfaces.push(surface.clone()),
            Primitive::BackdropBlur(blur) => self.backdrop_blurs.push(*blur),
            Primitive::NativeView(_) => {}
        }
    }

    fn sort(&mut self, keys: &mut Vec<(u64, u32)>) {
        sort_in_place(&mut self.shadows, keys, |shadow| (shadow.order, 0));
        sort_in_place(&mut self.quads, keys, |quad| (quad.order, 0));
        self.paths.sort_by_key(|path| path.order);
        sort_in_place(&mut self.underlines, keys, |underline| (underline.order, 0));
        sort_in_place(&mut self.monochrome_sprites, keys, |sprite| {
            (sprite.order, sprite.tile.texture_id.index)
        });
        sort_in_place(&mut self.subpixel_sprites, keys, |sprite| {
            (sprite.order, sprite.tile.texture_id.index)
        });
        sort_in_place(&mut self.polychrome_sprites, keys, |sprite| {
            (sprite.order, sprite.tile.texture_id.index)
        });
        self.surfaces.sort_by_key(|surface| surface.order);
        self.backdrop_blurs.sort_by_key(|blur| blur.order);
    }
}

struct ReplayCache {
    ranges: SmallVec<[(Range<DrawOrder>, Range<usize>); 2]>,
    statics: SmallVec<[ReplaySegment; 3]>,
    regions: SmallVec<[ReplaySegment; 2]>,
}

impl ReplayCache {
    fn matches(&self, moves: &[RegionMove]) -> bool {
        self.ranges.len() == moves.len()
            && self
                .ranges
                .iter()
                .zip(moves)
                .all(|((orders, store), m)| *orders == m.region.orders && *store == m.region.store)
    }
}

/// What a scroll view painted inside itself: kept so that a frame in which
/// only the view's scroll offset changed can show it moved and clipped
/// again, without its view rendering (see `crate::scroll_replay`).
///
/// A region is drawn over everything painted before it, and everything
/// painted after it over the region, whatever overlaps: its drawing orders
/// are its own, so they hold wherever it moves, and the scene is shown moved
/// without them being worked out again. What it painted wholly outside the
/// clip it was painted with is left out.
#[derive(Clone, Debug)]
pub(crate) struct SceneRegion {
    /// Its drawing orders in the scene, disjoint from everything outside it.
    orders: Range<DrawOrder>,
    /// Its primitives, unclipped, in the scene's region store.
    store: Range<usize>,
    /// Whether all of it can be moved: no paths, native views, transformed
    /// or animated sprites, and nothing replayed from an earlier frame,
    /// which comes clipped.
    pub(crate) movable: bool,
}

struct ActiveRegion {
    clip: ContentMask<ScaledPixels>,
    store_start: usize,
    movable: bool,
    /// The drawing order the region's own start above.
    base: DrawOrder,
}

/// A region to show moved by `delta` and clipped to `clip`.
pub(crate) struct RegionMove {
    pub(crate) region: SceneRegion,
    pub(crate) delta: Point<ScaledPixels>,
    pub(crate) clip: ContentMask<ScaledPixels>,
}

#[expect(missing_docs)]
impl Scene {
    pub fn clear(&mut self) {
        self.layer_primitives.clear();
        self.layer_region_indices.clear();
        self.native_view_paint_order.clear();
        self.primitive_bounds.clear();
        self.region_bounds.clear();
        self.max_order = 0;
        self.order_shift = 0;
        self.layer_stack.clear();
        self.layers.clear();
        self.paths.clear();
        self.shadows.clear();
        self.quads.clear();
        self.underlines.clear();
        self.monochrome_sprites.clear();
        self.subpixel_sprites.clear();
        self.polychrome_sprites.clear();
        self.surfaces.clear();
        self.backdrop_blurs.clear();
        self.native_views.clear();
        self.animations.clear();
        self.region_primitives.clear();
        self.active_region = None;
        self.replay_cache = None;
    }

    /// Starts keeping what is painted, until [`Self::end_region`], as a
    /// region: clipped to `clip` in the scene, and unclipped beside it. None
    /// starts inside a layer, which would order it with what is outside.
    pub(crate) fn begin_region(&mut self, clip: ContentMask<ScaledPixels>) {
        debug_assert!(self.active_region.is_none(), "nested scene regions");
        if !self.layer_stack.is_empty() {
            return;
        }
        self.region_bounds.clear();
        self.active_region = Some(ActiveRegion {
            clip,
            store_start: self.region_primitives.len(),
            movable: true,
            base: self.max_order,
        });
    }

    pub(crate) fn end_region(&mut self) -> Option<SceneRegion> {
        let region = self.active_region.take()?;
        let order_start = region.base.saturating_add(1);
        let order_end = if self.max_order > region.base {
            self.max_order.saturating_add(1)
        } else {
            order_start
        };
        self.order_shift = self.max_order;
        Some(SceneRegion {
            orders: order_start..order_end,
            store: region.store_start..self.region_primitives.len(),
            movable: region.movable,
        })
    }

    pub(crate) fn in_region(&self) -> bool {
        self.active_region.is_some()
    }

    /// Whether [`Self::move_regions`] can show this scene: native views
    /// take their places in the order in parts, which it doesn't keep.
    pub(crate) fn can_move_regions(&self) -> bool {
        self.native_views.is_empty() && self.active_region.is_none()
    }

    /// Shows the scene as painted, with each region in `moves`, in
    /// painting order, moved and clipped as it says.
    pub(crate) fn move_regions(&mut self, moves: &[RegionMove]) {
        debug_assert!(self.can_move_regions() && self.layer_stack.is_empty());

        let cache_valid = self
            .replay_cache
            .as_ref()
            .is_some_and(|cache| cache.matches(moves));
        if !cache_valid {
            let mut ranges = SmallVec::with_capacity(moves.len());
            let mut statics: SmallVec<[ReplaySegment; 3]> =
                (0..=moves.len()).map(|_| ReplaySegment::default()).collect();
            let mut regions = SmallVec::with_capacity(moves.len());

            macro_rules! partition_static {
                ($field:ident, $clone:expr) => {
                    let mut seg = 0usize;
                    for item in &self.$field {
                        while seg < moves.len() && item.order >= moves[seg].region.orders.end {
                            seg += 1;
                        }
                        if seg < moves.len() && item.order >= moves[seg].region.orders.start {
                            continue;
                        }
                        statics[seg].$field.push(($clone)(item));
                    }
                };
            }

            partition_static!(shadows, |s: &Shadow| *s);
            partition_static!(quads, |q: &Quad| *q);
            partition_static!(paths, |p: &PaintedPath| p.clone());
            partition_static!(underlines, |u: &Underline| *u);
            partition_static!(monochrome_sprites, |s: &MonochromeSprite| *s);
            partition_static!(subpixel_sprites, |s: &SubpixelSprite| *s);
            partition_static!(polychrome_sprites, |s: &PolychromeSprite| *s);
            partition_static!(surfaces, |s: &PaintSurface| s.clone());
            partition_static!(backdrop_blurs, |b: &BackdropBlur| *b);

            for moved in moves {
                ranges.push((moved.region.orders.clone(), moved.region.store.clone()));
                let mut reg = ReplaySegment::default();
                for primitive in &self.region_primitives[moved.region.store.clone()] {
                    reg.push(primitive);
                }
                reg.sort(&mut self.sort_keys);
                regions.push(reg);
            }

            self.replay_cache = Some(ReplayCache {
                ranges,
                statics,
                regions,
            });
        }

        self.paths.clear();
        self.shadows.clear();
        self.quads.clear();
        self.underlines.clear();
        self.monochrome_sprites.clear();
        self.subpixel_sprites.clear();
        self.polychrome_sprites.clear();
        self.surfaces.clear();
        self.backdrop_blurs.clear();
        // An animation whose sprite is clipped away this time moves none.
        for animation in &mut self.animations {
            animation.sprite_index = usize::MAX;
        }

        let cache = self.replay_cache.as_ref().expect("replay cache built");

        macro_rules! replay_copy {
            ($field:ident) => {
                self.$field.extend_from_slice(&cache.statics[0].$field);
                for (i, (region, moved)) in cache.regions.iter().zip(moves).enumerate() {
                    let delta = moved.delta;
                    let clip = &moved.clip.bounds;
                    for item in &region.$field {
                        let mut bounds = item.bounds;
                        let mut mask = item.content_mask.bounds;
                        bounds.origin = bounds.origin + delta;
                        mask.origin = mask.origin + delta;
                        let clipped_mask = mask.intersect(clip);
                        if !bounds.intersect(&clipped_mask).is_empty() {
                            let mut moved_item = *item;
                            moved_item.bounds = bounds;
                            moved_item.content_mask.bounds = clipped_mask;
                            self.$field.push(moved_item);
                        }
                    }
                    self.$field.extend_from_slice(&cache.statics[i + 1].$field);
                }
            };
        }

        // Shadows also translate `shape_bounds`.
        self.shadows.extend_from_slice(&cache.statics[0].shadows);
        for (i, (region, moved)) in cache.regions.iter().zip(moves).enumerate() {
            let delta = moved.delta;
            let clip = &moved.clip.bounds;
            for item in &region.shadows {
                let mut bounds = item.bounds;
                let mut mask = item.content_mask.bounds;
                bounds.origin = bounds.origin + delta;
                mask.origin = mask.origin + delta;
                let clipped_mask = mask.intersect(clip);
                if !bounds.intersect(&clipped_mask).is_empty() {
                    let mut moved_item = *item;
                    moved_item.bounds = bounds;
                    moved_item.shape_bounds.origin = moved_item.shape_bounds.origin + delta;
                    moved_item.content_mask.bounds = clipped_mask;
                    self.shadows.push(moved_item);
                }
            }
            self.shadows
                .extend_from_slice(&cache.statics[i + 1].shadows);
        }

        replay_copy!(quads);
        replay_copy!(underlines);
        replay_copy!(monochrome_sprites);
        replay_copy!(subpixel_sprites);
        replay_copy!(polychrome_sprites);
        replay_copy!(backdrop_blurs);

        // Paths are never movable, so only static segments carry them.
        for seg in &cache.statics {
            self.paths.extend(seg.paths.iter().cloned());
        }

        // Surfaces are Clone (not Copy).
        self.surfaces.extend(cache.statics[0].surfaces.iter().cloned());
        for (i, (region, moved)) in cache.regions.iter().zip(moves).enumerate() {
            let delta = moved.delta;
            let clip = &moved.clip.bounds;
            for item in &region.surfaces {
                let mut bounds = item.bounds;
                let mut mask = item.content_mask.bounds;
                bounds.origin = bounds.origin + delta;
                mask.origin = mask.origin + delta;
                let clipped_mask = mask.intersect(clip);
                if !bounds.intersect(&clipped_mask).is_empty() {
                    let mut moved_item = item.clone();
                    moved_item.bounds = bounds;
                    moved_item.content_mask.bounds = clipped_mask;
                    self.surfaces.push(moved_item);
                }
            }
            self.surfaces
                .extend(cache.statics[i + 1].surfaces.iter().cloned());
        }

        // Each region's orders lie strictly between the static segments around it,
        // so concatenating pre-sorted segments preserves global `(order, texture_id)` order.
        debug_assert!(self.shadows.is_sorted_by_key(|s| s.order));
        debug_assert!(self.quads.is_sorted_by_key(|q| q.order));
        debug_assert!(self.paths.is_sorted_by_key(|p| p.order));
        debug_assert!(self.underlines.is_sorted_by_key(|u| u.order));
        debug_assert!(
            self.monochrome_sprites
                .is_sorted_by_key(|s| (s.order, s.tile.texture_id.index))
        );
        debug_assert!(
            self.subpixel_sprites
                .is_sorted_by_key(|s| (s.order, s.tile.texture_id.index))
        );
        debug_assert!(
            self.polychrome_sprites
                .is_sorted_by_key(|s| (s.order, s.tile.texture_id.index))
        );
        debug_assert!(self.surfaces.is_sorted_by_key(|s| s.order));
        debug_assert!(self.backdrop_blurs.is_sorted_by_key(|b| b.order));

        if !self.animations.is_empty() {
            for (index, sprite) in self.monochrome_sprites.iter().enumerate() {
                if let Some(animation) = self.animations.get_mut(sprite.animation.0 as usize) {
                    animation.sprite_index = index;
                }
            }
        }
    }

    /// The drawing order of a primitive or layer covering `bounds`.
    fn order_for(
        &mut self,
        bounds: Bounds<ScaledPixels>,
        kind: PrimitiveKind,
        max_shared_kind: PrimitiveKind,
    ) -> DrawOrder {
        let order = match self.active_region.as_ref().map(|region| region.base) {
            Some(base) => base + self.region_bounds.insert(bounds, kind, max_shared_kind),
            None => self.order_shift + self.primitive_bounds.insert(bounds, kind, max_shared_kind),
        };
        self.max_order = self.max_order.max(order);
        order
    }

    /// How long the window may wait between presents of this scene while only
    /// its animations need a frame: `None` when nothing in it animates, and
    /// zero when an animation wants every frame.
    pub(crate) fn animation_frame_interval(&self) -> Option<Duration> {
        self.animations
            .iter()
            .map(|animation| {
                animation
                    .transformation
                    .min_frame_interval()
                    .unwrap_or_default()
            })
            .min()
    }

    /// Moves every animated sprite to its pose at `elapsed` time on the app's
    /// synced animation clock, without the scene being rebuilt.
    pub(crate) fn advance_animations(&mut self, elapsed: Duration) {
        for animation in &self.animations {
            let Some(sprite) = self.monochrome_sprites.get_mut(animation.sprite_index) else {
                continue;
            };
            let pose = animation.transformation.at(elapsed);
            sprite.transformation = pose.into_matrix(animation.center, animation.scale_factor);
            sprite.color = animation.base_color.opacity(pose.alpha_factor());
        }
    }

    pub fn len(&self) -> usize {
        self.shadows.len()
            + self.quads.len()
            + self.paths.len()
            + self.underlines.len()
            + self.monochrome_sprites.len()
            + self.subpixel_sprites.len()
            + self.polychrome_sprites.len()
            + self.surfaces.len()
            + self.backdrop_blurs.len()
            + self.native_views.len()
    }

    pub fn push_layer(&mut self) {
        self.layer_stack.push(self.layers.len());
        self.layers.push_back(Layer {
            primitives: SmallVec::new(),
            bounds: Bounds::default(),
            max_kind: PrimitiveKind::BackdropBlur,
            max_shared_kind: PrimitiveKind::NativeView,
            has_native_view: false,
        });
    }

    pub fn pop_layer(&mut self) {
        self.layer_stack.pop();
        if self.layer_stack.is_empty() {
            let layer_primitives = std::mem::take(&mut self.layer_primitives);
            let layer_region_indices = std::mem::take(&mut self.layer_region_indices);
            while let Some(layer) = self.layers.pop_front() {
                self.insert_layer(layer, &layer_primitives, &layer_region_indices);
            }
            self.layer_primitives = layer_primitives;
            self.layer_primitives.clear();
            self.layer_region_indices = layer_region_indices;
            self.layer_region_indices.clear();
        }
    }

    fn insert_layer(
        &mut self,
        layer: Layer,
        layer_primitives: &[Primitive],
        layer_region_indices: &[Option<usize>],
    ) {
        if layer.primitives.is_empty() {
            return;
        }
        if layer.has_native_view {
            self.insert_layer_around_native_views(layer, layer_primitives);
            return;
        }
        let order = self.order_for(layer.bounds, layer.max_kind, layer.max_shared_kind);
        let in_region = self.active_region.is_some();
        for range in layer.primitives {
            for index in range {
                let primitive = &layer_primitives[index];
                if let Some(region_index) = layer_region_indices[index] {
                    self.region_primitives[region_index].set_order(order);
                }
                if in_region && primitive.clipped_bounds().is_empty() {
                    continue;
                }
                self.push_primitive(primitive, order);
            }
        }
    }

    /// Inserts a layer that a native view was painted in.
    ///
    /// A layer's primitives share one place in the drawing order, where they
    /// are drawn by kind and not in the order they were painted. A native
    /// view erases what is drawn before it, so the layer is inserted in parts:
    /// what was painted before each view, the view, and what was painted after.
    fn insert_layer_around_native_views(&mut self, layer: Layer, layer_primitives: &[Primitive]) {
        let mut part = Vec::new();
        for index in layer.primitives.into_iter().flatten() {
            let primitive = &layer_primitives[index];
            if primitive.kind() == PrimitiveKind::NativeView {
                self.insert_layer_part(&part);
                part.clear();
                self.insert_layer_part(&[primitive]);
            } else {
                part.push(primitive);
            }
        }
        self.insert_layer_part(&part);
    }

    fn insert_layer_part(&mut self, primitives: &[&Primitive]) {
        let Some(first) = primitives.first() else {
            return;
        };
        let mut bounds = first.clipped_bounds();
        let mut max_kind = PrimitiveKind::BackdropBlur;
        let mut max_shared_kind = PrimitiveKind::NativeView;
        for primitive in primitives {
            let kind = primitive.kind();
            bounds = bounds.join(&primitive.clipped_bounds());
            max_kind = max_kind.max(kind);
            max_shared_kind = max_shared_kind.min(kind.max_shared_kind());
        }
        let order = self.order_for(bounds, max_kind, max_shared_kind);
        for primitive in primitives {
            self.push_primitive(primitive, order);
        }
    }

    pub fn insert_primitive(&mut self, primitive: impl Into<Primitive>) {
        self.try_insert_primitive(Cow::Owned(primitive.into()));
    }

    /// Returns whether the primitive was kept, rather than clipped away.
    ///
    /// In a region, a primitive takes its place by where it is in what the
    /// region is painted all within, and is kept as such; the scene shows it
    /// clipped to the region's clip.
    fn try_insert_primitive(&mut self, mut primitive: Cow<'_, Primitive>) -> bool {
        let clipped_bounds = primitive.clipped_bounds();
        if clipped_bounds.is_empty() {
            return false;
        }

        // A blur reads the scene around its clipped bounds.
        let ordered_bounds = match primitive.as_ref() {
            Primitive::BackdropBlur(blur) => clipped_bounds.dilate(blur.blur_radius),
            _ => clipped_bounds,
        };
        let kind = primitive.kind();
        let region_index = if let Some(region) = self.active_region.as_mut() {
            region.movable &= primitive.movable();
            let clip = region.clip;
            let idx = self.region_primitives.len();
            self.region_primitives.push(primitive.as_ref().clone());
            primitive.to_mut().clip(&clip);
            Some(idx)
        } else {
            None
        };
        if let Primitive::NativeView(native_view) = primitive.as_ref()
            && !self
                .native_view_paint_order
                .iter()
                .any(|(id, _)| *id == native_view.id)
        {
            self.native_view_paint_order
                .push((native_view.id, native_view.hitbox_id));
        }
        if let Some(&layer) = self.layer_stack.last() {
            let layer = &mut self.layers[layer];
            layer.bounds = layer.bounds.join(&ordered_bounds);
            layer.max_kind = layer.max_kind.max(kind);
            layer.max_shared_kind = layer.max_shared_kind.min(kind.max_shared_kind());
            layer.has_native_view |= kind == PrimitiveKind::NativeView;
            let index = self.layer_primitives.len();
            self.layer_primitives.push(primitive.into_owned());
            self.layer_region_indices.push(region_index);
            match layer.primitives.last_mut() {
                Some(range) if range.end == index => range.end += 1,
                _ => layer.primitives.push(index..index + 1),
            }
        } else {
            let order = self.order_for(ordered_bounds, kind, kind.max_shared_kind());
            if let Some(idx) = region_index {
                self.region_primitives[idx].set_order(order);
            }
            if region_index.is_none() || !primitive.clipped_bounds().is_empty() {
                self.push_primitive(&primitive, order);
            }
        }
        true
    }

    #[inline]
    fn push_primitive(&mut self, primitive: &Primitive, order: DrawOrder) {
        match primitive {
            Primitive::Shadow(shadow) => self.shadows.push(Shadow { order, ..*shadow }),
            Primitive::Quad(quad) => self.quads.push(Quad { order, ..*quad }),
            Primitive::Path(path) => {
                let mut path = path.clone();
                path.order = order;
                self.paths.push(path);
            }
            Primitive::Underline(underline) => self.underlines.push(Underline {
                order,
                ..*underline
            }),
            Primitive::MonochromeSprite(sprite) => self
                .monochrome_sprites
                .push(MonochromeSprite { order, ..*sprite }),
            Primitive::SubpixelSprite(sprite) => self
                .subpixel_sprites
                .push(SubpixelSprite { order, ..*sprite }),
            Primitive::PolychromeSprite(sprite) => self
                .polychrome_sprites
                .push(PolychromeSprite { order, ..*sprite }),
            Primitive::BackdropBlur(blur) => {
                self.backdrop_blurs.push(BackdropBlur { order, ..*blur });
            }
            Primitive::Surface(surface) => {
                let mut surface = surface.clone();
                surface.order = order;
                self.surfaces.push(surface);
            }
            Primitive::NativeView(native_view) => self.native_views.push(PaintNativeView {
                order,
                ..*native_view
            }),
        }
    }

    pub(crate) fn replay_operations<C: Copy>(
        &mut self,
        mut operations: &[PaintOperation<C>],
        on_event: &mut impl FnMut(&mut Self, ReplayEvent<C>),
    ) {
        while let [operation, rest @ ..] = operations {
            match operation {
                PaintOperation::Primitive(primitive) => {
                    self.try_insert_primitive(Cow::Borrowed(primitive));
                    operations = rest;
                }
                PaintOperation::AnimatedSprite(sprite, animation) => {
                    self.insert_animated_sprite(*sprite, *animation);
                    operations = rest;
                }
                PaintOperation::FlatLayer(header) => {
                    let body_len = header.len as usize;
                    if self.layer_stack.is_empty() && self.active_region.is_none() {
                        if body_len > 0 {
                            let order = self.order_for(
                                header.bounds,
                                header.max_kind,
                                header.max_shared_kind,
                            );
                            for op in &rest[..body_len] {
                                if let PaintOperation::Primitive(primitive) = op {
                                    self.push_primitive(primitive, order);
                                }
                            }
                        }
                        // Skip the layer body and its matching trailing EndLayer.
                        operations = &rest[body_len + 1..];
                    } else {
                        self.push_layer();
                        operations = rest;
                    }
                }
                PaintOperation::StartLayer => {
                    self.push_layer();
                    operations = rest;
                }
                PaintOperation::EndLayer => {
                    self.pop_layer();
                    operations = rest;
                }
                PaintOperation::Child(child) => {
                    on_event(self, ReplayEvent::Child(*child));
                    operations = rest;
                }
                PaintOperation::BeginScrollRegion(generation, index) => {
                    on_event(self, ReplayEvent::BeginScrollRegion(*generation, *index));
                    operations = rest;
                }
                PaintOperation::EndScrollRegion(generation, index) => {
                    on_event(self, ReplayEvent::EndScrollRegion(*generation, *index));
                    operations = rest;
                }
            }
        }
    }

    pub(crate) fn insert_animated_sprite(
        &mut self,
        mut sprite: MonochromeSprite,
        mut animation: SpriteAnimation,
    ) {
        sprite.animation = SpriteAnimationId(self.animations.len() as u32);
        animation.base_color = sprite.color;
        if let Some(region) = self.active_region.as_mut() {
            region.movable = false;
        }
        if self.try_insert_primitive(Cow::Owned(sprite.into())) {
            self.animations.push(animation);
        }
    }

    pub fn finish(&mut self) {
        debug_assert!(self.layer_stack.is_empty(), "unbalanced scene layers");
        let keys = &mut self.sort_keys;
        sort_in_place(&mut self.shadows, keys, |shadow| (shadow.order, 0));
        sort_in_place(&mut self.quads, keys, |quad| (quad.order, 0));
        self.paths.sort_by_key(|path| path.order);
        sort_in_place(&mut self.underlines, keys, |underline| (underline.order, 0));
        sort_in_place(&mut self.monochrome_sprites, keys, |sprite| {
            (sprite.order, sprite.tile.texture_id.index)
        });
        sort_in_place(&mut self.subpixel_sprites, keys, |sprite| {
            (sprite.order, sprite.tile.texture_id.index)
        });
        sort_in_place(&mut self.polychrome_sprites, keys, |sprite| {
            (sprite.order, sprite.tile.texture_id.index)
        });
        self.surfaces.sort_by_key(|surface| surface.order);
        self.backdrop_blurs.sort_by_key(|blur| blur.order);
        self.native_views
            .sort_by_key(|native_view| native_view.order);
        self.keep_first_painted_native_views();

        // Sorting moved the sprites, so animations learn where theirs ended up.
        if !self.animations.is_empty() {
            for (index, sprite) in self.monochrome_sprites.iter().enumerate() {
                if let Some(animation) = self.animations.get_mut(sprite.animation.0 as usize) {
                    animation.sprite_index = index;
                }
            }
        }
    }

    /// Drops every occurrence of a native view but the one painted first,
    /// because a platform view can only be in one place.
    ///
    /// That is the occurrence whose hitbox takes the view's mouse input. It
    /// isn't always the first in the drawing order, which depends on what each
    /// occurrence overlaps.
    fn keep_first_painted_native_views(&mut self) {
        let native_views = &self.native_views;
        let is_repeated = native_views.iter().enumerate().any(|(index, native_view)| {
            native_views[..index]
                .iter()
                .any(|earlier| earlier.id == native_view.id)
        });
        if !is_repeated {
            return;
        }
        let first_painted = &self.native_view_paint_order;
        self.native_views
            .retain(|native_view| first_painted.contains(&(native_view.id, native_view.hitbox_id)));
    }

    #[cfg_attr(
        all(
            any(target_os = "linux", target_os = "freebsd"),
            not(any(feature = "x11", feature = "wayland"))
        ),
        allow(dead_code)
    )]
    pub fn batches(&self) -> impl Iterator<Item = PrimitiveBatch> + '_ {
        BatchIterator {
            shadows_start: 0,
            shadows_iter: self.shadows.iter().peekable(),
            quads_start: 0,
            quads_iter: self.quads.iter().peekable(),
            paths_start: 0,
            paths_iter: self.paths.iter().peekable(),
            underlines_start: 0,
            underlines_iter: self.underlines.iter().peekable(),
            monochrome_sprites_start: 0,
            monochrome_sprites_iter: self.monochrome_sprites.iter().peekable(),
            subpixel_sprites_start: 0,
            subpixel_sprites_iter: self.subpixel_sprites.iter().peekable(),
            polychrome_sprites_start: 0,
            polychrome_sprites_iter: self.polychrome_sprites.iter().peekable(),
            surfaces_start: 0,
            surfaces_iter: self.surfaces.iter().peekable(),
            backdrop_blurs_start: 0,
            backdrop_blurs_iter: self.backdrop_blurs.iter().peekable(),
            native_views_start: 0,
            native_views_iter: self.native_views.iter().peekable(),
        }
    }
}

/// Sorts small `(key, index)` pairs instead of the primitives themselves, then moves each
/// primitive into place once. Primitives are large, so a comparison sort that shuffles them
/// directly spends most of its time copying. Ties keep insertion order, as `sort_by_key`
/// does, because the index is part of what is sorted.
fn sort_in_place<T: Copy>(
    primitives: &mut [T],
    keys: &mut Vec<(u64, u32)>,
    key: impl Fn(&T) -> (u32, u32),
) {
    if primitives.is_sorted_by_key(&key) {
        return;
    }
    keys.clear();
    keys.extend(primitives.iter().enumerate().map(|(index, primitive)| {
        let (major, minor) = key(primitive);
        ((major as u64) << 32 | minor as u64, index as u32)
    }));
    keys.sort_unstable();

    // `keys[target].1` is the source index for `target`. Follow each cycle of that
    // permutation, marking visited slots by pointing them at themselves.
    for start in 0..primitives.len() {
        if keys[start].1 as usize == start {
            continue;
        }
        let displaced = primitives[start];
        let mut target = start;
        loop {
            let source = keys[target].1 as usize;
            keys[target].1 = target as u32;
            if source == start {
                primitives[target] = displaced;
                break;
            }
            primitives[target] = primitives[source];
            target = source;
        }
    }
}

/// The depth step between consecutive quads in a frame with `quad_count` quads.
pub fn quad_depth_scale(quad_count: usize) -> f32 {
    let denominator = (quad_count.min((1 << 24) - 1) + 1).next_power_of_two();
    1.0 / denominator as f32
}

/// Maps a quad's index in [`Scene::quads`] to depth, with greater values closer.
pub fn quad_depth(quad_id: u32, scale: f32) -> f32 {
    ((quad_id + 1) as f32 * scale).min(1.0)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Default)]
#[cfg_attr(
    all(
        any(target_os = "linux", target_os = "freebsd"),
        not(any(feature = "x11", feature = "wayland"))
    ),
    allow(dead_code)
)]
pub(crate) enum PrimitiveKind {
    /// First at an order: it reads only what earlier orders drew.
    BackdropBlur,
    Shadow,
    #[default]
    Quad,
    Path,
    Underline,
    MonochromeSprite,
    SubpixelSprite,
    PolychromeSprite,
    Surface,
    NativeView,
}

impl PrimitiveKind {
    /// We guarantee that overlapping primitives are drawn in paint order.
    /// But, to improve GPU draw batching, the renderer sorts primitives that
    /// share a draw order by kind, then by atlas texture, and only then in
    /// paint order. So, a primitive can only share the draw order of the
    /// topmost primitive it overlaps if that primitive's kind is at most the
    /// one returned here. Otherwise, it needs a new draw order.
    fn max_shared_kind(self) -> Self {
        match self {
            Self::MonochromeSprite => Self::Underline,
            Self::SubpixelSprite => Self::MonochromeSprite,
            Self::PolychromeSprite => Self::SubpixelSprite,
            kind @ (Self::BackdropBlur
            | Self::Shadow
            | Self::Quad
            | Self::Path
            | Self::Underline
            | Self::Surface
            | Self::NativeView) => kind,
        }
    }
}

/// Precomputed summary for a non-nested layer whose body holds only non-empty,
/// non-native-view primitives, enabling single-pass replay without re-scanning bounds.
#[derive(Clone, Copy)]
pub(crate) struct FlatLayerHeader {
    bounds: Bounds<ScaledPixels>,
    max_kind: PrimitiveKind,
    max_shared_kind: PrimitiveKind,
    len: u32,
}

#[derive(Clone)]
pub(crate) enum PaintOperation<C = ()> {
    Primitive(Primitive),
    AnimatedSprite(MonochromeSprite, SpriteAnimation),
    StartLayer,
    FlatLayer(FlatLayerHeader),
    EndLayer,
    Child(C),
    BeginScrollRegion(u64, usize),
    EndScrollRegion(u64, usize),
}

/// Tracks an open `StartLayer` while recording paint operations so non-nested
/// layers collapse to [`PaintOperation::FlatLayer`] in O(1) on `pop_layer`
/// without re-scanning recorded primitives.
#[derive(Clone, Copy)]
pub(crate) struct OpenLayer {
    start_ix: usize,
    bounds: Bounds<ScaledPixels>,
    max_kind: PrimitiveKind,
    max_shared_kind: PrimitiveKind,
    len: u32,
    flat: bool,
}

impl OpenLayer {
    #[inline]
    pub(crate) fn new(start_ix: usize) -> Self {
        Self {
            start_ix,
            bounds: Bounds::default(),
            max_kind: PrimitiveKind::BackdropBlur,
            max_shared_kind: PrimitiveKind::NativeView,
            len: 0,
            flat: true,
        }
    }

    #[inline]
    pub(crate) fn invalidate(&mut self) {
        self.flat = false;
    }

    #[inline]
    pub(crate) fn record_primitive(
        &mut self,
        primitive: &Primitive,
        clipped_bounds: Bounds<ScaledPixels>,
    ) {
        if !self.flat {
            return;
        }
        let kind = primitive.kind();
        if kind == PrimitiveKind::NativeView {
            self.flat = false;
            return;
        }
        let Some(next_len) = self.len.checked_add(1) else {
            self.flat = false;
            return;
        };
        let ordered_bounds = match primitive {
            Primitive::BackdropBlur(blur) => clipped_bounds.dilate(blur.blur_radius),
            _ => clipped_bounds,
        };
        self.bounds = if self.len == 0 {
            ordered_bounds
        } else {
            self.bounds.join(&ordered_bounds)
        };
        self.max_kind = self.max_kind.max(kind);
        self.max_shared_kind = self.max_shared_kind.min(kind.max_shared_kind());
        self.len = next_len;
    }

    #[inline]
    pub(crate) fn finish<C>(self, operations: &mut [PaintOperation<C>]) {
        if self.flat {
            operations[self.start_ix] = PaintOperation::FlatLayer(FlatLayerHeader {
                bounds: self.bounds,
                max_kind: self.max_kind,
                max_shared_kind: self.max_shared_kind,
                len: self.len,
            });
        }
    }
}

pub(crate) enum ReplayEvent<C> {
    Child(C),
    BeginScrollRegion(u64, usize),
    EndScrollRegion(u64, usize),
}

#[derive(Clone)]
#[expect(missing_docs)]
pub enum Primitive {
    Shadow(Shadow),
    Quad(Quad),
    Path(PaintedPath),
    Underline(Underline),
    MonochromeSprite(MonochromeSprite),
    SubpixelSprite(SubpixelSprite),
    PolychromeSprite(PolychromeSprite),
    Surface(PaintSurface),
    BackdropBlur(BackdropBlur),
    NativeView(PaintNativeView),
}

#[expect(missing_docs)]
impl Primitive {
    fn kind(&self) -> PrimitiveKind {
        match self {
            Primitive::BackdropBlur(_) => PrimitiveKind::BackdropBlur,
            Primitive::Shadow(_) => PrimitiveKind::Shadow,
            Primitive::Quad(_) => PrimitiveKind::Quad,
            Primitive::Path(_) => PrimitiveKind::Path,
            Primitive::Underline(_) => PrimitiveKind::Underline,
            Primitive::MonochromeSprite(_) => PrimitiveKind::MonochromeSprite,
            Primitive::SubpixelSprite(_) => PrimitiveKind::SubpixelSprite,
            Primitive::PolychromeSprite(_) => PrimitiveKind::PolychromeSprite,
            Primitive::Surface(_) => PrimitiveKind::Surface,
            Primitive::NativeView(_) => PrimitiveKind::NativeView,
        }
    }

    pub fn bounds(&self) -> &Bounds<ScaledPixels> {
        match self {
            Primitive::Shadow(shadow) => &shadow.bounds,
            Primitive::Quad(quad) => &quad.bounds,
            Primitive::Path(path) => &path.bounds,
            Primitive::Underline(underline) => &underline.bounds,
            Primitive::MonochromeSprite(sprite) => &sprite.bounds,
            Primitive::SubpixelSprite(sprite) => &sprite.bounds,
            Primitive::PolychromeSprite(sprite) => &sprite.bounds,
            Primitive::Surface(surface) => &surface.bounds,
            Primitive::BackdropBlur(blur) => &blur.bounds,
            Primitive::NativeView(native_view) => &native_view.bounds,
        }
    }

    fn transformation(&self) -> TransformationMatrix {
        match self {
            Primitive::MonochromeSprite(sprite) => sprite.transformation,
            Primitive::SubpixelSprite(sprite) => sprite.transformation,
            Primitive::Shadow(_)
            | Primitive::Quad(_)
            | Primitive::Path(_)
            | Primitive::Underline(_)
            | Primitive::PolychromeSprite(_)
            | Primitive::Surface(_)
            | Primitive::BackdropBlur(_)
            | Primitive::NativeView(_) => TransformationMatrix::unit(),
        }
    }

    pub(crate) fn clipped_bounds(&self) -> Bounds<ScaledPixels> {
        self.transformation()
            .transform_bounds(*self.bounds())
            .intersect(&self.content_mask().bounds)
    }

    fn set_order(&mut self, order: DrawOrder) {
        match self {
            Primitive::Shadow(shadow) => shadow.order = order,
            Primitive::Quad(quad) => quad.order = order,
            Primitive::Path(path) => path.order = order,
            Primitive::Underline(underline) => underline.order = order,
            Primitive::MonochromeSprite(sprite) => sprite.order = order,
            Primitive::SubpixelSprite(sprite) => sprite.order = order,
            Primitive::PolychromeSprite(sprite) => sprite.order = order,
            Primitive::Surface(surface) => surface.order = order,
            Primitive::BackdropBlur(blur) => blur.order = order,
            Primitive::NativeView(view) => view.order = order,
        }
    }

    /// Whether moving the primitive's bounds and mask moves all of it.
    fn movable(&self) -> bool {
        match self {
            Primitive::Path(_) | Primitive::NativeView(_) => false,
            Primitive::MonochromeSprite(sprite) => {
                sprite.transformation == TransformationMatrix::unit()
            }
            Primitive::SubpixelSprite(sprite) => {
                sprite.transformation == TransformationMatrix::unit()
            }
            _ => true,
        }
    }

    /// Clips the primitive to `clip` as well.
    fn clip(&mut self, clip: &ContentMask<ScaledPixels>) {
        let mask = match self {
            Primitive::Shadow(shadow) => &mut shadow.content_mask,
            Primitive::Quad(quad) => &mut quad.content_mask,
            Primitive::Path(path) => &mut path.paint.content_mask,
            Primitive::Underline(underline) => &mut underline.content_mask,
            Primitive::MonochromeSprite(sprite) => &mut sprite.content_mask,
            Primitive::SubpixelSprite(sprite) => &mut sprite.content_mask,
            Primitive::PolychromeSprite(sprite) => &mut sprite.content_mask,
            Primitive::Surface(surface) => &mut surface.content_mask,
            Primitive::BackdropBlur(blur) => &mut blur.content_mask,
            Primitive::NativeView(view) => &mut view.content_mask,
        };
        mask.bounds = mask.bounds.intersect(&clip.bounds);
    }

    pub fn content_mask(&self) -> &ContentMask<ScaledPixels> {
        match self {
            Primitive::Shadow(shadow) => &shadow.content_mask,
            Primitive::Quad(quad) => &quad.content_mask,
            Primitive::Path(path) => &path.paint.content_mask,
            Primitive::Underline(underline) => &underline.content_mask,
            Primitive::MonochromeSprite(sprite) => &sprite.content_mask,
            Primitive::SubpixelSprite(sprite) => &sprite.content_mask,
            Primitive::PolychromeSprite(sprite) => &sprite.content_mask,
            Primitive::Surface(surface) => &surface.content_mask,
            Primitive::BackdropBlur(blur) => &blur.content_mask,
            Primitive::NativeView(native_view) => &native_view.content_mask,
        }
    }
}

#[cfg_attr(
    all(
        any(target_os = "linux", target_os = "freebsd"),
        not(any(feature = "x11", feature = "wayland"))
    ),
    allow(dead_code)
)]
struct BatchIterator<'a> {
    shadows_start: usize,
    shadows_iter: Peekable<slice::Iter<'a, Shadow>>,
    quads_start: usize,
    quads_iter: Peekable<slice::Iter<'a, Quad>>,
    paths_start: usize,
    paths_iter: Peekable<slice::Iter<'a, PaintedPath>>,
    underlines_start: usize,
    underlines_iter: Peekable<slice::Iter<'a, Underline>>,
    monochrome_sprites_start: usize,
    monochrome_sprites_iter: Peekable<slice::Iter<'a, MonochromeSprite>>,
    subpixel_sprites_start: usize,
    subpixel_sprites_iter: Peekable<slice::Iter<'a, SubpixelSprite>>,
    polychrome_sprites_start: usize,
    polychrome_sprites_iter: Peekable<slice::Iter<'a, PolychromeSprite>>,
    surfaces_start: usize,
    surfaces_iter: Peekable<slice::Iter<'a, PaintSurface>>,
    backdrop_blurs_start: usize,
    backdrop_blurs_iter: Peekable<slice::Iter<'a, BackdropBlur>>,
    native_views_start: usize,
    native_views_iter: Peekable<slice::Iter<'a, PaintNativeView>>,
}

impl<'a> Iterator for BatchIterator<'a> {
    type Item = PrimitiveBatch;

    fn next(&mut self) -> Option<Self::Item> {
        let mut orders_and_kinds = [
            (
                self.shadows_iter.peek().map(|s| s.order),
                PrimitiveKind::Shadow,
            ),
            (self.quads_iter.peek().map(|q| q.order), PrimitiveKind::Quad),
            (
                self.paths_iter.peek().map(|path| path.order),
                PrimitiveKind::Path,
            ),
            (
                self.underlines_iter.peek().map(|u| u.order),
                PrimitiveKind::Underline,
            ),
            (
                self.monochrome_sprites_iter.peek().map(|s| s.order),
                PrimitiveKind::MonochromeSprite,
            ),
            (
                self.subpixel_sprites_iter.peek().map(|s| s.order),
                PrimitiveKind::SubpixelSprite,
            ),
            (
                self.polychrome_sprites_iter.peek().map(|s| s.order),
                PrimitiveKind::PolychromeSprite,
            ),
            (
                self.surfaces_iter.peek().map(|s| s.order),
                PrimitiveKind::Surface,
            ),
            (
                self.backdrop_blurs_iter.peek().map(|b| b.order),
                PrimitiveKind::BackdropBlur,
            ),
            (
                self.native_views_iter
                    .peek()
                    .map(|native_view| native_view.order),
                PrimitiveKind::NativeView,
            ),
        ];
        orders_and_kinds.sort_by_key(|(order, kind)| (order.unwrap_or(u32::MAX), *kind));

        let first = orders_and_kinds[0];
        let second = orders_and_kinds[1];
        let (batch_kind, max_order_and_kind) = if first.0.is_some() {
            (first.1, (second.0.unwrap_or(u32::MAX), second.1))
        } else {
            return None;
        };

        match batch_kind {
            PrimitiveKind::Shadow => {
                let shadows_start = self.shadows_start;
                let mut shadows_end = shadows_start + 1;
                self.shadows_iter.next();
                while self
                    .shadows_iter
                    .next_if(|shadow| (shadow.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    shadows_end += 1;
                }
                self.shadows_start = shadows_end;
                Some(PrimitiveBatch::Shadows(shadows_start..shadows_end))
            }
            PrimitiveKind::Quad => {
                let quads_start = self.quads_start;
                let mut quads_end = quads_start + 1;
                self.quads_iter.next();
                while self
                    .quads_iter
                    .next_if(|quad| (quad.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    quads_end += 1;
                }
                self.quads_start = quads_end;
                Some(PrimitiveBatch::Quads(quads_start..quads_end))
            }
            PrimitiveKind::Path => {
                let paths_start = self.paths_start;
                let mut paths_end = paths_start + 1;
                self.paths_iter.next();
                while self
                    .paths_iter
                    .next_if(|path| (path.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    paths_end += 1;
                }
                self.paths_start = paths_end;
                Some(PrimitiveBatch::Paths(paths_start..paths_end))
            }
            PrimitiveKind::Underline => {
                let underlines_start = self.underlines_start;
                let mut underlines_end = underlines_start + 1;
                self.underlines_iter.next();
                while self
                    .underlines_iter
                    .next_if(|underline| (underline.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    underlines_end += 1;
                }
                self.underlines_start = underlines_end;
                Some(PrimitiveBatch::Underlines(underlines_start..underlines_end))
            }
            PrimitiveKind::MonochromeSprite => {
                let texture_id = self.monochrome_sprites_iter.peek().unwrap().tile.texture_id;
                let sprites_start = self.monochrome_sprites_start;
                let mut sprites_end = sprites_start + 1;
                self.monochrome_sprites_iter.next();
                while self
                    .monochrome_sprites_iter
                    .next_if(|sprite| {
                        (sprite.order, batch_kind) < max_order_and_kind
                            && sprite.tile.texture_id == texture_id
                    })
                    .is_some()
                {
                    sprites_end += 1;
                }
                self.monochrome_sprites_start = sprites_end;
                Some(PrimitiveBatch::MonochromeSprites {
                    texture_id,
                    range: sprites_start..sprites_end,
                })
            }
            PrimitiveKind::SubpixelSprite => {
                let texture_id = self.subpixel_sprites_iter.peek().unwrap().tile.texture_id;
                let sprites_start = self.subpixel_sprites_start;
                let mut sprites_end = sprites_start + 1;
                self.subpixel_sprites_iter.next();
                while self
                    .subpixel_sprites_iter
                    .next_if(|sprite| {
                        (sprite.order, batch_kind) < max_order_and_kind
                            && sprite.tile.texture_id == texture_id
                    })
                    .is_some()
                {
                    sprites_end += 1;
                }
                self.subpixel_sprites_start = sprites_end;
                Some(PrimitiveBatch::SubpixelSprites {
                    texture_id,
                    range: sprites_start..sprites_end,
                })
            }
            PrimitiveKind::PolychromeSprite => {
                let texture_id = self.polychrome_sprites_iter.peek().unwrap().tile.texture_id;
                let sprites_start = self.polychrome_sprites_start;
                let mut sprites_end = sprites_start + 1;
                self.polychrome_sprites_iter.next();
                while self
                    .polychrome_sprites_iter
                    .next_if(|sprite| {
                        (sprite.order, batch_kind) < max_order_and_kind
                            && sprite.tile.texture_id == texture_id
                    })
                    .is_some()
                {
                    sprites_end += 1;
                }
                self.polychrome_sprites_start = sprites_end;
                Some(PrimitiveBatch::PolychromeSprites {
                    texture_id,
                    range: sprites_start..sprites_end,
                })
            }
            PrimitiveKind::Surface => {
                let surfaces_start = self.surfaces_start;
                let mut surfaces_end = surfaces_start + 1;
                self.surfaces_iter.next();
                while self
                    .surfaces_iter
                    .next_if(|surface| (surface.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    surfaces_end += 1;
                }
                self.surfaces_start = surfaces_end;
                Some(PrimitiveBatch::Surfaces(surfaces_start..surfaces_end))
            }
            PrimitiveKind::BackdropBlur => {
                let blurs_start = self.backdrop_blurs_start;
                let mut blurs_end = blurs_start + 1;
                self.backdrop_blurs_iter.next();
                while self
                    .backdrop_blurs_iter
                    .next_if(|blur| (blur.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    blurs_end += 1;
                }
                self.backdrop_blurs_start = blurs_end;
                Some(PrimitiveBatch::BackdropBlurs(blurs_start..blurs_end))
            }
            PrimitiveKind::NativeView => {
                let native_views_start = self.native_views_start;
                let mut native_views_end = native_views_start + 1;
                self.native_views_iter.next();
                while self
                    .native_views_iter
                    .next_if(|native_view| (native_view.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    native_views_end += 1;
                }
                self.native_views_start = native_views_end;
                Some(PrimitiveBatch::NativeViews(
                    native_views_start..native_views_end,
                ))
            }
        }
    }
}

#[derive(Debug)]
#[cfg_attr(
    all(
        any(target_os = "linux", target_os = "freebsd"),
        not(any(feature = "x11", feature = "wayland"))
    ),
    allow(dead_code)
)]
#[allow(missing_docs)]
pub enum PrimitiveBatch {
    Shadows(Range<usize>),
    Quads(Range<usize>),
    Paths(Range<usize>),
    Underlines(Range<usize>),
    MonochromeSprites {
        texture_id: AtlasTextureId,
        range: Range<usize>,
    },
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    SubpixelSprites {
        texture_id: AtlasTextureId,
        range: Range<usize>,
    },
    PolychromeSprites {
        texture_id: AtlasTextureId,
        range: Range<usize>,
    },
    Surfaces(Range<usize>),
    /// Each blurs what is drawn under it so far, in turn. Renderers that
    /// cannot read back what they drew skip them.
    BackdropBlurs(Range<usize>),
    NativeViews(Range<usize>),
}

impl PrimitiveBatch {
    #[expect(missing_docs)]
    pub fn label(&self) -> String {
        match self {
            Self::Shadows(range) => format!("shadows ({})", range.len()),
            Self::Quads(range) => format!("quads ({})", range.len()),
            Self::Paths(range) => format!("paths ({})", range.len()),
            Self::Underlines(range) => format!("underlines ({})", range.len()),
            Self::MonochromeSprites { texture_id, range } => {
                format!(
                    "monochrome sprites ({}) on atlas {}",
                    range.len(),
                    texture_id.index
                )
            }
            Self::SubpixelSprites { texture_id, range } => {
                format!(
                    "subpixel sprites ({}) on atlas {}",
                    range.len(),
                    texture_id.index
                )
            }
            Self::PolychromeSprites { texture_id, range } => {
                format!(
                    "polychrome sprites ({}) on atlas {}",
                    range.len(),
                    texture_id.index
                )
            }
            Self::Surfaces(range) => format!("surfaces ({})", range.len()),
            Self::BackdropBlurs(range) => format!("backdrop blurs ({})", range.len()),
            Self::NativeViews(range) => format!("native views ({})", range.len()),
        }
    }
}

#[derive(Default, Debug, Copy, Clone)]
#[cfg_attr(test, derive(PartialEq))]
#[repr(C)]
#[expect(missing_docs)]
pub struct Quad {
    pub order: DrawOrder,
    pub border_style: BorderStyle,
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub background: Background,
    pub border_color: Hsla,
    pub corner_radii: Corners<ScaledPixels>,
    pub border_widths: Edges<ScaledPixels>,
}

impl From<Quad> for Primitive {
    fn from(quad: Quad) -> Self {
        Primitive::Quad(quad)
    }
}

#[derive(Debug, Copy, Clone)]
#[cfg_attr(test, derive(PartialEq))]
#[repr(C)]
#[expect(missing_docs)]
pub struct Underline {
    pub order: DrawOrder,
    /// The requested thickness in device pixels, before `thickness` is rounded to whole device
    /// pixels. A wavy underline's period and amplitude scale with it, so the wave keeps its
    /// logical size at every scale factor.
    pub wave_thickness: ScaledPixels,
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub color: Hsla,
    pub thickness: ScaledPixels,
    pub wavy: PaddedBool32,
}

impl From<Underline> for Primitive {
    fn from(underline: Underline) -> Self {
        Primitive::Underline(underline)
    }
}

#[derive(Debug, Copy, Clone)]
#[cfg_attr(test, derive(PartialEq))]
#[repr(C)]
#[expect(missing_docs)]
pub struct Shadow {
    pub order: DrawOrder,
    pub blur_radius: ScaledPixels,
    pub bounds: Bounds<ScaledPixels>,
    pub corner_radii: Corners<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub color: Hsla,
    pub shape_bounds: Bounds<ScaledPixels>,
    pub shape_corner_radii: Corners<ScaledPixels>,
    pub inset: PaddedBool32,
    pub pad: u32, // align to 8 bytes
}

impl From<Shadow> for Primitive {
    fn from(shadow: Shadow) -> Self {
        Primitive::Shadow(shadow)
    }
}

/// What is drawn under `bounds` so far, blurred with a Gaussian of
/// `blur_radius` (two standard deviations) and put back, clipped to the
/// rounded corners: frosted glass over the window's own content.
#[derive(Debug, Copy, Clone)]
#[repr(C)]
#[expect(missing_docs)]
pub struct BackdropBlur {
    pub order: DrawOrder,
    pub blur_radius: ScaledPixels,
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub corner_radii: Corners<ScaledPixels>,
    /// How much of the blur shows over what is under it, 0 to 1: the
    /// element's opacity.
    pub opacity: f32,
}

impl From<BackdropBlur> for Primitive {
    fn from(blur: BackdropBlur) -> Self {
        Primitive::BackdropBlur(blur)
    }
}

/// The style of a border.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[repr(C)]
pub enum BorderStyle {
    /// A solid border.
    #[default]
    Solid = 0,
    /// A dashed border.
    Dashed = 1,
}

#[derive(Copy, Clone, Debug)]
#[repr(C)]
#[expect(missing_docs)]
pub struct MonochromeSprite {
    pub order: DrawOrder,
    pub animation: SpriteAnimationId,
    pub tile: AtlasTile,
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub color: Hsla,
    pub transformation: TransformationMatrix,
}

/// Refers to an animation of the scene a sprite is inserted into.
///
/// A single `u32` so it fits the sprite's existing padding and leaves the
/// instance layout unchanged on every backend; renderers ignore it.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(transparent)]
pub struct SpriteAnimationId(u32);

impl SpriteAnimationId {
    /// No animation.
    pub const NONE: Self = Self(u32::MAX);
}

impl Default for SpriteAnimationId {
    fn default() -> Self {
        Self::NONE
    }
}

/// A [`TimedTransformation`] the window applies to a sprite right before
/// every present, so the scene can be presented again without being redrawn.
#[derive(Copy, Clone, Debug)]
pub(crate) struct SpriteAnimation {
    transformation: TimedTransformation,
    center: Point<Pixels>,
    scale_factor: f32,
    base_color: Hsla,
    sprite_index: usize,
}

impl SpriteAnimation {
    pub(crate) fn new(
        transformation: TimedTransformation,
        center: Point<Pixels>,
        scale_factor: f32,
    ) -> Self {
        Self {
            transformation,
            center,
            scale_factor,
            base_color: Hsla::default(),
            sprite_index: usize::MAX,
        }
    }
}

impl From<MonochromeSprite> for Primitive {
    fn from(sprite: MonochromeSprite) -> Self {
        Primitive::MonochromeSprite(sprite)
    }
}

#[derive(Copy, Clone, Debug)]
#[repr(C)]
#[expect(missing_docs)]
pub struct SubpixelSprite {
    pub order: DrawOrder,
    pub pad: u32, // align to 8 bytes
    pub tile: AtlasTile,
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub color: Hsla,
    pub transformation: TransformationMatrix,
}

impl From<SubpixelSprite> for Primitive {
    fn from(sprite: SubpixelSprite) -> Self {
        Primitive::SubpixelSprite(sprite)
    }
}

#[derive(Copy, Clone, Debug)]
#[repr(C)]
#[expect(missing_docs)]
pub struct PolychromeSprite {
    pub order: DrawOrder,
    pub pad: u32,
    pub tile: AtlasTile,
    pub grayscale: PaddedBool32,
    pub opacity: f32,
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub corner_radii: Corners<ScaledPixels>,
}

impl From<PolychromeSprite> for Primitive {
    fn from(sprite: PolychromeSprite) -> Self {
        Primitive::PolychromeSprite(sprite)
    }
}

#[derive(Clone, Debug)]
#[allow(missing_docs)]
pub struct PaintSurface {
    pub order: DrawOrder,
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub image_buffer: objc2_core_foundation::CFRetained<objc2_core_video::CVPixelBuffer>,
}

impl From<PaintSurface> for Primitive {
    fn from(surface: PaintSurface) -> Self {
        Primitive::Surface(surface)
    }
}

/// Identifies a [`crate::Hitbox`] within its window.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct HitboxId(u64);

impl HitboxId {
    pub(crate) const FIRST: Self = Self(0);

    pub(crate) fn next(self) -> Self {
        Self(self.0.wrapping_add(1))
    }

    /// A placeholder for tests where the identity of the hitbox does not matter.
    #[cfg(any(test, feature = "test-support"))]
    pub const fn placeholder() -> Self {
        Self::FIRST
    }
}

/// Identifies a [`crate::NativeView`] within its window.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct NativeViewId(u64);

impl NativeViewId {
    pub(crate) const FIRST: Self = Self(0);

    pub(crate) fn next(self) -> Self {
        Self(self.0 + 1)
    }

    /// Makes an ID for a test that needs one without a window to attach a view to.
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_test(id: u64) -> Self {
        Self(id)
    }
}

/// Where a platform view shows through the scene.
///
/// The view sits beneath the window's rendered content, so the renderer
/// erases everything painted earlier within these bounds, and everything
/// painted later covers the view. The view is therefore treated as opaque.
#[derive(Clone, Copy, Debug)]
pub struct PaintNativeView {
    /// The view's position among the scene's other primitives.
    pub order: DrawOrder,
    /// The view these bounds belong to.
    pub id: NativeViewId,
    /// The hitbox that decides whether a mouse position reaches the view.
    pub hitbox_id: HitboxId,
    /// Where the view is laid out, before clipping.
    pub bounds: Bounds<ScaledPixels>,
    /// The clip applied to the view.
    pub content_mask: ContentMask<ScaledPixels>,
    /// The color to show where the view has not caught up with these bounds,
    /// or a transparent color for none.
    pub background: Hsla,
}

impl From<PaintNativeView> for Primitive {
    fn from(native_view: PaintNativeView) -> Self {
        Primitive::NativeView(native_view)
    }
}

#[derive(Clone, Copy, Debug)]
#[cfg_attr(test, derive(PartialEq))]
#[repr(C)]
#[expect(missing_docs)]
pub struct PathPaint {
    /// The path's bounds, in device pixels.
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub color: Background,
    pub even_odd: PaddedBool32,
    pub pad: u32, // align to 8 bytes
}

#[derive(Clone, Debug)]
#[cfg_attr(test, derive(PartialEq))]
#[expect(missing_docs)]
pub struct PaintedPath {
    order: DrawOrder,
    bounds: Bounds<ScaledPixels>,
    tiles: Rc<PathTiles>,
    paint: PathPaint,
}

#[expect(missing_docs)]
impl PaintedPath {
    /// Bins `path` into tiles, to be filled with `color` within `content_mask`.
    pub fn new(
        path: Path,
        scale_factor: f32,
        content_mask: ContentMask<Pixels>,
        color: Background,
    ) -> Self {
        let content_mask = content_mask.scale(scale_factor);
        let mut tiles = path.bin(scale_factor);
        tiles.retain_visible(content_mask.bounds);
        let paint = PathPaint {
            bounds: tiles.bounds(),
            content_mask,
            color,
            even_odd: path.even_odd().into(),
            pad: 0,
        };
        Self {
            order: 0,
            bounds: tiles.painted_bounds(),
            tiles: Rc::new(tiles),
            paint,
        }
    }

    pub fn tile_count(&self) -> usize {
        self.tiles.tiles().len()
    }

    pub fn clipped_bounds(&self) -> Bounds<ScaledPixels> {
        self.bounds.intersect(&self.paint.content_mask.bounds)
    }

    pub fn append_to(
        &self,
        paints: &mut Vec<PathPaint>,
        curves: &mut Vec<PathCurve>,
        tiles: &mut Vec<PathTile>,
    ) {
        let paint_index = paints.len() as u32;
        let curve_start = curves.len() as u32;
        paints.push(self.paint);
        curves.extend_from_slice(self.tiles.curves());
        tiles.extend(self.tiles.tiles().iter().map(|tile| PathTile {
            paint: paint_index,
            curve_start: curve_start + tile.curve_start,
            ..*tile
        }));
    }
}

impl From<PaintedPath> for Primitive {
    fn from(path: PaintedPath) -> Self {
        Primitive::Path(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{point, size};

    fn square(x: f32) -> Bounds<ScaledPixels> {
        Bounds {
            origin: point(ScaledPixels(x), ScaledPixels(0.)),
            size: size(ScaledPixels(10.), ScaledPixels(10.)),
        }
    }

    fn quad(x: f32) -> Quad {
        Quad {
            bounds: square(x),
            content_mask: ContentMask { bounds: square(x) },
            ..Default::default()
        }
    }

    fn underline(x: f32) -> Underline {
        Underline {
            order: 0,
            wave_thickness: ScaledPixels(1.),
            bounds: square(x),
            content_mask: ContentMask { bounds: square(x) },
            color: Hsla::default(),
            thickness: ScaledPixels(1.),
            wavy: false.into(),
        }
    }

    #[test]
    fn counts_finished_instances_not_layer_commands_or_batches() {
        let mut scene = Scene::default();
        scene.push_layer();
        scene.insert_primitive(quad(0.));
        scene.insert_primitive(quad(100.));
        scene.insert_primitive(underline(200.));
        scene.pop_layer();
        scene.finish();
        let counts = scene.primitive_counts();
        assert_eq!(counts.quads, 2);
        assert_eq!(counts.underlines, 1);
        assert_eq!(counts.total(), 3);
        scene.clear();
        assert_eq!(scene.primitive_counts().total(), 0);
    }

    fn batch_labels(scene: &mut Scene) -> Vec<String> {
        scene.finish();
        scene.batches().map(|batch| batch.label()).collect()
    }

    fn draw_orders(scene: &Scene) -> [Vec<DrawOrder>; 3] {
        [
            scene.quads.iter().map(|quad| quad.order).collect(),
            scene
                .underlines
                .iter()
                .map(|underline| underline.order)
                .collect(),
            scene.native_views.iter().map(|view| view.order).collect(),
        ]
    }

    #[test]
    fn a_native_view_in_a_layer_is_covered_by_what_the_layer_paints_after_it() {
        let mut scene = Scene::default();
        scene.push_layer();
        scene.insert_primitive(quad(0.));
        scene.insert_primitive(PaintNativeView {
            order: 0,
            id: NativeViewId::for_test(1),
            hitbox_id: HitboxId::placeholder(),
            bounds: square(0.),
            content_mask: ContentMask { bounds: square(0.) },
            background: Hsla::default(),
        });
        scene.insert_primitive(quad(0.));
        // A quad beside the view shares nothing with it, so it isn't held back.
        scene.insert_primitive(quad(20.));
        scene.pop_layer();
        assert_eq!(
            batch_labels(&mut scene),
            ["quads (1)", "native views (1)", "quads (2)"]
        );
    }

    #[test]
    fn a_native_view_painted_twice_is_kept_where_it_was_painted_first() {
        let native_view = |hitbox_id: HitboxId, x: f32| PaintNativeView {
            order: 0,
            id: NativeViewId::for_test(1),
            hitbox_id,
            bounds: square(x),
            content_mask: ContentMask { bounds: square(x) },
            background: Hsla::default(),
        };
        let first_hitbox = HitboxId::placeholder();
        let second_hitbox = first_hitbox.next();
        let mut scene = Scene::default();
        // The quad can't be drawn with the underline it covers, so the first
        // occurrence, painted over both, is drawn after the second, which
        // overlaps nothing.
        scene.insert_primitive(underline(0.));
        scene.insert_primitive(quad(0.));
        scene.insert_primitive(native_view(first_hitbox, 0.));
        scene.insert_primitive(native_view(second_hitbox, 20.));
        scene.finish();

        let shown = scene
            .native_views
            .iter()
            .map(|native_view| native_view.bounds)
            .collect::<Vec<_>>();
        assert_eq!(shown, [square(0.)]);
    }

    #[test]
    fn layers_are_drawn_in_paint_order() {
        // A quad painted after a layer goes above it.
        let mut scene = Scene::default();
        scene.insert_primitive(quad(0.));
        scene.push_layer();
        scene.insert_primitive(underline(0.));
        scene.insert_primitive(underline(5.));
        scene.pop_layer();
        scene.insert_primitive(quad(5.));
        assert_eq!(
            batch_labels(&mut scene),
            ["quads (1)", "underlines (2)", "quads (1)"]
        );

        // A layer goes above the layer painted before it.
        let mut scene = Scene::default();
        scene.push_layer();
        scene.insert_primitive(underline(0.));
        scene.pop_layer();
        scene.push_layer();
        scene.insert_primitive(quad(5.));
        scene.pop_layer();
        assert_eq!(batch_labels(&mut scene), ["underlines (1)", "quads (1)"]);
    }

    #[test]
    fn nested_layers_are_drawn_above_their_parents() {
        // A layer has one draw order, so what it paints after a nested layer
        // still goes below that layer.
        let mut scene = Scene::default();
        scene.push_layer();
        scene.insert_primitive(underline(0.));
        scene.push_layer();
        scene.insert_primitive(quad(5.));
        scene.pop_layer();
        scene.insert_primitive(underline(5.));
        scene.pop_layer();
        assert_eq!(batch_labels(&mut scene), ["underlines (2)", "quads (1)"]);

        // The same holds when the nested layer shares its parent's order.
        let mut scene = Scene::default();
        scene.push_layer();
        scene.insert_primitive(quad(0.));
        scene.push_layer();
        scene.insert_primitive(quad(5.));
        scene.pop_layer();
        scene.insert_primitive(quad(8.));
        scene.pop_layer();
        assert_eq!(batch_labels(&mut scene), ["quads (3)"]);
        assert_eq!(
            scene
                .quads
                .iter()
                .map(|quad| quad.bounds)
                .collect::<Vec<_>>(),
            [square(0.), square(8.), square(5.)]
        );

        // A layer goes above the layers nested in the layer before it.
        let mut scene = Scene::default();
        scene.push_layer();
        scene.push_layer();
        scene.insert_primitive(underline(0.));
        scene.pop_layer();
        scene.pop_layer();
        scene.push_layer();
        scene.insert_primitive(quad(5.));
        scene.pop_layer();
        assert_eq!(batch_labels(&mut scene), ["underlines (1)", "quads (1)"]);
    }

    #[test]
    fn replayed_layers_preserve_batching_across_frames() {
        let native_view = PaintNativeView {
            order: 0,
            id: NativeViewId::for_test(1),
            hitbox_id: HitboxId::placeholder(),
            bounds: square(0.),
            content_mask: ContentMask { bounds: square(0.) },
            background: Hsla::default(),
        };

        let mut direct = Scene::default();
        direct.insert_primitive(quad(0.));
        // Flat layer (fast path on replay).
        direct.push_layer();
        direct.insert_primitive(underline(0.));
        direct.insert_primitive(underline(5.));
        direct.pop_layer();
        // Empty layer.
        direct.push_layer();
        direct.pop_layer();
        // Nested layer (fallback path on replay).
        direct.push_layer();
        direct.insert_primitive(underline(0.));
        direct.push_layer();
        direct.insert_primitive(quad(5.));
        direct.pop_layer();
        direct.insert_primitive(underline(5.));
        direct.pop_layer();
        // Layer with a native view (fallback path on replay).
        direct.push_layer();
        direct.insert_primitive(quad(0.));
        direct.insert_primitive(native_view);
        direct.insert_primitive(quad(0.));
        direct.pop_layer();

        let mut operations: Vec<PaintOperation<()>> = Vec::new();
        let mut open_layers: Vec<OpenLayer> = Vec::new();
        let push_layer = |ops: &mut Vec<PaintOperation<()>>, layers: &mut Vec<OpenLayer>| {
            if let Some(outer) = layers.last_mut() {
                outer.invalidate();
            }
            layers.push(OpenLayer::new(ops.len()));
            ops.push(PaintOperation::StartLayer);
        };
        let push_primitive = |ops: &mut Vec<PaintOperation<()>>,
                              layers: &mut Vec<OpenLayer>,
                              primitive: Primitive| {
            let clipped = primitive.clipped_bounds();
            if let Some(layer) = layers.last_mut() {
                layer.record_primitive(&primitive, clipped);
            }
            ops.push(PaintOperation::Primitive(primitive));
        };
        let pop_layer = |ops: &mut Vec<PaintOperation<()>>, layers: &mut Vec<OpenLayer>| {
            if let Some(layer) = layers.pop() {
                layer.finish(ops);
            }
            ops.push(PaintOperation::EndLayer);
        };

        push_primitive(&mut operations, &mut open_layers, quad(0.).into());
        // Flat layer (collapsed into FlatLayer header).
        push_layer(&mut operations, &mut open_layers);
        push_primitive(&mut operations, &mut open_layers, underline(0.).into());
        push_primitive(&mut operations, &mut open_layers, underline(5.).into());
        pop_layer(&mut operations, &mut open_layers);
        assert!(matches!(operations[1], PaintOperation::FlatLayer(_)));
        // Empty layer (collapsed into empty FlatLayer header).
        push_layer(&mut operations, &mut open_layers);
        pop_layer(&mut operations, &mut open_layers);
        // Nested layer (stays StartLayer).
        push_layer(&mut operations, &mut open_layers);
        push_primitive(&mut operations, &mut open_layers, underline(0.).into());
        push_layer(&mut operations, &mut open_layers);
        push_primitive(&mut operations, &mut open_layers, quad(5.).into());
        pop_layer(&mut operations, &mut open_layers);
        push_primitive(&mut operations, &mut open_layers, underline(5.).into());
        pop_layer(&mut operations, &mut open_layers);
        // Layer with a native view (stays StartLayer).
        push_layer(&mut operations, &mut open_layers);
        push_primitive(&mut operations, &mut open_layers, quad(0.).into());
        push_primitive(&mut operations, &mut open_layers, native_view.into());
        push_primitive(&mut operations, &mut open_layers, quad(0.).into());
        pop_layer(&mut operations, &mut open_layers);

        let expected = batch_labels(&mut direct);

        // Replay twice in a row to verify repeated replays preserve batching.
        for _ in 0..2 {
            let mut replayed = Scene::default();
            replayed.replay_operations(&operations, &mut |_, _| {});
            assert_eq!(batch_labels(&mut replayed), expected);
            assert_eq!(draw_orders(&replayed), draw_orders(&direct));
        }

        // Replaying a flat layer inside an already-open layer falls back cleanly.
        let mut nested = Scene::default();
        nested.push_layer();
        nested.replay_operations(&operations, &mut |_, _| {});
        nested.pop_layer();
        nested.finish();
        assert_eq!(nested.quads.len(), direct.quads.len());
        assert_eq!(nested.underlines.len(), direct.underlines.len());
        assert_eq!(nested.native_views.len(), direct.native_views.len());
    }
}
