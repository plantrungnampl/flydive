use super::*;

pub(super) fn changes(update: &Update) -> Option<Vec<OverlayShape>> {
    Some(match update {
        Update::SceneDelta { changes, .. } => changes.clone(),
        Update::Ready(Action::Clear) => vec![],
        Update::Ready(Action::Circle { center, radius_px }) => vec![OverlayShape::Circle {
            center: *center,
            radius_px: *radius_px,
        }],
        Update::Ready(Action::Box { bounds }) => vec![OverlayShape::Box { bounds: *bounds }],
        Update::Ready(Action::Arrow { from, to }) => vec![OverlayShape::Arrow {
            from: *from,
            to: *to,
        }],
        Update::Ready(Action::Label { at, text }) => vec![OverlayShape::Label {
            at: *at,
            text: text.clone(),
        }],
        _ => return None,
    })
}

/// A box of a readable size around one desktop pixel.
pub(super) fn around((x, y): (i32, i32)) -> Rect {
    Rect {
        x: x.saturating_sub(24),
        y: y.saturating_sub(24),
        width: 48,
        height: 48,
    }
}

/// Where the newest drawing points, in desktop pixels.
pub(super) fn spot(layer: &AnnotationLayer) -> Option<Rect> {
    place(layer.shapes.last()?, layer.source_bounds)
}

fn place(shape: &OverlayShape, source: Rect) -> Option<Rect> {
    let pixel = |point: NormPoint| point.to_pixel(source).ok();
    Some(match shape {
        OverlayShape::Box { bounds } => *bounds,
        OverlayShape::Circle { center, radius_px } => {
            let (x, y) = pixel(*center)?;
            let r = radius_px.clamp(1., 10_000.) as i32;
            Rect {
                x: x.saturating_sub(r),
                y: y.saturating_sub(r),
                width: 2 * r as u32,
                height: 2 * r as u32,
            }
        }
        OverlayShape::Arrow { to: at, .. } | OverlayShape::Label { at, .. } => around(pixel(*at)?),
    })
}

/// Whether every shape that points at something points into the window.
pub(super) fn on_window(layer: &AnnotationLayer, window: &crate::desktop::WindowInfo) -> bool {
    let Some(bounds) = window.bounds else {
        return false;
    };
    let mut pointing = layer
        .shapes
        .iter()
        .filter(|shape| !matches!(shape, OverlayShape::Label { .. }))
        .peekable();
    pointing.peek().is_some()
        && pointing.all(|shape| {
            place(shape, layer.source_bounds).is_some_and(|at| {
                bounds.contains(
                    at.x.saturating_add_unsigned(at.width / 2),
                    at.y.saturating_add_unsigned(at.height / 2),
                )
            })
        })
}

pub(super) fn point(p: NormPoint) -> bool {
    (0.0..=1.0).contains(&p.x) && (0.0..=1.0).contains(&p.y)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnnotationOwner {
    Session,
    Client(crate::host::ClientId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnnotationLifecycle {
    UntilCleared,
    ClearOnHover,
}

/// Retains the canvas reference rectangle across repaint and monitor changes.
/// Legacy scenes have neither a bound ObservationRef nor a topology revision.
#[derive(Clone, Debug, PartialEq)]
pub struct AnnotationLayer {
    pub owner: AnnotationOwner,
    pub source_observation: Option<crate::desktop::ObservationRef>,
    pub source_bounds: Rect,
    pub topology_revision: Option<u64>,
    pub shapes: Vec<OverlayShape>,
    pub lifecycle: AnnotationLifecycle,
}

pub(super) fn append(
    scene: &mut crate::overlay::Scene,
    mut changes: Vec<OverlayShape>,
    frame: &Observation,
) -> Result<(), ControlError> {
    if scene.shapes.is_empty() {
        scene.bounds = frame.bounds;
    } else if scene.bounds != frame.bounds {
        // A scene has one reference rectangle. Preserve each batch's pixel centers
        // when combining annotations from different captures.
        let desktop =
            crate::desktop::CoordinateMapper::new(frame.monitors.clone())?.bounds(None)?;
        rebase(&mut scene.shapes, scene.bounds, desktop)?;
        rebase(&mut changes, frame.bounds, desktop)?;
        scene.bounds = desktop;
    }
    scene.shapes.extend(changes);
    Ok(())
}

fn rebase(shapes: &mut [OverlayShape], source: Rect, target: Rect) -> Result<(), DesktopError> {
    if source == target {
        return Ok(());
    }
    let map = |point: &mut NormPoint| -> Result<(), DesktopError> {
        let (x, y) = point.to_pixel(source)?;
        *point = NormPoint::from_pixel(target, x, y)?;
        Ok(())
    };
    for shape in shapes {
        match shape {
            OverlayShape::Circle { center, .. } => map(center)?,
            OverlayShape::Arrow { from, to } => {
                map(from)?;
                map(to)?;
            }
            OverlayShape::Label { at, .. } => map(at)?,
            OverlayShape::Box { .. } => {} // Already in desktop pixels.
        }
    }
    Ok(())
}
