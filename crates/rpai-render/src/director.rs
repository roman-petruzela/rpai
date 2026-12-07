//! Turns assistant state and events into scenes: where the camera looks, how
//! fast it turns, which cluster is lit, how busy the network is.

use rpai_proto::AssistantState;

use crate::graph::Graph;

/// Camera goal for the current moment.
#[derive(Clone, Copy, Debug)]
pub struct CamTarget {
    pub dist: f32,
    pub scale: f32,
    /// Idle rotation speed (rad/s) when no cluster is in focus.
    pub yaw_speed: f32,
    pub look: [f32; 3],
    /// Yaw that brings the focused cluster beside the head.
    pub yaw_to: Option<f32>,
}

#[derive(Debug)]
pub struct Director {
    pub state: AssistantState,
    pub state_time: f32,
    focus: Option<usize>,
    /// Seconds the focus stays after its trigger ended.
    hold: f32,
    /// Focus is kept while a tool call is running.
    pinned: bool,
    /// State requested while the error look is still being held.
    pending: Option<AssistantState>,
}

impl Default for Director {
    fn default() -> Self {
        Self::new()
    }
}

impl Director {
    pub fn new() -> Self {
        Self {
            state: AssistantState::Idle,
            state_time: 0.0,
            focus: None,
            hold: 0.0,
            pinned: false,
            pending: None,
        }
    }

    /// The error look stays at least this long before the next state shows.
    const ERROR_HOLD: f32 = 3.0;

    pub fn set_state(&mut self, state: AssistantState) {
        if self.state == AssistantState::Error
            && state != AssistantState::Error
            && self.state_time < Self::ERROR_HOLD
        {
            self.pending = Some(state);
            return;
        }
        self.pending = None;
        if state != self.state {
            self.state = state;
            self.state_time = 0.0;
        }
    }

    /// Looks at a cluster for `hold` seconds (or until unpinned).
    pub fn focus_on(&mut self, cat: usize, hold: f32, pin: bool) {
        self.focus = Some(cat);
        self.hold = hold;
        self.pinned = pin;
    }

    pub fn release(&mut self, hold: f32) {
        self.pinned = false;
        self.hold = hold;
    }

    pub fn tick(&mut self, dt: f32) {
        self.state_time += dt;
        if let Some(next) = self.pending {
            if self.state_time >= Self::ERROR_HOLD {
                self.set_state(next);
            }
        }
        if !self.pinned && self.focus.is_some() {
            self.hold -= dt;
            if self.hold <= 0.0 {
                self.focus = None;
            }
        }
    }

    /// Cluster in focus; a tool state without explicit focus looks at `tools`.
    pub fn focus(&self) -> Option<usize> {
        self.focus
    }

    /// Whether the whole network is highlighted (model is working).
    pub fn all_lit(&self) -> bool {
        self.state == AssistantState::Thinking
    }

    /// New pulses per second along random edges. Idle stays quiet: nothing
    /// is faked while nothing happens.
    pub fn pulse_rate(&self) -> f32 {
        match self.state {
            AssistantState::Thinking => 12.0,
            AssistantState::Tool => 8.0,
            AssistantState::Speaking => 4.0,
            AssistantState::Queued => 2.0,
            AssistantState::Error => 1.5,
            AssistantState::Paused | AssistantState::Idle => 0.0,
        }
    }

    pub fn cam_target(&self, graph: &Graph) -> CamTarget {
        let mut t = CamTarget {
            dist: 2.9,
            scale: 1.0,
            yaw_speed: 0.14,
            look: [0.0; 3],
            yaw_to: None,
        };
        match self.state {
            AssistantState::Thinking => {
                t.dist = 2.65;
                t.scale = 0.85;
                t.yaw_speed = 0.5;
            }
            AssistantState::Speaking => t.dist = 3.2,
            AssistantState::Error => t.yaw_speed = 0.04,
            AssistantState::Paused => t.yaw_speed = 0.05,
            _ => {}
        }
        if let Some(cat) = self.focus {
            let h = &graph.nodes[graph.hubs[cat]];
            let phi = h.pos[0].atan2(h.pos[2]);
            t.yaw_to = Some(phi - std::f32::consts::PI + 0.85);
            t.dist = 2.1;
            t.look = [h.pos[0] * 0.22, h.pos[1] * 0.22, h.pos[2] * 0.22];
        }
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focus_expires_unless_pinned() {
        let mut d = Director::new();
        d.focus_on(1, 1.0, false);
        d.tick(0.5);
        assert_eq!(d.focus(), Some(1));
        d.tick(0.6);
        assert_eq!(d.focus(), None);
        d.focus_on(2, 1.0, true);
        d.tick(5.0);
        assert_eq!(d.focus(), Some(2));
        d.release(0.5);
        d.tick(0.6);
        assert_eq!(d.focus(), None);
    }

    #[test]
    fn error_look_is_held() {
        let mut d = Director::new();
        d.set_state(AssistantState::Error);
        d.set_state(AssistantState::Idle);
        assert_eq!(d.state, AssistantState::Error);
        d.tick(3.1);
        assert_eq!(d.state, AssistantState::Idle);
    }

    #[test]
    fn idle_is_quiet() {
        assert_eq!(Director::new().pulse_rate(), 0.0);
    }
}
