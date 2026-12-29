//! Which windows FlyDive opened itself, and the user has not used since. Only
//! those may close without a card.
use std::collections::HashSet;

use crate::desktop::WindowIdentity;

#[derive(Default)]
pub(super) struct OpenedWindows {
    /// Clicks, scrolls and key presses of the user so far.
    inputs: u64,
    launches: Vec<Launch>,
}

struct Launch {
    process: WindowIdentity,
    before: HashSet<String>,
}

/// Every window that existed just before a launch, hidden ones included.
pub(super) struct Before {
    inputs: u64,
    ids: HashSet<String>,
}

impl Before {
    /// Read `inputs` first, so that input during the enumeration counts.
    pub fn new(inputs: u64, windows: Vec<WindowIdentity>) -> Self {
        Self {
            inputs,
            ids: windows.into_iter().map(|w| w.id).collect(),
        }
    }

    pub fn is_new(&self, id: &str) -> bool {
        !self.ids.contains(id)
    }
}

impl OpenedWindows {
    pub fn inputs(&self) -> u64 {
        self.inputs
    }

    /// The user may have worked in any of the windows.
    pub fn user_input(&mut self) {
        self.inputs += 1;
        self.launches.clear();
    }

    /// `front` came to the front after a launch.
    pub fn add(&mut self, before: &Before, front: WindowIdentity) {
        if self.inputs == before.inputs
            && before.is_new(&front.id)
            && front.process_id.is_some()
            && front.lifetime.is_some()
        {
            self.launches.push(Launch {
                process: front,
                before: before.ids.clone(),
            });
        }
    }

    /// Compares the process and not the window, because a start screen makes
    /// way for the real window.
    pub fn owns(&self, window: &WindowIdentity) -> bool {
        self.launches.iter().any(|launch| {
            launch.process.process_id == window.process_id
                && launch.process.lifetime == window.lifetime
                && !launch.before.contains(&window.id)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(id: &str, pid: u32, start: &str) -> WindowIdentity {
        WindowIdentity {
            id: id.into(),
            app: Some("app.exe".into()),
            process_id: Some(pid),
            lifetime: Some(start.into()),
        }
    }

    #[test]
    fn only_new_windows_of_the_launched_process_are_ours() {
        let mut opened = OpenedWindows::default();
        let before = Before::new(0, vec![window("1", 7, "a")]);
        // A hidden window that the launch only showed again.
        opened.add(&before, window("1", 7, "a"));
        assert!(!opened.owns(&window("1", 7, "a")));
        opened.add(&before, window("2", 7, "a"));
        assert!(opened.owns(&window("2", 7, "a")));
        assert!(opened.owns(&window("3", 7, "a")));
        for other in [
            window("1", 7, "a"),
            window("2", 8, "a"),
            window("2", 7, "b"),
        ] {
            assert!(!opened.owns(&other));
        }
    }

    #[test]
    fn user_input_ends_it_even_during_the_launch() {
        let mut opened = OpenedWindows::default();
        let before = Before::new(opened.inputs(), vec![]);
        opened.add(&before, window("2", 7, "a"));
        opened.user_input();
        assert!(!opened.owns(&window("2", 7, "a")));
        opened.add(&before, window("2", 7, "a"));
        assert!(!opened.owns(&window("2", 7, "a")));
    }
}
