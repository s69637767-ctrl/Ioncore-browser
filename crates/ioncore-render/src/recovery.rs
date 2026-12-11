//! Pure recovery policy. GPU resources and CEF browser state stay outside it.

use std::time::{Duration, Instant};

const MAX_RECOVERIES: u8 = 4;
const RETRY_DELAY: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Extent {
    pub width: u32,
    pub height: u32,
}

impl Extent {
    pub fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Suspended,
    Ready,
    Reconfigure,
    RecreateDevice,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Skip,
    Reconfigure,
    RecreateDevice,
    Stop,
}

#[derive(Debug)]
pub struct Recovery {
    state: State,
    extent: Extent,
    device_valid: bool,
    failures: u8,
    retry_at: Option<Instant>,
    generation: u64,
}

impl Recovery {
    pub fn new(extent: Extent) -> Self {
        Self {
            state: if extent.is_empty() {
                State::Suspended
            } else {
                State::Reconfigure
            },
            extent,
            device_valid: true,
            failures: 0,
            retry_at: None,
            generation: 0,
        }
    }

    pub fn state(&self) -> State {
        self.state
    }
    pub fn extent(&self) -> Extent {
        self.extent
    }
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn can_present(&self, now: Instant) -> bool {
        self.state == State::Ready && self.retry_at.is_none_or(|deadline| now >= deadline)
    }

    pub fn resize(&mut self, extent: Extent) {
        self.extent = extent;
        if self.state == State::Failed {
            return;
        }
        self.state = if extent.is_empty() {
            State::Suspended
        } else if self.device_valid {
            State::Reconfigure
        } else {
            State::RecreateDevice
        };
    }

    pub fn device_lost(&mut self) {
        self.device_valid = false;
        if self.state != State::Failed {
            self.state = if self.extent.is_empty() {
                State::Suspended
            } else {
                State::RecreateDevice
            };
        }
    }

    pub fn surface_error(&mut self, error: &wgpu::SurfaceError) {
        if self.state == State::Failed {
            return;
        }
        match error {
            wgpu::SurfaceError::Timeout => {}
            wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated => {
                if !self.extent.is_empty() && self.device_valid {
                    self.state = State::Reconfigure;
                }
            }
            wgpu::SurfaceError::OutOfMemory => self.state = State::Failed,
            wgpu::SurfaceError::Other => self.device_lost(),
        }
    }

    pub fn action(&self, now: Instant) -> Action {
        if self.state == State::Failed {
            return Action::Stop;
        }
        if self.retry_at.is_some_and(|deadline| now < deadline) {
            return Action::Skip;
        }
        match self.state {
            State::Suspended | State::Ready => Action::Skip,
            State::Reconfigure => Action::Reconfigure,
            State::RecreateDevice => Action::RecreateDevice,
            State::Failed => Action::Stop,
        }
    }

    /// Call only after resources for the requested recovery have been built.
    pub fn recovered(&mut self) {
        self.device_valid = true;
        self.generation = self.generation.saturating_add(1);
        self.retry_at = None;
        self.state = if self.extent.is_empty() {
            State::Suspended
        } else {
            State::Ready
        };
    }

    /// A successful present, rather than allocation alone, resets the budget.
    pub fn presented(&mut self) {
        self.failures = 0;
    }

    pub fn retry(&mut self, now: Instant) {
        if self.state == State::Failed {
            return;
        }
        self.failures = self.failures.saturating_add(1);
        if self.failures >= MAX_RECOVERIES {
            self.state = State::Failed;
            self.retry_at = None;
        } else {
            self.retry_at = now.checked_add(RETRY_DELAY * u32::from(self.failures));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: Extent = Extent {
        width: 1280,
        height: 720,
    };

    #[test]
    fn minimized_device_loss_survives_restore() {
        let mut recovery = Recovery::new(SIZE);
        recovery.recovered();
        recovery.resize(Extent {
            width: 0,
            height: 0,
        });
        recovery.device_lost();
        assert_eq!(recovery.state(), State::Suspended);
        recovery.resize(SIZE);
        assert_eq!(recovery.action(Instant::now()), Action::RecreateDevice);
        recovery.recovered();
        assert_eq!(recovery.state(), State::Ready);
        assert_eq!(recovery.generation(), 2);
    }

    #[test]
    fn surface_loss_preserves_device_but_oom_is_terminal() {
        let mut recovery = Recovery::new(SIZE);
        recovery.recovered();
        recovery.surface_error(&wgpu::SurfaceError::Timeout);
        assert_eq!(recovery.state(), State::Ready);
        recovery.surface_error(&wgpu::SurfaceError::Lost);
        assert_eq!(recovery.action(Instant::now()), Action::Reconfigure);
        recovery.surface_error(&wgpu::SurfaceError::OutOfMemory);
        recovery.resize(SIZE);
        assert_eq!(recovery.action(Instant::now()), Action::Stop);
    }

    #[test]
    fn repeated_failures_are_bounded_and_back_off() {
        let now = Instant::now();
        let mut recovery = Recovery::new(SIZE);
        recovery.retry(now);
        assert_eq!(recovery.action(now), Action::Skip);
        assert_eq!(
            recovery.action(now + Duration::from_secs(1)),
            Action::Reconfigure
        );
        // Allocating resources without presenting must not hide a failure loop.
        recovery.recovered();
        recovery.device_lost();
        for _ in 0..3 {
            recovery.retry(now);
        }
        assert_eq!(recovery.action(now + Duration::from_secs(10)), Action::Stop);
    }

    #[test]
    fn device_loss_cannot_be_downgraded_to_surface_recovery() {
        let mut recovery = Recovery::new(SIZE);
        recovery.recovered();
        recovery.device_lost();
        recovery.surface_error(&wgpu::SurfaceError::Outdated);
        assert_eq!(recovery.action(Instant::now()), Action::RecreateDevice);
        assert!(!recovery.can_present(Instant::now()));
    }
}
