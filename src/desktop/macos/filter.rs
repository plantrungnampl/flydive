use super::InputSource;

// Canvas, bar, panel and answer label. Zero denotes an ordered-out surface.
// Also passed by value to the capture bridge.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct FilterCacheState {
    pub generation: u64,
    pub display: u32,
    pub ids: [u32; 4],
}
impl FilterCacheState {
    pub fn covers(self, next: Self) -> bool {
        self.display == next.display
            && self.generation == next.generation
            && covers_ids(self.ids, next.ids)
    }
}

pub fn covers_ids(old: [u32; 4], next: [u32; 4]) -> bool {
    old == next || next.into_iter().all(|id| id == 0 || old.contains(&id))
}

pub fn active_ids(mut ids: [u32; 4]) -> ([u32; 4], usize) {
    ids.sort_unstable();
    let hidden = ids.partition_point(|&id| id == 0);
    ids.rotate_left(hidden);
    (ids, ids.len() - hidden)
}

// A visible window can have no interactive region (TrayOnly).
pub fn valid_hud(ids: [u32; 4], pill_surface: bool, panel: bool, label: bool) -> bool {
    ids[0] != 0 && pill_surface == (ids[1] != 0) && panel == (ids[2] != 0) && label == (ids[3] != 0)
}

pub fn event_source(pid: i64, data: i64, marker: i64) -> InputSource {
    if data == marker {
        InputSource::Synthetic
    } else if pid == 0 {
        InputSource::Physical
    } else {
        InputSource::ExternalInjected
    }
}

pub fn on_overlay(ids: [u32; 4], target: i64, inside: bool) -> bool {
    if target == 0 {
        inside
    } else {
        ids[1..].iter().any(|id| target == i64::from(*id))
    }
}

pub enum Hit {
    Outside,
    Panel,
    Pill,
    TrustedPill,
    Label,
}

// This only exempts a click from takeover. AppKit authenticates the decision.
pub fn button_on_overlay(
    source: InputSource,
    ids: [u32; 4],
    target: i64,
    recipient: i64,
    hit: Hit,
) -> bool {
    let own = i64::from(std::process::id());
    if source != InputSource::Physical || (recipient != 0 && recipient != own) {
        return false;
    }
    let inside = match hit {
        Hit::Pill | Hit::TrustedPill => ids[1] != 0,
        Hit::Panel => ids[2] != 0,
        Hit::Label => ids[3] != 0,
        Hit::Outside => false,
    };
    // The annotated window can disagree with the recipient on a trusted click.
    on_overlay(ids, target, inside)
        || (recipient == own && inside && matches!(hit, Hit::TrustedPill))
}
