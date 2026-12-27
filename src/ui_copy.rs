pub const STATUS_READY: &str = "Ready";
pub const STATUS_LISTENING: &str = "Listening";
pub const STATUS_RUNNING: &str = "Running";
pub const STATUS_PAUSED: &str = "Paused (you have control)";
pub const STATUS_EDITING: &str = "Type a command...";
pub const STATUS_REVIEWING: &str = "Confirm action";
pub const STATUS_TERMINATED: &str = "Stopped";
pub const BTN_STOP: &str = "Stop";
pub const BTN_RESUME: &str = "Resume";
pub const BTN_CONFIRM: &str = "Confirm";
pub const BTN_CANCEL: &str = "Cancel";
pub const PLACEHOLDER_INPUT: &str = "Ask FlyDive to do something...";
pub const HINT_DOUBLE_ESC: &str = "Double-Esc to stop";
pub const FMT_AUTO_CANCEL: &str = "Cancels in {}s";
pub const ERR_MISSING_ENV: &str = "Missing environment variable {} for profile '{}'. Set it in your shell or ~/.config/flydive/env.";
/// For the model. The user approved this step, but it was not carried out.
pub const ERR_STEP_NOT_DONE: &str = "Not done. The screen changed before this approved step was carried out. Look at the screen again, then propose the step again only if it is still right.";
/// For the model. Windows drops input to a window with more rights than FlyDive.
pub const ERR_ELEVATED_WINDOW: &str = "Not done. This window runs as administrator, so Windows blocks FlyDive from clicking or typing in it. Do not try again in this window. Do what you can elsewhere, then tell the user which step they must do themselves.";
pub const ERR_DRIFT_CANCELLED: &str = "Screen changed before confirm. Action cancelled.";
pub const ERR_MCP_BLOCKED: &str = "Action rejected: session is currently {}.";
pub const ERR_REVIEW_UNAVAILABLE: &str =
    "Action requires local confirmation, which is unavailable on the active overlay.";
pub const PHASE_THINKING: &str = "Thinking...";
pub const PHASE_LOCATING: &str = "Locating...";
pub const PHASE_MOVING: &str = "Moving...";
pub const PHASE_CLICKING: &str = "Clicking...";
pub const PHASE_DRAGGING: &str = "Dragging...";
pub const PHASE_SCROLLING: &str = "Scrolling...";
pub const PHASE_TYPING: &str = "Typing...";
pub const PHASE_CHECKING: &str = "Checking...";
