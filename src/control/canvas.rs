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

/// One drawn shape for the log. It holds no text.
pub(super) struct Mark {
    shape: &'static str,
    asked: Option<Rect>,
    drawn: Option<Rect>,
    placed: &'static str,
    screen: Rect,
}

/// Fit each box to the item on the screen that the model drew it around, and
/// keep its label beside it. A box without a clear match stays where it is.
pub(super) async fn fit(
    work: &work::Work,
    shapes: &mut [OverlayShape],
    names: &[Option<String>],
    screen: Rect,
) -> Vec<Mark> {
    /// Keeps the line off the text.
    const MARGIN: u32 = 4;
    let mut search = true;
    let mut marks = Vec::with_capacity(shapes.len());
    for i in 0..shapes.len() {
        let asked = place(&shapes[i], screen);
        let mut placed = "model";
        if let OverlayShape::Box { bounds } = shapes[i]
            && search
        {
            let name = names.get(i).and_then(Option::as_deref);
            match work.wait(work.desktop.element_box(bounds, name)).await {
                Ok(Some((item, by_name))) => {
                    placed = if by_name { "text" } else { "item" };
                    let around = Rect {
                        x: item.x.saturating_sub_unsigned(MARGIN),
                        y: item.y.saturating_sub_unsigned(MARGIN),
                        width: item.width.saturating_add(2 * MARGIN),
                        height: item.height.saturating_add(2 * MARGIN),
                    };
                    shapes[i] = OverlayShape::Box { bounds: around };
                    let label = [i.checked_add(1), i.checked_sub(1)]
                        .into_iter()
                        .flatten()
                        .find(|&at| matches!(shapes.get(at), Some(OverlayShape::Label { .. })));
                    if let Some(label) = label
                        && let Some(OverlayShape::Label { at, .. }) = shapes.get_mut(label)
                        && let Some(beside) = beside(around, screen)
                    {
                        *at = beside;
                    }
                }
                Ok(None) => placed = "no_match",
                // The next search would most likely be just as slow.
                Err(_) => {
                    placed = "lookup_failed";
                    search = false;
                }
            }
        }
        marks.push(Mark {
            shape: match shapes[i] {
                OverlayShape::Circle { .. } => "circle",
                OverlayShape::Box { .. } => "box",
                OverlayShape::Arrow { .. } => "arrow",
                OverlayShape::Label { .. } => "label",
            },
            asked,
            drawn: place(&shapes[i], screen),
            placed,
            screen,
        });
    }
    marks
}

/// Where a label goes: under the box, or above it at the bottom of the screen.
fn beside(item: Rect, screen: Rect) -> Option<NormPoint> {
    const GAP: i32 = 6;
    const LABEL: i32 = 48;
    let below = item.y.saturating_add_unsigned(item.height) + GAP;
    let bottom = screen.y.saturating_add_unsigned(screen.height);
    let y = if below + LABEL > bottom {
        item.y - LABEL
    } else {
        below
    };
    let right = screen.x.saturating_add_unsigned(screen.width) - 1;
    NormPoint::from_pixel(
        screen,
        item.x.clamp(screen.x, right),
        y.clamp(screen.y, bottom - 1),
    )
    .ok()
}

/// Where each shape was asked for and where it went, in desktop pixels.
pub(super) fn log(marks: &[Mark], drawn: bool, session_tag: &str, turn: u64) {
    let text = |r: Option<Rect>| {
        r.map_or_else(String::new, |r| {
            format!("{},{},{},{}", r.x, r.y, r.width, r.height)
        })
    };
    for mark in marks {
        tracing::warn!(target: "flydive::control",
            shape = mark.shape, asked = text(mark.asked), at = text(mark.drawn),
            placed = mark.placed, screen = text(Some(mark.screen)), drawn,
            session_tag, turn, "mark_drawn");
    }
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
