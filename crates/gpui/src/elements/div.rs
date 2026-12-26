//! Div is the central, reusable element that most GPUI trees will be built from.
//! It functions as a container for other elements, and provides a number of
//! useful features for laying out and styling its children as well as binding
//! mouse events and action handlers. It is meant to be similar to the HTML `<div>`
//! element, but for GPUI.
//!
//! # Build your own div
//!
//! GPUI does not directly provide APIs for stateful, multi step events like `click`
//! and `drag`. We want GPUI users to be able to build their own abstractions for
//! their own needs. However, as a UI framework, we're also obliged to provide some
//! building blocks to make the process of building your own elements easier.
//! For this we have the [`Interactivity`] and the [`StyleRefinement`] structs, as well
//! as several associated traits. Together, these provide the full suite of Dom-like events
//! and Tailwind-like styling that you can use to build your own custom elements. Div is
//! constructed by combining these two systems into an all-in-one element.

use crate::{
    AnyElement, App, Bounds, Display, Element, ElementId, GlobalElementId, Hitbox,
    ImageCacheProvider, InspectorElementId, InteractiveElement, Interactivity, LayoutId,
    ParentElement, Pixels, Point, ScrollHandle, Style, StyleRefinement, Styled, Window,
    element::{ElementBox, element_box},
    point, size,
};
use smallvec::SmallVec;
use std::{cell::RefCell, rc::Rc};

#[cfg(feature = "stacker")]
type StackSafe<T> = stacksafe::StackSafe<T>;
#[cfg(not(feature = "stacker"))]
type StackSafe<T> = T;

/// Construct a new [`Div`] element
#[track_caller]
pub fn div() -> Div {
    Div {
        interactivity: Interactivity::boxed(),
        children: SmallVec::default(),
        prepaint_listener: None,
        image_cache: None,
        prepaint_order_fn: None,
        cull_offscreen: false,
    }
}

type PrepaintListener = dyn Fn(Vec<Bounds<Pixels>>, &mut Window, &mut App);
type PrepaintOrder = dyn Fn(&mut Window, &mut App) -> SmallVec<[usize; 8]>;

/// A [`Div`] element, the all-in-one element for building complex UIs in GPUI
pub struct Div {
    // Kept out of line because builder methods move the `Div` by value on every call,
    // and `Interactivity` is over a kilobyte.
    interactivity: ElementBox<Interactivity>,
    children: SmallVec<[StackSafe<AnyElement>; 2]>,
    prepaint_listener: Option<ElementBox<PrepaintListener>>,
    image_cache: Option<ElementBox<dyn ImageCacheProvider>>,
    prepaint_order_fn: Option<ElementBox<PrepaintOrder>>,
    cull_offscreen: bool,
}

impl Div {
    /// Lay out only what is in this scroll view and a margin around it: an
    /// element inside it that was wholly outside in the last frame is laid
    /// out as an empty box of its last size, and not painted. Needs an id;
    /// see `crate::cull`.
    pub fn cull_offscreen(mut self) -> Self {
        self.cull_offscreen = true;
        self
    }

    /// Lets a scroll that moves only this scroll view show the last frame
    /// with the content moved, instead of the view rendering again; see
    /// `crate::scroll_replay`. A view that culls paints a band around
    /// itself for that and replays while the band covers it; one that does
    /// not paints all of its content, so keep it to short content, such as
    /// a row that scrolls sideways. One inside another moves with it.
    ///
    /// `moved` is told each offset a scroll moves the view to, and says
    /// whether the view has to render after all: it does when anything it
    /// renders, besides the content's place, follows the offset.
    pub fn replay_scroll(
        mut self,
        moved: impl Fn(Point<Pixels>, &mut Window, &mut App) -> bool + 'static,
    ) -> Self {
        self.interactivity.scroll_replay = Some(Rc::new(moved));
        self
    }

    /// Moves this element's children by `handle`'s vertical offset, and records
    /// them as a movable region so a replayed scroll frame can translate them
    /// in lockstep without re-rendering the view; see `crate::scroll_replay`.
    pub fn replay_offset(mut self, handle: &ScrollHandle) -> Self {
        self.interactivity.replay_offset = Some(handle.offset_cell());
        self
    }

    /// Add a listener to be called when the children of this `Div` are prepainted.
    /// This allows you to store the [`Bounds`] of the children for later use.
    pub fn on_children_prepainted(
        mut self,
        listener: impl Fn(Vec<Bounds<Pixels>>, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.prepaint_listener = Some(element_box!(listener, PrepaintListener));
        self
    }

    /// Add an image cache at the location of this div in the element tree.
    pub fn image_cache(mut self, cache: impl ImageCacheProvider) -> Self {
        self.image_cache = Some(element_box!(cache, dyn ImageCacheProvider));
        self
    }

    /// Specify a function that determines the order in which children are prepainted.
    ///
    /// The function is called at prepaint time and should return a vector of child indices
    /// in the desired prepaint order. Each index should appear exactly once.
    ///
    /// This is useful when the prepaint of one child affects state that another child reads.
    /// For example, in split editor views, the editor with an autoscroll request should
    /// be prepainted first so its scroll position update is visible to the other editor.
    pub fn with_dynamic_prepaint_order(
        mut self,
        order_fn: impl Fn(&mut Window, &mut App) -> SmallVec<[usize; 8]> + 'static,
    ) -> Self {
        self.prepaint_order_fn = Some(element_box!(order_fn, PrepaintOrder));
        self
    }
}

/// A frame state for a `Div` element, which contains layout IDs for its children.
///
/// This struct is used internally by the `Div` element to manage the layout state of its children
/// during the UI update cycle. It holds a small vector of `LayoutId` values, each corresponding to
/// a child element of the `Div`. These IDs are used to query the layout engine for the computed
/// bounds of the children after the layout phase is complete.
pub struct DivFrameState {
    child_layout_ids: SmallVec<[LayoutId; 2]>,
    cull: Option<DivCull>,
    cached_style: Option<Style>,
}

/// A [`Div`]'s part in a scroll view that culls: the key its children's
/// keys are made from, which of them are left out, and the view's state
/// when the div is the view.
struct DivCull {
    key: u64,
    left_out: SmallVec<[bool; 2]>,
    view: Option<Rc<RefCell<crate::cull::CullState>>>,
    /// The memory of the view this div is in, or is.
    scope: Option<Rc<RefCell<crate::cull::CullState>>>,
}

impl Styled for Div {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.interactivity.base_style
    }
}

impl InteractiveElement for Div {
    fn interactivity(&mut self) -> &mut Interactivity {
        &mut self.interactivity
    }
}

impl ParentElement for Div {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        #[cfg(feature = "stacker")]
        self.children
            .extend(elements.into_iter().map(StackSafe::new));
        #[cfg(not(feature = "stacker"))]
        self.children.extend(elements);
    }
}

impl Element for Div {
    type RequestLayoutState = DivFrameState;
    type PrepaintState = Option<Hitbox>;

    fn id(&self) -> Option<ElementId> {
        self.interactivity.element_id.clone()
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        self.interactivity.source_location()
    }

    fn a11y_role(&self) -> Option<accesskit::Role> {
        // Nodes with `GenericContainer` should never be reported to accesskit.
        // Equivalent to an HTML div with no role.
        self.interactivity
            .override_role
            .filter(|role| *role != accesskit::Role::GenericContainer)
    }

    fn write_a11y_info(&self, node: &mut accesskit::Node) {
        self.interactivity.write_a11y_info(node);
    }

    fn a11y_synthetic_children(
        &mut self,
        _prepaint: &mut Self::PrepaintState,
        builder: &mut crate::A11ySubtreeBuilder,
    ) {
        if let Some(f) = self.interactivity.a11y_synthetic_children.take() {
            f(builder);
        }
    }

    #[cfg_attr(feature = "stacker", stacksafe::stacksafe)]
    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut child_layout_ids = SmallVec::new();
        let image_cache = self
            .image_cache
            .as_mut()
            .map(|provider| provider.provide(window, cx));

        // This div's key, as its parent set it; a view starts its own.
        let own_key = window.cull.key;
        let view = match global_id {
            Some(global_id) if self.cull_offscreen => Some(window.with_element_state(
                global_id,
                |state: Option<Rc<RefCell<crate::cull::CullState>>>, _| {
                    let state = state.unwrap_or_default();
                    (state.clone(), state)
                },
            )),
            _ => None,
        };
        if let Some(view) = view.as_ref() {
            let replaying = self.interactivity.scroll_replay.is_some();
            view.borrow_mut().set_replaying(replaying);
        }
        let mut cull = None;
        // Where the view is scrolled to now, when its handle says.
        let offset = self
            .interactivity
            .tracked_scroll_handle
            .as_ref()
            .map(|handle| handle.offset());

        let mut cached_style = None;
        let can_cache_style = !self.interactivity.has_dynamic_style() && !cx.has_active_drag();

        let layout_id = window.with_image_cache(image_cache, |window| {
            self.interactivity.request_layout(
                global_id,
                inspector_id,
                window,
                cx,
                |style, window, cx| {
                    let layout_id = window.with_text_style(style.text_style().cloned(), |window| {
                        if let Some(view) = view.clone() {
                            window.cull.enter_layout(view, offset);
                        }
                        if window.cull.active() {
                            let key = if view.is_some() {
                                crate::cull::ROOT_KEY
                            } else {
                                own_key
                            };
                            // A div that orders its prepaint lays out everything.
                            let may_leave_out = self.prepaint_order_fn.is_none();
                            let mut left_out = SmallVec::with_capacity(self.children.len());
                            child_layout_ids = self
                                .children
                                .iter_mut()
                                .enumerate()
                                .map(|(index, child)| {
                                    let child_key = crate::cull::child_key(key, index);
                                    let gone = may_leave_out
                                        .then(|| window.cull.left_out(child_key))
                                        .flatten();
                                    left_out.push(gone.is_some());
                                    match gone {
                                        Some((bounds, margin)) => {
                                            window.request_layout(empty_box(bounds, margin), [], cx)
                                        }
                                        None => {
                                            window.cull.key = child_key;
                                            child.request_layout(window, cx)
                                        }
                                    }
                                })
                                .collect::<SmallVec<_>>();
                            window.cull.key = own_key;
                            cull = Some(DivCull {
                                key,
                                left_out,
                                view: view.clone(),
                                scope: window.cull.current(),
                            });
                        } else {
                            child_layout_ids = self
                                .children
                                .iter_mut()
                                .map(|child| child.request_layout(window, cx))
                                .collect::<SmallVec<_>>();
                        }
                        if view.is_some() {
                            window.cull.leave();
                        }
                        window.request_layout_ref(&style, child_layout_ids.iter().copied(), cx)
                    });
                    if can_cache_style {
                        cached_style = Some(style);
                    }
                    layout_id
                },
            )
        });

        (
            layout_id,
            DivFrameState {
                child_layout_ids,
                cull,
                cached_style,
            },
        )
    }

    #[cfg_attr(feature = "stacker", stacksafe::stacksafe)]
    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Hitbox> {
        let image_cache = self
            .image_cache
            .as_mut()
            .map(|provider| provider.provide(window, cx));

        let has_prepaint_listener = self.prepaint_listener.is_some();
        let mut children_bounds = Vec::with_capacity(if has_prepaint_listener {
            request_layout.child_layout_ids.len()
        } else {
            0
        });

        let mut child_min = point(Pixels::MAX, Pixels::MAX);
        let mut child_max = Point::default();
        self.interactivity
            .update_scroll_anchor(bounds.origin, window);
        let content_size = if request_layout.child_layout_ids.is_empty() {
            if let Some(handle) = &self.interactivity.tracked_scroll_handle {
                handle.set_children(Vec::new());
            }
            bounds.size
        } else if let Some(scroll_handle) = self.interactivity.tracked_scroll_handle.as_ref() {
            let mut children = Vec::with_capacity(request_layout.child_layout_ids.len());
            for child_layout_id in &request_layout.child_layout_ids {
                let child_bounds = window.layout_bounds(*child_layout_id);
                child_min = child_min.min(&child_bounds.origin);
                child_max = child_max.max(&child_bounds.bottom_right());
                children.push(child_bounds);
            }
            scroll_handle.set_children(children);
            (child_max - child_min).into()
        } else {
            for child_layout_id in &request_layout.child_layout_ids {
                let child_bounds = window.layout_bounds(*child_layout_id);
                child_min = child_min.min(&child_bounds.origin);
                child_max = child_max.max(&child_bounds.bottom_right());

                if has_prepaint_listener {
                    children_bounds.push(child_bounds);
                }
            }
            (child_max - child_min).into()
        };

        // A replaying scroll view's offset, and its band when it culls; one
        // that does not, inside one that does, keeps all its children, as
        // culling leaves out only what is above or below that one.
        let replay = self
            .interactivity
            .scroll_replay
            .as_ref()
            .and(self.interactivity.scroll_offset.clone())
            .map(|offset| {
                let band = request_layout
                    .cull
                    .as_ref()
                    .and_then(|cull| cull.view.as_ref())
                    .map(|view| view.borrow().band(bounds));
                (band, offset)
            });
        let replay_offset = self
            .interactivity
            .replay_offset
            .clone()
            .filter(|_| replay.is_none());

        self.interactivity.prepaint_with_style(
            global_id,
            inspector_id,
            bounds,
            content_size,
            request_layout.cached_style.as_ref(),
            window,
            cx,
            |style, scroll_offset, hitbox, window, cx| {
                // skip children
                if style.display == Display::None {
                    return hitbox;
                }

                let extra_offset = replay_offset
                    .as_ref()
                    .map(|offset| offset.borrow().map(Pixels::from))
                    .unwrap_or_default();

                window.with_image_cache(image_cache, |window| {
                    window.with_element_offset(scroll_offset + extra_offset, |window| {
                        if let Some(cull) = request_layout.cull.as_mut() {
                            let children = &mut self.children;
                            let order_fn = self.prepaint_order_fn.as_deref();
                            let layout_ids = &request_layout.child_layout_ids;
                            let mut prepaint = |window: &mut Window| {
                                prepaint_culled(
                                    children,
                                    layout_ids,
                                    cull,
                                    order_fn,
                                    bounds,
                                    scroll_offset,
                                    window,
                                    cx,
                                )
                            };
                            match replay {
                                Some((band, offset)) => window.prepaint_scroll_region(
                                    &offset,
                                    scroll_offset,
                                    band,
                                    prepaint,
                                ),
                                None => match replay_offset {
                                    Some(offset_cell) => window.prepaint_scroll_region(
                                        &offset_cell,
                                        extra_offset,
                                        None,
                                        prepaint,
                                    ),
                                    None => prepaint(window),
                                },
                            }
                        } else {
                            let children = &mut self.children;
                            let order_fn = self.prepaint_order_fn.as_deref();
                            let prepaint = |window: &mut Window| {
                                if let Some(order_fn) = order_fn {
                                    let order = order_fn(window, cx);
                                    for idx in order {
                                        if let Some(child) = children.get_mut(idx) {
                                            child.prepaint(window, cx);
                                        }
                                    }
                                } else {
                                    for child in children {
                                        child.prepaint(window, cx);
                                    }
                                }
                            };
                            match (replay, replay_offset) {
                                (Some((_, offset)), _) => window.prepaint_scroll_region(
                                    &offset,
                                    scroll_offset,
                                    None,
                                    prepaint,
                                ),
                                (None, Some(offset_cell)) => window.prepaint_scroll_region(
                                    &offset_cell,
                                    extra_offset,
                                    None,
                                    prepaint,
                                ),
                                (None, None) => prepaint(window),
                            }
                        }
                    });

                    if let Some(listener) = self.prepaint_listener.as_ref() {
                        listener(children_bounds, window, cx);
                    }
                });

                hitbox
            },
        )
    }

    #[cfg_attr(feature = "stacker", stacksafe::stacksafe)]
    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        hitbox: &mut Option<Hitbox>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let cull = request_layout.cull.as_ref();
        let image_cache = self
            .image_cache
            .as_mut()
            .map(|provider| provider.provide(window, cx));
        let replay = self
            .interactivity
            .scroll_replay
            .as_ref()
            .and(self.interactivity.scroll_offset.clone())
            .or_else(|| self.interactivity.replay_offset.clone());

        window.with_image_cache(image_cache, |window| {
            self.interactivity.paint_with_style(
                global_id,
                inspector_id,
                bounds,
                hitbox.as_ref(),
                request_layout.cached_style.as_ref(),
                window,
                cx,
                |style, window, cx| {
                    // skip children
                    if style.display == Display::None {
                        return;
                    }

                    let children = &mut self.children;
                    let mut paint = |window: &mut Window| {
                        for (index, child) in children.iter_mut().enumerate() {
                            let Some(cull) = cull else {
                                child.paint(window, cx);
                                continue;
                            };
                            if cull.left_out[index] {
                                continue;
                            }
                            let inserted = window.rendered_frame.records.tab_stops_inserted();
                            child.paint(window, cx);
                            if window.rendered_frame.records.tab_stops_inserted() != inserted
                                && let Some(scope) = cull.scope.as_ref()
                            {
                                scope
                                    .borrow_mut()
                                    .keep(crate::cull::child_key(cull.key, index));
                            }
                        }
                    };
                    match replay.as_ref() {
                        Some(offset) => window.paint_scroll_region(offset, paint),
                        None => paint(window),
                    }
                },
            )
        });
    }
}

/// The empty box a left-out child is laid out as: its last size and margins.
fn empty_box(bounds: Bounds<Pixels>, margin: crate::Edges<Pixels>) -> Style {
    let mut style = Style::default();
    style.size = size(bounds.size.width.into(), bounds.size.height.into());
    style.margin = crate::Edges {
        top: margin.top.into(),
        right: margin.right.into(),
        bottom: margin.bottom.into(),
        left: margin.left.into(),
    };
    style.flex_grow = 0.;
    style.flex_shrink = 0.;
    style
}

/// Prepaints a culling div's children: remembers where each one is, lays out
/// one left out that landed in view after all in its box's place, and skips
/// the others.
fn prepaint_culled(
    children: &mut SmallVec<[StackSafe<AnyElement>; 2]>,
    child_layout_ids: &[LayoutId],
    cull: &mut DivCull,
    order_fn: Option<&PrepaintOrder>,
    bounds: Bounds<Pixels>,
    scroll_offset: Point<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    use crate::cull::{Slot, child_key};
    if let Some(view) = cull.view.clone() {
        window.cull.enter_prepaint(view, bounds, scroll_offset);
    }
    let own_key = window.cull.key;
    let order: SmallVec<[usize; 8]> = match order_fn {
        Some(order_fn) => order_fn(window, cx),
        None => (0..children.len()).collect(),
    };
    for index in order {
        let Some(child) = children.get_mut(index) else {
            continue;
        };
        let key = child_key(cull.key, index);
        let placed = window.layout_bounds(child_layout_ids[index]);
        let margin = window.flow_margin(child_layout_ids[index]);
        window.cull.key = key;
        if cull.left_out[index] {
            if window.cull.still_outside(placed) {
                if let Some(margin) = margin {
                    window.cull.record(
                        key,
                        Slot::Placed {
                            bounds: placed,
                            margin,
                        },
                    );
                }
                continue;
            }
            // Something moved it into view: lay it out where its box is.
            let available = size(
                crate::AvailableSpace::Definite(placed.size.width),
                crate::AvailableSpace::MinContent,
            );
            let laid = child.layout_as_root(available, window, cx);
            let focused = child.prepaint_at(placed.origin, window, cx).is_some();
            cull.left_out[index] = false;
            let slot = match margin {
                Some(margin) if !focused => Slot::Placed {
                    bounds: Bounds::new(placed.origin, laid),
                    margin,
                },
                _ => Slot::Kept,
            };
            window.cull.record(key, slot);
            continue;
        }
        let focused = child.prepaint(window, cx).is_some();
        let slot = match margin {
            Some(margin) if !focused => Slot::Placed {
                bounds: placed,
                margin,
            },
            _ => Slot::Kept,
        };
        window.cull.record(key, slot);
    }
    window.cull.key = own_key;
    if cull.view.is_some() {
        window.cull.leave();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AnyWindowHandle, AppContext as _, Context, InputEvent as _, IntoElement, Render,
        ScrollEvent, StatefulInteractiveElement as _, TestAppContext, TouchEvent, TouchId, canvas,
        point, px,
    };
    use std::{
        cell::{Cell, RefCell},
        ops::ControlFlow,
        rc::Rc,
    };

    struct CulledRows {
        scroll_handle: ScrollHandle,
        painted: Rc<RefCell<Vec<usize>>>,
        first_row_gone: Rc<Cell<bool>>,
    }

    impl Render for CulledRows {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let first_row_gone = self.first_row_gone.get();
            div().size_full().child(
                div()
                    .cull_offscreen()
                    .id("rows")
                    .h(px(500.))
                    .w(px(100.))
                    .flex()
                    .flex_col()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll_handle)
                    .children((0..100).map(|index| {
                        let painted = self.painted.clone();
                        let height = if index == 0 && first_row_gone {
                            px(0.)
                        } else {
                            px(50.)
                        };
                        div().flex_none().w_full().h(height).child(
                            canvas(
                                |_, _, _| {},
                                move |_, _, _, _| painted.borrow_mut().push(index),
                            )
                            .size_full(),
                        )
                    })),
            )
        }
    }

    #[gpui::test]
    fn test_cull_offscreen_paints_only_what_is_near_the_view(cx: &mut TestAppContext) {
        let scroll_handle = ScrollHandle::new();
        let painted = Rc::new(RefCell::new(Vec::new()));
        let first_row_gone = Rc::new(Cell::new(false));
        let window: AnyWindowHandle = cx
            .add_window({
                let scroll_handle = scroll_handle.clone();
                let painted = painted.clone();
                let first_row_gone = first_row_gone.clone();
                move |_, _| CulledRows {
                    scroll_handle,
                    painted,
                    first_row_gone,
                }
            })
            .into();
        let mut draw = |cx: &mut TestAppContext| -> Vec<usize> {
            painted.borrow_mut().clear();
            cx.update_window(window, |_, window, cx| window.draw(cx).clear(cx))
                .unwrap();
            painted.borrow().clone()
        };

        // Opening the window drew every row; after that only the rows in
        // the view and its margin are drawn.
        let shown = draw(cx);
        assert_eq!(shown, (0..12).collect::<Vec<_>>());
        // The rows left out keep their size.
        assert_eq!(scroll_handle.max_offset().y, px(4500.));

        // Scrolled, the rows now in view are drawn in the same frame.
        scroll_handle.set_offset(point(px(0.), px(-2500.)));
        let shown = draw(cx);
        assert!(shown.contains(&50) && shown.contains(&59), "{shown:?}");
        assert!(!shown.contains(&0), "{shown:?}");

        // A row above that shrinks moves one that was out of view into it.
        scroll_handle.set_offset(point(px(0.), px(0.)));
        draw(cx);
        draw(cx);
        first_row_gone.set(true);
        let shown = draw(cx);
        assert!(shown.contains(&12), "{shown:?}");
    }

    struct ReplayedRows {
        scroll_handle: ScrollHandle,
        renders: Rc<Cell<usize>>,
        clicked: Rc<RefCell<Vec<usize>>>,
        render_on_scroll: Rc<Cell<bool>>,
    }

    impl Render for ReplayedRows {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            self.renders.set(self.renders.get() + 1);
            let render_on_scroll = self.render_on_scroll.clone();
            div()
                .size_full()
                .child(
                    div()
                        .cull_offscreen()
                        .replay_scroll(move |_, _, _| render_on_scroll.get())
                        .id("rows")
                        .mt(px(40.))
                        .h(px(500.))
                        .w(px(100.))
                        .flex()
                        .flex_col()
                        .overflow_y_scroll()
                        .track_scroll(&self.scroll_handle)
                        .children((0..100usize).map(|index| {
                            let clicked = self.clicked.clone();
                            div()
                                .id(index)
                                .flex_none()
                                .w_full()
                                .h(px(50.))
                                .p(px(5.))
                                .bg(crate::red())
                                .on_click(move |_, _, _| clicked.borrow_mut().push(index))
                                .child(div().size_full().rounded(px(4.)).bg(crate::blue()))
                        })),
                )
                // Painted after the rows, over them.
                .child(
                    div()
                        .absolute()
                        .top(px(40.))
                        .left(px(20.))
                        .w(px(60.))
                        .h(px(60.))
                        .bg(crate::green()),
                )
        }
    }

    /// Whether the overlay, 60 px wide, is drawn over every quad it covers.
    fn overlay_on_top(window: &Window) -> bool {
        let quads = &window.rendered_frame.scene.quads;
        let scale = window.scale_factor();
        let overlay = quads
            .iter()
            .find(|quad| quad.bounds.size.width.0 == 60. * scale)
            .unwrap();
        quads.iter().all(|quad| {
            let covered = quad
                .bounds
                .intersect(&quad.content_mask.bounds)
                .intersect(&overlay.bounds);
            quad.bounds == overlay.bounds
                || covered.size.width.0 <= 0.
                || covered.size.height.0 <= 0.
                || quad.order < overlay.order
        })
    }

    /// The quads that show, as numbers, and the bounds of the hitboxes hit at
    /// a few places.
    fn shown_frame(window: &Window) -> (Vec<[i64; 8]>, Vec<Vec<Bounds<Pixels>>>) {
        let scene = &window.rendered_frame.scene;
        // To a hundredth of a pixel: a quad clipped in pieces sums its
        // pieces' sizes in a different order.
        let mut quads: Vec<[i64; 8]> = scene
            .quads
            .iter()
            .filter_map(|quad| {
                let shown = quad.bounds.intersect(&quad.content_mask.bounds);
                (shown.size.width.0 > 0. && shown.size.height.0 > 0.).then(|| {
                    [
                        quad.bounds.origin.x.0,
                        quad.bounds.origin.y.0,
                        quad.bounds.size.width.0,
                        quad.bounds.size.height.0,
                        shown.origin.x.0,
                        shown.origin.y.0,
                        shown.size.width.0,
                        shown.size.height.0,
                    ]
                    .map(|value| (value * 100.).round() as i64)
                })
            })
            .collect();
        quads.sort();
        let hits = [0., 30., 41., 120., 300., 539., 541.]
            .into_iter()
            .map(|y| {
                let hit = window.rendered_frame.hit_test(point(px(50.), px(y)));
                hit.ids
                    .iter()
                    .map(|id| {
                        let mut found = None;
                        window.rendered_frame.records.hitboxes_rev(|hitbox| {
                            if hitbox.id == *id {
                                found = Some(hitbox.bounds.intersect(&hitbox.content_mask.bounds));
                                ControlFlow::Break(())
                            } else {
                                ControlFlow::Continue(())
                            }
                        });
                        found.unwrap()
                    })
                    .collect()
            })
            .collect();
        (quads, hits)
    }

    #[gpui::test]
    fn test_replayed_scroll_shows_what_a_redraw_would(cx: &mut TestAppContext) {
        let scroll_handle = ScrollHandle::new();
        let renders = Rc::new(Cell::new(0));
        let clicked = Rc::new(RefCell::new(Vec::new()));
        let render_on_scroll = Rc::new(Cell::new(false));
        let window: AnyWindowHandle = cx
            .add_window({
                let scroll_handle = scroll_handle.clone();
                let renders = renders.clone();
                let clicked = clicked.clone();
                let render_on_scroll = render_on_scroll.clone();
                move |_, _| ReplayedRows {
                    scroll_handle,
                    renders,
                    clicked,
                    render_on_scroll,
                }
            })
            .into();
        let draw = |cx: &mut TestAppContext| {
            cx.update_window(window, |_, window, cx| window.draw(cx).clear(cx))
                .unwrap();
        };
        let scroll = |cx: &mut TestAppContext, by: f32| {
            cx.update_window(window, |_, window, cx| {
                window.dispatch_event(
                    ScrollEvent {
                        position: point(px(50.), px(300.)),
                        delta: crate::ScrollDelta::Pixels(point(px(0.), px(by))),
                        ..Default::default()
                    }
                    .to_platform_input(),
                    cx,
                );
                window.draw(cx).clear(cx);
            })
            .unwrap();
        };
        let redrawn = |cx: &mut TestAppContext| {
            cx.update_window(window, |_, window, cx| {
                assert!(overlay_on_top(window));
                let replayed = shown_frame(window);
                window.refresh();
                window.draw(cx).clear(cx);
                (replayed, shown_frame(window))
            })
            .unwrap()
        };
        draw(cx);
        draw(cx);

        // Scrolled a little, then back part of the way: the frame is shown
        // moved, without the view rendering, as a redraw shows it.
        let before = renders.get();
        scroll(cx, -120.);
        scroll(cx, 35.);
        assert_eq!(renders.get(), before);
        assert_eq!(scroll_handle.offset().y, px(-85.));
        let (replayed, drawn) = redrawn(cx);
        assert_eq!(replayed, drawn);
        cx.update_window(window, |_, window, _| assert!(overlay_on_top(window)))
            .unwrap();
        assert!(!drawn.0.is_empty() && drawn.1.iter().any(|hits| hits.len() > 1));

        // Moved past what was painted around the view, it renders.
        let before = renders.get();
        scroll(cx, -600.);
        assert_eq!(renders.get(), before + 1);

        // A view that follows the offset renders.
        render_on_scroll.set(true);
        scroll(cx, -10.);
        assert_eq!(renders.get(), before + 2);
        render_on_scroll.set(false);

        // A click on a frame shown moved goes where the rows are now.
        scroll(cx, -40.);
        assert_eq!(renders.get(), before + 2);
        let offset = -scroll_handle.offset().y.0;
        cx.update_window(window, |_, window, cx| {
            let position = point(px(50.), px(140.));
            window.dispatch_event(
                crate::MouseDownEvent {
                    button: crate::MouseButton::Left,
                    position,
                    click_count: 1,
                    ..Default::default()
                }
                .to_platform_input(),
                cx,
            );
            window.dispatch_event(
                crate::MouseUpEvent {
                    button: crate::MouseButton::Left,
                    position,
                    click_count: 1,
                    ..Default::default()
                }
                .to_platform_input(),
                cx,
            );
        })
        .unwrap();
        assert!(renders.get() > before + 2);
        let row = ((140. - 40. + offset) / 50.) as usize;
        assert_eq!(*clicked.borrow(), vec![row]);
    }

    struct ReplayedShelves {
        rows: ScrollHandle,
        shelves: Vec<ScrollHandle>,
        renders: Rc<Cell<usize>>,
        clicked: Rc<RefCell<Vec<(usize, usize)>>>,
    }

    impl Render for ReplayedShelves {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            self.renders.set(self.renders.get() + 1);
            div().size_full().child(
                div()
                    .cull_offscreen()
                    .replay_scroll(|_, _, _| false)
                    .id("rows")
                    .mt(px(40.))
                    .h(px(500.))
                    .w(px(200.))
                    .flex()
                    .flex_col()
                    .overflow_y_scroll()
                    .restrict_scroll_to_axis()
                    .track_scroll(&self.rows)
                    .children(self.shelves.iter().enumerate().map(|(row, shelf)| {
                        div()
                            .flex_none()
                            .w_full()
                            .h(px(100.))
                            .p(px(10.))
                            .bg(crate::red())
                            .child(
                                div()
                                    .replay_scroll(|_, _, _| false)
                                    .id(("shelf", row))
                                    .size_full()
                                    .flex()
                                    .overflow_x_scroll()
                                    .restrict_scroll_to_axis()
                                    .track_scroll(shelf)
                                    .children((0..8usize).map(|tile| {
                                        let clicked = self.clicked.clone();
                                        div()
                                            .id(tile)
                                            .flex_none()
                                            .w(px(60.))
                                            .h_full()
                                            .p(px(4.))
                                            .on_click(move |_, _, _| {
                                                clicked.borrow_mut().push((row, tile))
                                            })
                                            .child(
                                                div().size_full().rounded(px(4.)).bg(crate::blue()),
                                            )
                                    })),
                            )
                    })),
            )
        }
    }

    #[gpui::test]
    fn test_replayed_row_scrolls_sideways_inside_a_replayed_list(cx: &mut TestAppContext) {
        let rows = ScrollHandle::new();
        let shelves: Vec<ScrollHandle> = (0..30).map(|_| ScrollHandle::new()).collect();
        let renders = Rc::new(Cell::new(0));
        let clicked = Rc::new(RefCell::new(Vec::new()));
        let window: AnyWindowHandle = cx
            .add_window({
                let rows = rows.clone();
                let shelves = shelves.clone();
                let renders = renders.clone();
                let clicked = clicked.clone();
                move |_, _| ReplayedShelves {
                    rows,
                    shelves,
                    renders,
                    clicked,
                }
            })
            .into();
        let draw = |cx: &mut TestAppContext| {
            cx.update_window(window, |_, window, cx| window.draw(cx).clear(cx))
                .unwrap();
        };
        let scroll = |cx: &mut TestAppContext, by: Point<Pixels>| {
            cx.update_window(window, |_, window, cx| {
                window.dispatch_event(
                    ScrollEvent {
                        position: point(px(50.), px(300.)),
                        delta: crate::ScrollDelta::Pixels(by),
                        touch_phase: crate::TouchPhase::Started,
                        ..Default::default()
                    }
                    .to_platform_input(),
                    cx,
                );
                window.draw(cx).clear(cx);
            })
            .unwrap();
        };
        let redrawn = |cx: &mut TestAppContext| {
            cx.update_window(window, |_, window, cx| {
                let replayed = shown_frame(window);
                window.refresh();
                window.draw(cx).clear(cx);
                (replayed, shown_frame(window))
            })
            .unwrap()
        };
        draw(cx);
        draw(cx);

        // The row under y = 300 scrolls sideways alone, shown moved.
        let before = renders.get();
        scroll(cx, point(px(-70.), px(0.)));
        assert_eq!(renders.get(), before);
        assert_eq!(rows.offset(), point(px(0.), px(0.)));
        assert_eq!(shelves[2].offset().x, px(-70.));
        let (replayed, drawn) = redrawn(cx);
        assert_eq!(replayed, drawn);

        // Then the list scrolls, the row keeping its own offset.
        let before = renders.get();
        scroll(cx, point(px(-50.), px(0.)));
        scroll(cx, point(px(0.), px(-120.)));
        assert_eq!(renders.get(), before);
        assert_eq!(rows.offset().y, px(-120.));
        assert_eq!(shelves[2].offset().x, px(-120.));
        let (replayed, drawn) = redrawn(cx);
        assert_eq!(replayed, drawn);

        // Another row, now under the finger, scrolls sideways on a frame
        // shown moved, and a click there goes to the tile shown.
        scroll(cx, point(px(0.), px(-35.)));
        let before = renders.get();
        scroll(cx, point(px(-100.), px(0.)));
        assert_eq!(renders.get(), before);
        let row = ((300. - 40. + 155.) / 100.) as usize;
        assert_eq!(shelves[row].offset().x, px(-100.));
        cx.update_window(window, |_, window, cx| {
            let position = point(px(50.), px(300.));
            for event in [
                crate::MouseDownEvent {
                    button: crate::MouseButton::Left,
                    position,
                    click_count: 1,
                    ..Default::default()
                }
                .to_platform_input(),
                crate::MouseUpEvent {
                    button: crate::MouseButton::Left,
                    position,
                    click_count: 1,
                    ..Default::default()
                }
                .to_platform_input(),
            ] {
                window.dispatch_event(event, cx);
            }
        })
        .unwrap();
        // x = 50 in the row's content, 10 px padding, moved 100 px.
        let tile = ((50. - 10. + 100.) / 60.) as usize;
        assert_eq!(*clicked.borrow(), vec![(row, tile)]);
    }

    #[gpui::test]
    fn test_replay_offset_moves_sibling_region_with_scroll(cx: &mut TestAppContext) {
        struct ReplayedWithBar {
            scroll_handle: ScrollHandle,
            bar_offset: ScrollHandle,
            renders: Rc<Cell<usize>>,
        }

        impl Render for ReplayedWithBar {
            fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                self.renders.set(self.renders.get() + 1);
                let bar_offset = self.bar_offset.clone();
                div()
                    .size_full()
                    .child(
                        div()
                            .cull_offscreen()
                            .replay_scroll(move |offset, _, _| {
                                // Slide the top bar up to -60 px with scroll.
                                let away = (-f32::from(offset.y)).clamp(0., 60.);
                                bar_offset.set_offset(point(px(0.), px(-away)));
                                false
                            })
                            .id("rows")
                            .h(px(500.))
                            .w(px(100.))
                            .flex()
                            .flex_col()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll_handle)
                            .children((0..100usize).map(|index| {
                                div()
                                    .id(index)
                                    .flex_none()
                                    .w_full()
                                    .h(px(50.))
                                    .bg(crate::red())
                            })),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px(10.))
                            .left(px(10.))
                            .w(px(80.))
                            .h(px(40.))
                            .replay_offset(&self.bar_offset)
                            .child(
                                div()
                                    .occlude()
                                    .size_full()
                                    .backdrop_blur(px(8.))
                                    .bg(crate::green()),
                            ),
                    )
            }
        }

        let scroll_handle = ScrollHandle::new();
        let bar_offset = ScrollHandle::new();
        let renders = Rc::new(Cell::new(0));
        let window: AnyWindowHandle = cx
            .add_window({
                let scroll_handle = scroll_handle.clone();
                let bar_offset = bar_offset.clone();
                let renders = renders.clone();
                move |_, _| ReplayedWithBar {
                    scroll_handle,
                    bar_offset,
                    renders,
                }
            })
            .into();

        let draw = |cx: &mut TestAppContext| {
            cx.update_window(window, |_, window, cx| window.draw(cx).clear(cx))
                .unwrap();
        };
        let scroll = |cx: &mut TestAppContext, by: f32| {
            cx.update_window(window, |_, window, cx| {
                window.dispatch_event(
                    ScrollEvent {
                        position: point(px(50.), px(300.)),
                        delta: crate::ScrollDelta::Pixels(point(px(0.), px(by))),
                        ..Default::default()
                    }
                    .to_platform_input(),
                    cx,
                );
                window.draw(cx).clear(cx);
            })
            .unwrap();
        };
        let compare_with_redraw = |cx: &mut TestAppContext| {
            cx.update_window(window, |_, window, cx| {
                let replayed = shown_frame(window);
                let replayed_blurs = window.rendered_frame.scene.backdrop_blurs.len();
                window.refresh();
                window.draw(cx).clear(cx);
                let drawn = shown_frame(window);
                let drawn_blurs = window.rendered_frame.scene.backdrop_blurs.len();
                assert_eq!(replayed, drawn);
                assert_eq!(replayed_blurs, drawn_blurs);
            })
            .unwrap();
        };

        draw(cx);
        draw(cx);

        // Slide bar halfway out of view without re-rendering.
        let before = renders.get();
        scroll(cx, -25.);
        assert_eq!(renders.get(), before);
        assert_eq!(bar_offset.offset().y, px(-25.));
        compare_with_redraw(cx);

        // Slide bar completely off-screen above y = 0: blur should be clipped out.
        let before = renders.get();
        scroll(cx, -50.);
        assert_eq!(renders.get(), before);
        assert_eq!(bar_offset.offset().y, px(-60.));
        cx.update_window(window, |_, window, _| {
            assert_eq!(window.rendered_frame.scene.backdrop_blurs.len(), 0);
        })
        .unwrap();
        compare_with_redraw(cx);

        // Starting from a real draw while the bar is completely off-screen,
        // scrolling back up must slide the bar smoothly back into view without re-rendering.
        let before = renders.get();
        scroll(cx, 65.);
        assert_eq!(renders.get(), before);
        assert_eq!(bar_offset.offset().y, px(-10.));
        cx.update_window(window, |_, window, _| {
            assert_eq!(window.rendered_frame.scene.backdrop_blurs.len(), 1);
        })
        .unwrap();
        compare_with_redraw(cx);
    }

    #[gpui::test]
    fn test_touch_down_skips_redraw_during_replay_without_touch_drag_listener(
        cx: &mut TestAppContext,
    ) {
        let scroll_handle = ScrollHandle::new();
        let renders = Rc::new(Cell::new(0));
        let clicked = Rc::new(RefCell::new(Vec::new()));
        let render_on_scroll = Rc::new(Cell::new(false));
        let window: AnyWindowHandle = cx
            .add_window({
                let scroll_handle = scroll_handle.clone();
                let renders = renders.clone();
                let clicked = clicked.clone();
                let render_on_scroll = render_on_scroll.clone();
                move |_, _| ReplayedRows {
                    scroll_handle,
                    renders,
                    clicked,
                    render_on_scroll,
                }
            })
            .into();

        cx.update_window(window, |_, window, cx| {
            // Establish touch modality before testing repeated touches during scroll replay.
            window.dispatch_event(
                TouchEvent {
                    id: TouchId(0),
                    phase: crate::TouchPhase::Cancelled,
                    position: point(px(50.), px(300.)),
                    ..Default::default()
                }
                .to_platform_input(),
                cx,
            );
            window.draw(cx).clear(cx);
            window.draw(cx).clear(cx);
        })
        .unwrap();

        let before = renders.get();
        cx.update_window(window, |_, window, cx| {
            window.dispatch_event(
                ScrollEvent {
                    position: point(px(50.), px(300.)),
                    delta: crate::ScrollDelta::Pixels(point(px(0.), px(-60.))),
                    ..Default::default()
                }
                .to_platform_input(),
                cx,
            );
            window.draw(cx).clear(cx);
            assert!(window.scroll_replayed);

            // Finger-down when no TouchDragEvent listener exists must not force
            // a synchronous full draw of the replayed frame.
            window.dispatch_event(
                TouchEvent {
                    id: TouchId(1),
                    phase: crate::TouchPhase::Started,
                    position: point(px(50.), px(300.)),
                    ..Default::default()
                }
                .to_platform_input(),
                cx,
            );
            assert!(window.scroll_replayed);
        })
        .unwrap();
        assert_eq!(renders.get(), before);
    }
}
