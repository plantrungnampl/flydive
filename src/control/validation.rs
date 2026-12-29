//! Argument checks only. Admission and desktop state belong to the owner.

use super::{Action, ActionBlock, ControlError, Update};
use crate::{
    desktop::{NormPoint, Rect},
    models::Target,
    overlay::OverlayShape,
};

/// Points on the way of one drag.
const MAX_VIA: usize = 64;

pub struct ControlValidation;

impl ControlValidation {
    pub fn model_timeout_secs(value: Option<u64>) -> Result<(), ControlError> {
        if let Some(seconds) = value {
            Self::model_timeout(std::time::Duration::from_secs(seconds))?;
        }
        Ok(())
    }

    pub(super) fn model_timeout(timeout: std::time::Duration) -> Result<(), ControlError> {
        require(!timeout.is_zero(), "model_timeout_secs must be positive")
    }

    pub(super) fn normalize(update: &mut Update) {
        match update {
            Update::Ready(Action::Key { chord }) => {
                for key in chord {
                    if key == "\x08" {
                        *key = "Backspace".into();
                    }
                }
            }
            Update::Ready(Action::Text(text)) if text == "\x08" => {
                *update = Update::Ready(Action::Key {
                    chord: vec!["Backspace".into()],
                });
            }
            // Models have several names for opening something.
            Update::SemanticAction { intent, target, .. } => {
                const APPS: [&str; 9] = [
                    "launch_app",
                    "launch",
                    "launch_application",
                    "open",
                    "open_app",
                    "open_application",
                    "start",
                    "start_app",
                    "run_app",
                ];
                const LINKS: [&str; 5] = [
                    "open_url",
                    "open_link",
                    "open_page",
                    "open_settings",
                    "open_uri",
                ];
                let names = |known: &[&str]| {
                    known
                        .iter()
                        .any(|name| intent.trim().eq_ignore_ascii_case(name))
                };
                let app = names(&APPS);
                if !app && !names(&LINKS) {
                    return;
                }
                let scheme = target.trim().split_once(':').map(|(scheme, _)| scheme);
                let is = |name: &str| scheme.is_some_and(|s| s.eq_ignore_ascii_case(name));
                if is("ms-settings") {
                    *intent = "launch_app".into();
                } else if is("http") || is("https") {
                    *intent = "open_url".into();
                } else if app {
                    *intent = "launch_app".into();
                }
            }
            _ => {}
        }
    }

    pub(super) fn still_request(update: &Update) -> bool {
        matches!(update, Update::StillExport)
            || matches!(update,
            Update::SemanticAction {intent, ..} if ["save_screenshot", "still_export"]
                .iter().any(|alias| intent.trim().eq_ignore_ascii_case(alias)))
    }

    pub fn update(update: &Update) -> Result<(), ControlError> {
        match update {
            Update::StillExport => Err(ControlError::InvalidRequest(
                super::STILL_EXPORT_UNAVAILABLE.into(),
            )),
            Update::Begin(_) | Update::TaskList(_) => Ok(()),
            Update::Delta(text) | Update::Cancelled(text) => nonblank(text),
            Update::Ready(action) => Self::action(action),
            Update::Block(block) => Self::action_block(block),
            Update::SemanticAction {
                intent,
                target,
                expected_effect,
            } => {
                require(
                    !Self::still_request(update),
                    "Still export is not a semantic action",
                )?;
                require(
                    !intent.trim().is_empty(),
                    "intent must be a nonblank string",
                )?;
                if !intent.eq_ignore_ascii_case("clipboard_paste") {
                    require(
                        !target.trim().is_empty(),
                        "target must be a nonblank string",
                    )?;
                }
                require(
                    !expected_effect.trim().is_empty(),
                    "expected_effect must describe the expected change",
                )
            }
            Update::SceneDelta { changes, .. } => {
                require(changes.len() <= 16, "Expected at most 16 shapes")?;
                changes.iter().enumerate().try_for_each(|(i, shape)| {
                    Self::shape(shape).map_err(|error| match error {
                        ControlError::InvalidRequest(reason) => {
                            ControlError::InvalidRequest(format!("shapes[{i}].{reason}"))
                        }
                        other => other,
                    })
                })
            }
        }
    }

    pub(super) fn shape(shape: &OverlayShape) -> Result<(), ControlError> {
        match shape {
            OverlayShape::Circle { center, radius_px } => circle(*center, *radius_px),
            OverlayShape::Box { bounds } => rectangle(*bounds),
            OverlayShape::Arrow { from, to } => arrow(*from, *to),
            OverlayShape::Label { at, text } => label(*at, text),
        }
    }

    pub fn action(action: &Action) -> Result<(), ControlError> {
        match action {
            Action::Move { target }
            | Action::Inspect {
                target: Some(target),
            } => check_target("target", target),
            Action::Click { target, count, .. } => {
                check_target("target", target)?;
                require(*count > 0, "Click count must be in [1,255]")
            }
            Action::Drag { from, to, via } => {
                check_target("from", from)?;
                check_target("to", to)?;
                require(via.len() <= MAX_VIA, "via must have at most 64 points")?;
                require(
                    via.iter().all(|point| super::canvas::point(*point)),
                    "via points must be in [0,1]",
                )
            }
            Action::Scroll { target, delta } => {
                check_target("target", target)?;
                require(
                    *delta != 0 && (-20..=20).contains(delta),
                    "scroll.delta must be a nonzero integer in [-20,20]",
                )
            }
            Action::Key { chord } => {
                require(!chord.is_empty(), "Empty key chord")?;
                require(
                    chord.iter().all(|key| !key.trim().is_empty()),
                    "chord must contain nonblank key names",
                )
            }
            Action::Text(text) => require(!text.is_empty(), "Text must not be empty"),
            Action::Circle { center, radius_px } => circle(*center, *radius_px),
            Action::Box { bounds } => rectangle(*bounds),
            Action::Arrow { from, to } => arrow(*from, *to),
            Action::Label { at, text } => label(*at, text),
            Action::Wait(delay) => require(
                tokio::time::Instant::now().checked_add(*delay).is_some(),
                "Invalid wait",
            ),
            Action::Inspect { target: None } | Action::Stop | Action::Clear => Ok(()),
        }
    }

    pub fn action_block(block: &ActionBlock) -> Result<(), ControlError> {
        require(
            (1..=ActionBlock::MAX_STEPS).contains(&block.steps().len()),
            "Expected 1 to 3 steps",
        )?;
        block
            .steps()
            .iter()
            .try_for_each(|step| Self::action(&step.clone().into()))
    }
}

fn require(valid: bool, message: &str) -> Result<(), ControlError> {
    if valid {
        Ok(())
    } else {
        Err(ControlError::InvalidRequest(message.into()))
    }
}

fn nonblank(text: &str) -> Result<(), ControlError> {
    require(!text.trim().is_empty(), "Expected nonblank text")
}

fn check_target(field: &str, target: &Target) -> Result<(), ControlError> {
    match target {
        Target::Node(_) => Ok(()),
        Target::Point(p) => point(&format!("{field}.point"), *p),
        Target::Query(query) => require(
            !query.trim().is_empty(),
            &format!("{field}.query must be a nonblank string"),
        ),
    }
}

fn point(field: &str, p: NormPoint) -> Result<(), ControlError> {
    if super::canvas::point(p) {
        return Ok(());
    }
    let axis = if (0.0..=1.0).contains(&p.x) { "y" } else { "x" };
    Err(ControlError::InvalidRequest(format!(
        "{field}.{axis} must be in [0,1]. Express x and y as fractions of screen width and height."
    )))
}

fn circle(center: NormPoint, radius: f64) -> Result<(), ControlError> {
    point("circle.center", center)?;
    require(
        radius.is_finite() && radius > 0.0,
        "circle.radius_px must be positive",
    )
}

fn rectangle(bounds: Rect) -> Result<(), ControlError> {
    require(
        bounds.width > 0 && bounds.height > 0,
        "box.bounds.width and height must be positive",
    )
}

fn arrow(from: NormPoint, to: NormPoint) -> Result<(), ControlError> {
    point("arrow.from", from)?;
    point("arrow.to", to)
}

fn label(at: NormPoint, text: &str) -> Result<(), ControlError> {
    point("label.at", at)?;
    nonblank(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_names_for_opening_something_reach_the_right_intent() {
        for (intent, target, expected) in [
            ("open_url", "ms-settings:printers", "launch_app"),
            ("open", "MS-Settings:display", "launch_app"),
            ("open_settings", "ms-settings:", "launch_app"),
            ("Launch", "Notepad", "launch_app"),
            ("open", "https://example.org", "open_url"),
            ("launch_app", r"C:\Apps\one.exe", "launch_app"),
            ("open_url", "file:///C:/one.exe", "open_url"),
            ("open_settings", "printers", "open_settings"),
            ("clipboard_paste", "ms-settings:printers", "clipboard_paste"),
            ("delete", "ms-settings:printers", "delete"),
        ] {
            let mut update = Update::SemanticAction {
                intent: intent.into(),
                target: target.into(),
                expected_effect: "opened".into(),
            };
            ControlValidation::normalize(&mut update);
            assert!(
                matches!(&update, Update::SemanticAction { intent, target: same, .. }
                    if intent == expected && same == target),
                "{intent} {target}"
            );
        }
    }
}
