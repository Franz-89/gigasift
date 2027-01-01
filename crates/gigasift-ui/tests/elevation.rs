#![cfg(windows)]

use gigasift_ui::{ElevationAction, ElevationInput, ElevationState, elevation_intent};

struct FakeWindow {
    state: ElevationState,
    launches: usize,
    closes: usize,
}

impl FakeWindow {
    fn new(state: ElevationState) -> Self {
        Self {
            state,
            launches: 0,
            closes: 0,
        }
    }

    fn input(&mut self, input: ElevationInput) {
        let intent = elevation_intent(self.state, input);
        self.state = intent.state;
        match intent.action {
            ElevationAction::Launch => self.launches += 1,
            ElevationAction::Close => self.closes += 1,
            ElevationAction::None => {}
        }
    }
}

#[test]
fn elevation_is_asked_once_at_start_and_a_refusal_keeps_the_window() {
    use ElevationInput::*;
    use ElevationState::*;

    let mut window = FakeWindow::new(FirstStart);
    window.input(Shown { ask: true });
    assert_eq!(window.launches, 1);
    window.input(Finished(false));
    assert_eq!(window.closes, 0);
    assert_eq!(window.state, Ready);
    window.input(Shown { ask: true });
    assert_eq!(window.launches, 1);

    window.input(Retry);
    window.input(Retry);
    assert_eq!(window.launches, 2);
    window.input(Finished(true));
    window.input(Finished(true));
    assert_eq!(window.closes, 1);

    for state in [Elevated, Ready] {
        let mut window = FakeWindow::new(state);
        window.input(Shown { ask: true });
        assert_eq!(window.launches, 0);
    }
}
