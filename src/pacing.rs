//! Frame pacing and shader time. Pure logic, no Windows calls.

use std::time::Duration;

/// Decides when the next frame is due. All times are measured from one fixed origin.
#[derive(Debug)]
pub struct Pacer {
    interval: Duration,
    next: Duration,
}

impl Pacer {
    pub fn new(fps: u32, now: Duration) -> Self {
        Self {
            interval: Duration::from_secs(1) / fps.clamp(1, 240),
            next: now,
        }
    }

    /// Time left until the next frame, zero if it is due.
    pub fn wait(&self, now: Duration) -> Duration {
        self.next.saturating_sub(now)
    }

    /// Call when a frame starts. Missed frames are dropped, never caught up in a burst.
    pub fn frame_started(&mut self, now: Duration) {
        self.next += self.interval;
        if self.next <= now {
            self.next = now + self.interval;
        }
    }

    /// Call when rendering continues after a pause.
    pub fn restart(&mut self, now: Duration) {
        self.next = now;
    }
}

/// Seconds passed to the shader. Stands still while paused.
#[derive(Debug, Default)]
pub struct ShaderClock {
    seconds: f64,
    last: Option<Duration>,
}

impl ShaderClock {
    /// Longest step a single frame may add, so a stall never shows as a jump.
    const MAX_STEP: f64 = 0.1;
    /// Up to here the steps of the 32-bit float are at most 2 ms.
    const LONG: f64 = 4.0 * 3600.0;

    pub fn tick(&mut self, now: Duration, speed: f64) -> f32 {
        if let Some(last) = self.last {
            let step = now.saturating_sub(last).as_secs_f64();
            self.seconds += step.min(Self::MAX_STEP) * speed;
        }
        self.last = Some(now);
        self.seconds as f32
    }

    /// Starts again at zero after many hours. The shader gets a 32-bit float whose
    /// steps grow with its value, and after days motion would become uneven. Only
    /// call this while nobody can see the wallpaper, because the picture jumps.
    pub fn rewind_if_long(&mut self) {
        if self.seconds > Self::LONG {
            self.seconds = 0.0;
        }
    }

    /// The next tick after a pause adds no time.
    pub fn pause(&mut self) {
        self.last = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(v: u64) -> Duration {
        Duration::from_millis(v)
    }

    #[test]
    fn frames_are_spaced_by_the_interval() {
        let mut p = Pacer::new(10, ms(0));
        assert_eq!(p.wait(ms(0)), ms(0));
        p.frame_started(ms(0));
        assert_eq!(p.wait(ms(0)), ms(100));
        assert_eq!(p.wait(ms(60)), ms(40));
    }

    #[test]
    fn small_delays_do_not_lower_the_average_rate() {
        let mut p = Pacer::new(10, ms(0));
        p.frame_started(ms(0));
        p.frame_started(ms(107));
        assert_eq!(p.wait(ms(107)), ms(93));
    }

    #[test]
    fn missed_frames_are_dropped() {
        let mut p = Pacer::new(10, ms(0));
        p.frame_started(ms(0));
        p.frame_started(ms(950));
        assert_eq!(p.wait(ms(950)), ms(100));
    }

    #[test]
    fn time_freezes_while_paused() {
        let mut c = ShaderClock::default();
        c.tick(ms(0), 1.0);
        let before = c.tick(ms(50), 1.0);
        c.pause();
        assert_eq!(c.tick(ms(60_000), 1.0), before);
        assert!((c.tick(ms(60_050), 1.0) - before - 0.05).abs() < 1e-6);
    }

    #[test]
    fn time_starts_again_only_after_many_hours() {
        let after = |seconds| {
            let mut c = ShaderClock {
                seconds,
                last: None,
            };
            c.rewind_if_long();
            c.seconds
        };
        assert_eq!(after(3600.0), 3600.0);
        assert_eq!(after(20_000.0), 0.0);
    }

    #[test]
    fn speed_scales_time_and_stalls_are_capped() {
        let mut c = ShaderClock::default();
        c.tick(ms(0), 2.0);
        assert!((c.tick(ms(50), 2.0) - 0.1).abs() < 1e-6);
        assert!((c.tick(ms(5_050), 1.0) - 0.2).abs() < 1e-6);
    }
}
