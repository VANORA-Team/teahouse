//! Cell allocation shared by ordinary containers and scrollable documents.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, atomic::Ordering},
};

use ratatui::widgets::Padding;

use super::{
    Align, Bounds, ComponentState, Direction, Justify, Kind, Size, Widget, WidgetKey, as_offset,
    reveal_row,
};

/// A child's placement in cells, relative to the origin of its custom layout.
/// Vertical positions and heights can extend beyond the terminal's row range.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LayoutRect {
    pub x: u16,
    pub y: usize,
    pub width: u16,
    pub height: usize,
}

impl LayoutRect {
    pub const fn new(x: u16, y: usize, width: u16, height: usize) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    fn width_in(self, parent: u16) -> u16 {
        self.width.min(parent.saturating_sub(self.x))
    }

    pub(super) fn in_bounds(self, parent: Bounds) -> Bounds {
        Bounds {
            x: parent.x.saturating_add(self.x),
            y: parent.y.saturating_add(as_offset(self.y)),
            width: self.width_in(parent.width),
            height: self.height.min(parent.height.saturating_sub(self.y)),
            ..parent
        }
    }
}

/// The space and child measurements available to a [`Widget::custom_layout`] callback.
pub struct LayoutContext<'a> {
    pub width: u16,
    /// `None` when measuring natural height, for example in vertical scroll content.
    pub height: Option<usize>,
    pub child_count: usize,
    measure: &'a mut dyn FnMut(usize, u16) -> Option<usize>,
}

impl LayoutContext<'_> {
    /// The child's natural height at the proposed width, including its height
    /// limits. Returns `None` if the child index is out of range.
    pub fn rows_for(&mut self, child: usize, width: u16) -> Option<usize> {
        (self.measure)(child, width)
    }
}

type PlaceChildren = dyn Fn(&mut LayoutContext<'_>) -> Vec<LayoutRect> + Send + Sync;

pub(super) struct CustomLayout {
    place: Box<PlaceChildren>,
    cache: Mutex<Option<CachedPlacement>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PlacementSize {
    width: u16,
    height: Option<usize>,
}

struct CachedPlacement {
    size: PlacementSize,
    epoch: u64,
    rects: Arc<[LayoutRect]>,
}

impl CustomLayout {
    pub(super) fn arrange(
        &self,
        children: &[Widget],
        width: u16,
        height: Option<usize>,
        epoch: u64,
        components: &mut HashMap<WidgetKey, ComponentState>,
    ) -> Arc<[LayoutRect]> {
        let size = PlacementSize { width, height };
        if let Some(cached) = self.cache.lock().unwrap().as_ref()
            && cached.size == size
            && cached.epoch == epoch
        {
            return Arc::clone(&cached.rects);
        }

        let mut measured_widths = vec![None; children.len()];
        let mut measure = |index: usize, width| {
            let child = children.get(index)?;
            if measured_widths[index] != Some(width) {
                child.measure_rows(width, components, epoch);
                measured_widths[index] = Some(width);
            }
            Some(child.natural_height())
        };
        let mut rects = (self.place)(&mut LayoutContext {
            width,
            height,
            child_count: children.len(),
            measure: &mut measure,
        });
        rects.truncate(children.len());
        for (index, rect) in rects.iter_mut().enumerate() {
            rect.width = rect.width_in(width);
            if rect.width != 0 && rect.height != 0 {
                // A width probe can differ from the final allocation. Reserve
                // and paint the subtree using the width it actually receives.
                measure(index, rect.width);
            }
        }
        let rects: Arc<[_]> = rects.into();
        *self.cache.lock().unwrap() = Some(CachedPlacement {
            size,
            epoch,
            rects: Arc::clone(&rects),
        });
        rects
    }

    fn intrinsic_rect(&self, width: u16, index: usize) -> Option<LayoutRect> {
        let cache = self.cache.lock().unwrap();
        let measured = cache.as_ref()?;
        if measured.size.width != width || measured.size.height.is_some() {
            return None;
        }
        measured.rects.get(index).copied()
    }

    pub(super) fn natural_height(rects: &[LayoutRect]) -> usize {
        rects
            .iter()
            .filter(|rect| rect.width != 0 && rect.height != 0)
            .map(|rect| rect.y.saturating_add(rect.height))
            .max()
            .unwrap_or_default()
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Limits {
    min: u16,
    max: Option<u16>,
}

impl Limits {
    pub(super) fn ceiling(self) -> usize {
        self.max
            .map_or(usize::MAX, |max| usize::from(max.max(self.min)))
    }

    fn constrain(self, cells: usize) -> usize {
        cells.clamp(self.min.into(), self.ceiling())
    }
}

#[derive(Default)]
pub(super) struct Spacing {
    gap: u16,
    padding: Padding,
    cross: Align,
    main: Justify,
    cache: Mutex<Option<CachedLayout>>,
}

impl Widget {
    /// Place children at positions chosen by an application callback.
    ///
    /// Return one rectangle per child in child order. Omit a trailing rectangle
    /// or use an empty rectangle to hide a child without unmounting it. Later
    /// children paint on top and take pointer hits first when they overlap.
    /// The panel clips each placement to the layout and its visible ancestors.
    ///
    /// Inside a scroll region the callback gets no finite height. The bottom
    /// of its last occupied row supplies the natural height. The same logical
    /// placements drive painting and focus reveal. Use [`LayoutContext::rows_for`]
    /// to place children based on their height at the width you assign them.
    /// The callback runs during layout and must stay cheap and free of side effects.
    pub fn custom_layout(
        children: Vec<Self>,
        place: impl Fn(&mut LayoutContext<'_>) -> Vec<LayoutRect> + Send + Sync + 'static,
    ) -> Self {
        Self::new(Kind::Layout {
            children,
            layout: CustomLayout {
                place: Box::new(place),
                cache: Mutex::default(),
            },
        })
    }

    /// Request a minimum width in a row, subject to the available space.
    pub fn min_width(mut self, cells: u16) -> Self {
        self.width.min = cells;
        self
    }

    /// Cap this widget's width. A larger minimum takes precedence.
    pub fn max_width(mut self, cells: u16) -> Self {
        self.width.max = Some(cells);
        self
    }

    /// Request a minimum height in a column, subject to the available space.
    pub fn min_height(mut self, cells: u16) -> Self {
        self.height.min = cells;
        self
    }

    /// Cap this widget's height. A larger minimum takes precedence.
    pub fn max_height(mut self, cells: u16) -> Self {
        self.height.max = Some(cells);
        self
    }

    /// Set the preferred gap between adjacent children of a row or column.
    pub fn gap(mut self, cells: u16) -> Self {
        if let Kind::Container { spacing, .. } = &mut self.kind {
            spacing.gap = cells;
        }
        self
    }

    /// Distribute the space fixed children leave over along the container axis.
    pub fn justify(mut self, justify: Justify) -> Self {
        if let Kind::Container { spacing, .. } = &mut self.kind {
            spacing.main = justify;
        }
        self
    }

    /// Place a row's children on the vertical axis instead of stretching them.
    ///
    /// Each child keeps the rows it needs and moves to the top, middle or
    /// bottom of the row. Columns keep stretching their children.
    pub fn align(mut self, align: Align) -> Self {
        if let Kind::Container { spacing, .. } = &mut self.kind {
            spacing.cross = align;
        }
        self
    }

    /// Inset a row or column's children inside its allocated rectangle.
    pub fn padding(mut self, padding: Padding) -> Self {
        if let Kind::Container { spacing, .. } = &mut self.kind {
            spacing.padding = padding;
        }
        self
    }

    pub(super) fn natural_height(&self) -> usize {
        let reported = self.reported_rows.load(Ordering::Acquire);
        if reported != 0 {
            return self.height.constrain(reported);
        }
        let rows = match &self.kind {
            Kind::Text(text) => text.height(),
            Kind::Input { .. } | Kind::Surface(_) | Kind::Custom { .. } => 1,
            Kind::Layout { .. } => 0,
            Kind::Bound { body, .. } => body.natural_height(),
            Kind::Container {
                direction,
                children,
                spacing,
            } => {
                let content = match direction {
                    Direction::Vertical => children.iter().map(Self::intrinsic_height).fold(
                        children
                            .len()
                            .saturating_sub(1)
                            .saturating_mul(spacing.gap.into()),
                        usize::saturating_add,
                    ),
                    Direction::Horizontal => {
                        children.iter().map(Self::natural_height).max().unwrap_or(0)
                    }
                };
                content
                    .saturating_add(spacing.padding.top.into())
                    .saturating_add(spacing.padding.bottom.into())
            }
            Kind::List { items, .. } => items.len().max(1),
            Kind::Scroll { content, .. } => content.natural_height(),
            Kind::Popup { height, .. } => (*height).into(),
        };
        self.height.constrain(rows)
    }

    fn intrinsic_height(&self) -> usize {
        self.height.constrain(match (&self.size, &self.kind) {
            (Size::Fixed(cells), _) => usize::from(*cells),
            (Size::Auto, Kind::Bound { body, .. }) if self.rows_for.is_none() => {
                body.intrinsic_height()
            }
            _ => self.natural_height(),
        })
    }

    fn allocation(&self, axis: Direction, intrinsic: bool) -> Slot {
        // A scrolling column has no finite amount of extra height to divide.
        if intrinsic && matches!(axis, Direction::Vertical) {
            return Slot::fixed(self.intrinsic_height());
        }
        let limits = match axis {
            Direction::Horizontal => self.width,
            Direction::Vertical => self.height,
        };
        let mut slot = match self.size {
            Size::Fixed(cells) => Slot::fixed(cells.into()),
            Size::Grow(weight) => Slot::flexible(weight),
            Size::Auto => match (&self.kind, axis) {
                (Kind::Bound { body, .. }, _) => body.allocation(axis, intrinsic),
                (Kind::Text(_), Direction::Vertical) => Slot::fixed(self.intrinsic_height()),
                (Kind::Input { .. }, Direction::Vertical) => Slot::fixed(1),
                _ => Slot::flexible(1),
            },
        };
        slot.length = limits.constrain(slot.length);
        slot.shrink = u64::from(self.shrink);
        slot.floor = usize::from(limits.min);
        slot.cap = if slot.weight == 0 {
            slot.length
        } else {
            slot.cap.min(limits.ceiling()).max(slot.length)
        };
        slot
    }

    // Measure the focused row before painting, including children currently
    // outside the clip. The nearest scroll region owns the reveal operation.
    pub(super) fn focus_row(
        &self,
        path: &[usize],
        bounds: Bounds,
        state: &ComponentState,
    ) -> Option<usize> {
        let bounds = self.limit_bounds(bounds);
        if bounds.height == 0 || bounds.width == 0 {
            return None;
        }
        if let Some((&index, rest)) = path.split_first() {
            let region = match &self.kind {
                Kind::Container {
                    direction,
                    children,
                    spacing,
                } => spacing.layout(*direction, children, bounds).nth(index)?,
                Kind::Layout { layout, .. } => layout
                    .intrinsic_rect(bounds.width, index)?
                    .in_bounds(bounds),
                Kind::Bound { .. } => bounds,
                // A nested scroll reveals its own focused child after the
                // enclosing viewport has brought that scroll onto the screen.
                Kind::Scroll { .. } => return usize::try_from(bounds.y).ok(),
                _ => return None,
            };
            return self.children()[index].focus_row(rest, region, state);
        }
        let start = usize::try_from(bounds.y).ok()?;
        match &self.kind {
            Kind::Input { .. } | Kind::Custom { .. } | Kind::Scroll { .. } => Some(start),
            Kind::List {
                selected, items, ..
            } if state.follow_selection && !items.is_empty() => {
                let offset = reveal_row(state.offset, *selected, bounds.height)
                    .min(items.len().saturating_sub(bounds.height));
                Some(start.saturating_add(*selected - offset))
            }
            _ => None,
        }
    }

    pub(super) fn limit_bounds(&self, mut bounds: Bounds) -> Bounds {
        bounds.width = bounds
            .width
            .min(self.width.ceiling().min(u16::MAX as usize) as u16);
        bounds.height = bounds.height.min(self.height.ceiling());
        bounds
    }
}

struct Slot {
    length: usize,
    cap: usize,
    weight: u64,
    shrink: u64,
    floor: usize,
}

impl Slot {
    fn fixed(length: usize) -> Self {
        Self {
            length,
            cap: length,
            weight: 0,
            shrink: 0,
            floor: 0,
        }
    }

    fn flexible(weight: u16) -> Self {
        Self {
            length: 0,
            cap: usize::MAX,
            weight: weight.into(),
            shrink: 0,
            floor: 0,
        }
    }
}

// Cache lengths, not absolute rectangles. Moving a pane or scrolling its
// parent changes the origin but leaves its child allocation intact.
struct CachedLayout {
    capacity: usize,
    intrinsic: bool,
    gap: usize,
    lengths: Arc<[usize]>,
}

impl Spacing {
    pub(super) fn measures_cross_axis(&self, direction: Direction) -> bool {
        matches!(direction, Direction::Horizontal) && self.cross != Align::Stretch
    }

    pub(super) fn measure_children(
        &self,
        direction: Direction,
        children: &[Widget],
        width: u16,
        components: &mut HashMap<WidgetKey, ComponentState>,
        epoch: u64,
    ) {
        let widths = self.child_widths(direction, children, width);
        for (child, width) in children.iter().zip(widths) {
            child.measure_rows(width, components, epoch);
        }
    }

    /// Measure at the widths used for painting so a wrapped child reserves
    /// enough rows even when it receives only part of a row's width.
    fn child_widths(&self, direction: Direction, children: &[Widget], width: u16) -> Vec<u16> {
        let width = width
            .saturating_sub(self.padding.left)
            .saturating_sub(self.padding.right);
        if matches!(direction, Direction::Vertical) {
            return vec![width; children.len()];
        }
        self.allocate(direction, children, usize::from(width), false)
            .lengths
            .iter()
            .map(|length| (*length).min(u16::MAX as usize) as u16)
            .collect()
    }

    pub(super) fn invalidate(&mut self) {
        *self.cache.get_mut().unwrap() = None;
    }

    pub(super) fn layout(
        &self,
        direction: Direction,
        children: &[Widget],
        mut bounds: Bounds,
    ) -> impl Iterator<Item = Bounds> {
        let pad = self.padding;
        bounds.x = bounds.x.saturating_add(pad.left);
        bounds.y = bounds.y.saturating_add(pad.top.into());
        bounds.width = bounds
            .width
            .saturating_sub(pad.left)
            .saturating_sub(pad.right);
        bounds.height = bounds
            .height
            .saturating_sub(pad.top.into())
            .saturating_sub(pad.bottom.into());
        let capacity = match direction {
            Direction::Horizontal => usize::from(bounds.width),
            Direction::Vertical => bounds.height,
        };
        let mut cache = self.cache.lock().unwrap();
        let intrinsic = bounds.intrinsic;
        // A measured child changes the lengths an intrinsic column needs
        // without changing its capacity, which a scroll region pads to at
        // least the viewport, so those lengths come from the current
        // measurements on every pass.
        let reusable = !(intrinsic && matches!(direction, Direction::Vertical));
        let layout = match &*cache {
            Some(cached)
                if reusable && cached.capacity == capacity && cached.intrinsic == intrinsic =>
            {
                cached
            }
            _ => cache.insert(self.allocate(direction, children, capacity, intrinsic)),
        };
        let lengths = Arc::clone(&layout.lengths);
        let gap = layout.gap;
        drop(cache);
        let cross = self.cross;
        // Whatever fixed children leave over is spread by `main`: a share in
        // front, or an extra slice between each pair.
        let occupied = lengths.iter().copied().fold(
            gap.saturating_mul(lengths.len().saturating_sub(1)),
            usize::saturating_add,
        );
        let leftover = capacity.saturating_sub(occupied);
        let (start, extra) = match self.main {
            Justify::Start => (0, 0),
            Justify::Center => (leftover / 2, 0),
            Justify::End => (leftover, 0),
            Justify::SpaceBetween if lengths.len() > 1 => (0, leftover / (lengths.len() - 1)),
            Justify::SpaceBetween => (0, 0),
            Justify::SpaceAround => (
                leftover / lengths.len().max(1) / 2,
                leftover / lengths.len().max(1),
            ),
        };
        let mut used = start;
        (0..lengths.len()).map(move |index| {
            let length = lengths[index].min(capacity - used);
            let child = match direction {
                Direction::Horizontal => {
                    let mut child = Bounds {
                        x: bounds.x.saturating_add(used as u16),
                        width: length as u16,
                        ..bounds
                    };
                    if cross == Align::Stretch {
                        child
                    } else {
                        // A placed child keeps the rows it needs; the room the
                        // row has left decides where those rows start.
                        let rows = children[index].natural_height().min(bounds.height);
                        let room = bounds.height.saturating_sub(rows);
                        let offset = match cross {
                            Align::Start => 0,
                            Align::Center => room / 2,
                            Align::End => room,
                            Align::Stretch => 0,
                        };
                        child.height = rows;
                        child.y = bounds.y.saturating_add(as_offset(offset));
                        child
                    }
                }
                Direction::Vertical => Bounds {
                    y: bounds.y.saturating_add(as_offset(used)),
                    height: length,
                    ..bounds
                },
            };
            used = (used + length)
                .saturating_add(gap)
                .saturating_add(extra)
                .min(capacity);
            child
        })
    }

    fn allocate(
        &self,
        direction: Direction,
        children: &[Widget],
        capacity: usize,
        intrinsic: bool,
    ) -> CachedLayout {
        let mut slots: Vec<_> = children
            .iter()
            .map(|child| child.allocation(direction, intrinsic))
            .collect();
        // Children with a shrink weight give up the shortfall before the rest
        // is clipped in order, each keeping its own minimum.
        let gaps = children.len().saturating_sub(1);
        let requested = slots.iter().map(|slot| slot.length).fold(
            usize::from(self.gap).saturating_mul(gaps),
            usize::saturating_add,
        );
        let deficit = requested.saturating_sub(capacity);
        let shares: u64 = slots
            .iter()
            .map(|slot| slot.shrink * slot.length as u64)
            .sum();
        if deficit > 0 && shares > 0 {
            let mut remainder = 0u64;
            for slot in slots.iter_mut().filter(|slot| slot.shrink > 0) {
                let weight = slot.shrink * slot.length as u64;
                let numerator = deficit as u64 * weight + remainder;
                remainder = numerator % shares;
                let room = slot.length.saturating_sub(slot.floor);
                slot.length -= usize::try_from(numerator / shares)
                    .unwrap_or(usize::MAX)
                    .min(room);
            }
        }
        let mut free = slots
            .iter()
            .fold(capacity, |n, slot| n.saturating_sub(slot.length));
        let gaps = children.len().saturating_sub(1);
        let gap = usize::from(self.gap).min(free / gaps.max(1));
        free -= gap * gaps;
        // Freeze capped panes before distributing the rest. Otherwise a cap
        // late in the row would benefit only the siblings that follow it.
        let mut weight: u64 = slots.iter().map(|slot| slot.weight).sum();
        while weight > 0 && free > 0 {
            let before = weight;
            for slot in slots.iter_mut().filter(|slot| slot.weight != 0) {
                let remaining = slot.cap - slot.length;
                if remaining <= (free as u64 * slot.weight / weight) as usize {
                    free -= remaining;
                    weight -= slot.weight;
                    slot.length = slot.cap;
                    slot.weight = 0;
                }
            }
            if weight == before {
                break;
            }
        }
        // Preserve the original rounding order for unconstrained layouts.
        let mut remainder = 0;
        let constrained = slots
            .iter()
            .any(|slot| slot.weight > 0 && slot.cap != usize::MAX);
        for slot in slots.iter_mut().filter(|slot| slot.weight != 0) {
            let numerator = free as u64 * slot.weight + remainder;
            let extra = (numerator / weight) as usize;
            slot.length += extra;
            if constrained {
                // Bound rounding to one extra cell per pane to respect every cap.
                remainder = numerator % weight;
            } else {
                free -= extra;
                weight -= slot.weight;
            }
        }
        CachedLayout {
            capacity,
            intrinsic,
            gap,
            lengths: slots.into_iter().map(|slot| slot.length).collect(),
        }
    }
}
