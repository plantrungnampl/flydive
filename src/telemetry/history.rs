use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::control::{RefusalCode, SessionState};
use crate::desktop::NormPoint;

/// Numeric on the wire. Unknown versions require an explicit decoder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u8")]
pub struct HistoryVersion(u8);

impl HistoryVersion {
    pub const V1: Self = Self(1);
}

impl TryFrom<u8> for HistoryVersion {
    type Error = &'static str;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::V1),
            _ => Err("Unsupported history version"),
        }
    }
}

/// Exactly two normalized axes. No pixel buffers or extra point metadata.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "[f64; 2]")]
pub struct HistoryPoint([f64; 2]);

// Construction rejects NaN, so comparison is reflexive.
impl Eq for HistoryPoint {}

impl TryFrom<[f64; 2]> for HistoryPoint {
    type Error = &'static str;

    fn try_from(axes: [f64; 2]) -> Result<Self, Self::Error> {
        if axes.iter().all(|v| (0.0..=1.0).contains(v)) {
            Ok(Self(axes))
        } else {
            Err("History coordinates must be in [0,1]")
        }
    }
}

impl From<HistoryPoint> for NormPoint {
    fn from(HistoryPoint([x, y]): HistoryPoint) -> Self {
        Self { x, y }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryAction {
    Move,
    Click,
    Drag,
    Scroll,
    Key,
    Text,
    Wait,
    Inspect,
    Launch,
    Focus,
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum HistoryDescriptor {
    NonSpatial,
    Point(HistoryPoint),
    Vector {
        from: HistoryPoint,
        to: HistoryPoint,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryDisposition {
    Planned,
    Executed,
    Verified,
    AppliedUnverified,
    Blocked,
    Cancelled,
    Failed,
}

/// Failures that no refusal code names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepFault {
    AwaitingConfirmation,
    SessionBlocked,
    AuthorityExpired,
    StaleObservation,
    StaleScene,
    Repeated,
    ModeForbidden,
    ReviewRejected,
    NotConfirmed,
    Unsupported,
    InvalidRequest,
    Cancelled,
    DesktopUnavailable,
    PressUnconfirmed,
    DesktopError,
    OverlayError,
    ModelError,
    Failed,
}

/// Why a step failed. The set is closed, so no message can enter a record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StepFailure {
    Refused(RefusalCode),
    Fault(StepFault),
}

impl StepFailure {
    /// The name used in logs and in the history file.
    pub fn code(self) -> String {
        match serde_json::to_value(self) {
            Ok(serde_json::Value::String(code)) => code,
            _ => unreachable!("unit variants serialize as strings"),
        }
    }

    pub fn description(self) -> &'static str {
        use RefusalCode as R;
        use StepFault as F;
        match self {
            Self::Refused(code) => match code {
                R::ConfirmationUnavailable => "It needs Confirm, which is not available here",
                R::InputUnavailable => "Mouse and keyboard control is not available",
                R::InterventionUnavailable => "Physical input cannot be monitored",
                R::ProtectedEntry => "The focused field is a password or other private field",
                R::EntryEvidenceRequired => "The focused field could not be checked in time",
                R::ElevatedWindow => "The window runs as administrator and refuses input",
                R::StaleTarget => "The target moved, changed or disappeared",
                R::StaleContext => "The request refers to an older screen",
                R::ObservationExpired => "The screenshot was too old",
                R::StreamStalled => "The screen source stopped sending images",
                R::PreflightUnavailable => "The target could not be checked before acting",
                R::OutsideWindow => "The point is outside every window",
                R::PolicyDenied => "A policy rule does not allow it",
                R::PolicyUnavailable => "The policy check did not answer",
                R::SurfaceRevoked => "Access to the surface was withdrawn",
                R::AdapterUnavailable => "The surface adapter is not available",
                R::HelperContainmentUnavailable => "The helper process could not be contained",
                R::IdempotencyConflict => "The request ID was used for another action",
                R::ResultUnavailable => "The earlier result is no longer available",
                R::FrameDeliveryUnavailable => "Screenshots cannot be delivered",
                R::FrameDeliveryTimeout => "A screenshot was not delivered in time",
            },
            Self::Fault(fault) => match fault {
                F::AwaitingConfirmation => "It waits for Confirm",
                F::SessionBlocked => "The session was paused, stopped or being edited",
                F::AuthorityExpired => "The permission to act had ended",
                F::StaleObservation => "It was based on an older screenshot",
                F::StaleScene => "It was based on an older session or scene",
                F::Repeated => "The same action was repeated without effect",
                F::ModeForbidden => "The current mode does not allow it",
                F::ReviewRejected => "The Confirm card was rejected or expired",
                F::NotConfirmed => "It ran, but the expected change was not seen",
                F::Unsupported => "FlyDive does not support this action",
                F::InvalidRequest => "The request was not valid",
                F::Cancelled => "It was cancelled while running",
                F::DesktopUnavailable => "The desktop could not be reached",
                F::PressUnconfirmed => {
                    "The control did not confirm the press, which may have worked"
                }
                F::DesktopError => "The system reported an error",
                F::OverlayError => "The overlay could not be drawn",
                F::ModelError => "A model request failed",
                F::Failed => "It failed for another reason",
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryStep {
    pub version: HistoryVersion,
    pub action: HistoryAction,
    pub descriptor: HistoryDescriptor,
    /// Session-local display index. No OS names or window titles.
    pub display_ref: u32,
    pub offset_ms: u64,
    pub disposition: HistoryDisposition,
    pub confirmed: bool,
    pub dry_run: bool,
    /// Absent for a step that did not fail and in older records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<StepFailure>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<HistoryStep>")]
pub struct HistorySteps(Vec<HistoryStep>);

impl HistorySteps {
    pub fn steps(&self) -> &[HistoryStep] {
        &self.0
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl TryFrom<Vec<HistoryStep>> for HistorySteps {
    type Error = &'static str;

    fn try_from(steps: Vec<HistoryStep>) -> Result<Self, Self::Error> {
        if steps.is_sorted_by_key(|s| s.offset_ms) {
            Ok(Self(steps))
        } else {
            Err("History step offsets must be monotonic")
        }
    }
}

/// Metadata only. History has no free-form text or payload fields.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryRecord {
    pub timestamp_ms: u64,
    pub session_id: Uuid,
    pub generation_id: u64,
    pub turn_id: u64,
    pub state: SessionState,
    pub elapsed_ms: u64,
    #[serde(default, skip_serializing_if = "HistorySteps::is_empty")]
    pub steps: HistorySteps,
}
