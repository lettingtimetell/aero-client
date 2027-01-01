//! The replay's own clock: which tick and partial tick, and which look, a replay time maps to.
//!
//! Every rendered frame of a recording writes a [`FrameRecord`](super::codec::FrameRecord):
//! the replay time it rendered at, the client ticks run so far and its exact partial tick. That
//! makes `virtual ticks = ticks + partial` a known value at every recorded frame. Between two
//! recorded frames the game's timer advanced linearly with time, so playback interpolates
//! linearly between them. At a recorded frame's time the result is exactly that frame's tick
//! count and partial tick, which is what makes a replayed frame identical to the recorded one.
//!
//! Nothing here reads a clock: it is a pure function of the recording, so the exporter can ask
//! for any time in any order and get the same answer.
//!
//! A frame recorded in the 60 TPS mode also carries the last sub-tick that
//! ran and that sub-tick's partial, which the player's own view and the fast entities were drawn
//! with. Between two frames of which either is such a frame the clock runs in sub-ticks
//! (`ticks * 3 + sub-tick + partial`, exact at a 60 TPS frame, three per tick at a 20 Hz one), so
//! a time maps to the sub-tick to have run and its partial as the frame timer had them. Between
//! two 20 Hz frames nothing changes.

use mc_replay::ReplayTime;

use super::codec::{world_partial, SUB_TICKS};

/// One recorded frame, reduced to what the clock needs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct FrameAnchor {
    /// The replay time it rendered at.
    pub(crate) time: ReplayTime,
    /// Client ticks run before it rendered.
    pub(crate) client_tick: u64,
    /// Its partial tick.
    pub(crate) partial: f32,
    /// The player's look (`rotationYaw`).
    pub(crate) yaw: f32,
    /// The player's look (`rotationPitch`).
    pub(crate) pitch: f32,
    /// The Zoom mod's FOV divisor.
    pub(crate) zoom: f32,
    /// [`FrameRecord::flags`](super::codec::FrameRecord::flags).
    pub(crate) flags: u8,
    /// The enchantment-glint clock this frame drew with (ms, modulo
    /// [`GLINT_CLOCK_PERIOD_MS`](super::codec::GLINT_CLOCK_PERIOD_MS)).
    pub(crate) glint_ms: u64,
    /// `GuiIngame.prevVignetteBrightness` as this frame began.
    pub(crate) vignette: f32,
    /// In the 60 TPS mode: the last sub-tick that ran, plus one (0: a 20 Hz frame). Two plain
    /// fields rather than an `Option`, which would make every anchor eight bytes larger.
    pub(crate) sub_last: u8,
    /// In the 60 TPS mode: that sub-tick's partial.
    pub(crate) sub_partial: f32,
}

impl FrameAnchor {
    fn virtual_ticks(&self) -> f64 {
        self.client_tick as f64 + f64::from(self.partial)
    }

    /// [`FrameRecord::sub`](super::codec::FrameRecord::sub): `(last sub-tick, its partial)` in
    /// the 60 TPS mode.
    pub(crate) fn sub(&self) -> Option<(u8, f32)> {
        self.sub_last
            .checked_sub(1)
            .map(|last| (last, self.sub_partial))
    }

    /// The anchor fields for a frame's [`FrameRecord::sub`](super::codec::FrameRecord::sub).
    pub(crate) fn sub_fields(sub: Option<(u8, f32)>) -> (u8, f32) {
        sub.map_or((0, 0.0), |(last, partial)| {
            (last.saturating_add(1), partial)
        })
    }

    /// The clock in sub-ticks: exact at a 60 TPS frame, three per tick at a 20 Hz one.
    fn virtual_sub_ticks(&self) -> f64 {
        let per_tick = f64::from(SUB_TICKS);
        match self.sub() {
            Some((last, partial)) => {
                self.client_tick as f64 * per_tick + f64::from(last) + f64::from(partial)
            }
            None => self.virtual_ticks() * per_tick,
        }
    }
}

/// Where the replay is at one moment: the tick count to have run, the partial tick to render
/// with, and the player's look.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ClockSample {
    /// Every tick record with `client_tick <= ticks` must have been applied.
    pub(crate) ticks: u64,
    /// The partial tick, `0.0..1.0`.
    pub(crate) partial: f32,
    /// The look to render with.
    pub(crate) yaw: f32,
    /// The look to render with.
    pub(crate) pitch: f32,
    /// The zoom divisor to render with.
    pub(crate) zoom: f32,
    /// The nearest earlier recorded frame's flags.
    pub(crate) flags: u8,
    /// The glint clock to draw with: the recorded frame's own, or the earlier frame's advanced
    /// by the elapsed replay time.
    pub(crate) glint_ms: u64,
    /// The vignette ease to start the frame from: the recorded frame's, or the earlier one's.
    pub(crate) vignette: f32,
    /// `Some(i)` when the time is exactly recorded frame `i`'s.
    pub(crate) exact_frame: Option<usize>,
    /// In the 60 TPS mode: the last sub-tick of `ticks` to have run, and the partial the
    /// player's own view and the fast entities are drawn with. `None` between 20 Hz frames.
    pub(crate) sub: Option<(u8, f32)>,
}

/// The recorded frames of a replay, in time order.
#[derive(Debug, Clone, Default)]
pub(crate) struct ReplayClock {
    frames: Vec<FrameAnchor>,
}

impl ReplayClock {
    /// Build from frames in recording order. Frames whose time or virtual tick goes backwards
    /// (which a sane recording never has) are dropped so the clock stays monotonic.
    pub(crate) fn new(frames: impl IntoIterator<Item = FrameAnchor>) -> Self {
        // Filtered in place: a `Vec` passed in keeps its buffer (std's
        // in-place collect), so a long replay's million-frame index is not held twice while the
        // clock is built, nor grown by doubling. Same frames kept as the old copy-and-push: each
        // one is compared with the last one kept.
        let mut frames: Vec<FrameAnchor> = frames.into_iter().collect();
        let mut last_kept: Option<(ReplayTime, f64)> = None;
        frames.retain(|frame| {
            let ticks = frame.virtual_ticks();
            let keep = last_kept.is_none_or(|(time, last_ticks)| {
                let goes_back = frame.time < time || ticks < last_ticks;
                !goes_back
            });
            if keep {
                last_kept = Some((frame.time, ticks));
            }
            keep
        });
        if frames.len() < frames.capacity() / 2 {
            frames.shrink_to_fit();
        }
        Self { frames }
    }

    /// The recorded frames.
    pub(crate) fn frames(&self) -> &[FrameAnchor] {
        &self.frames
    }

    /// The index of the last recorded frame at or before `time`.
    pub(crate) fn frame_at_or_before(&self, time: ReplayTime) -> Option<usize> {
        let after = self.frames.partition_point(|frame| frame.time <= time);
        after.checked_sub(1)
    }

    /// The clock at `time`. Before the first recorded frame it holds the first frame; after the
    /// last it holds the last.
    pub(crate) fn sample(&self, time: ReplayTime) -> Option<ClockSample> {
        let first = self.frames.first()?;
        let after = self.frames.partition_point(|frame| frame.time <= time);
        if after == 0 {
            return Some(Self::exact(first, None));
        }
        let index = after - 1;
        let a = &self.frames[index];
        if a.time == time || after == self.frames.len() {
            return Some(Self::exact(a, (a.time == time).then_some(index)));
        }
        let b = &self.frames[after];
        let span = (b.time - a.time) as f64;
        let t = (time - a.time) as f64 / span;
        let (ticks_u, partial, sub) = if a.sub_last == 0 && b.sub_last == 0 {
            let virtual_ticks = a.virtual_ticks() + (b.virtual_ticks() - a.virtual_ticks()) * t;
            let ticks = virtual_ticks.floor();
            // Never step back below `a`'s tick count through a rounding edge.
            let ticks_u = (ticks as u64).max(a.client_tick);
            let partial = if ticks_u as f64 > ticks {
                0.0
            } else {
                ((virtual_ticks - ticks) as f32).clamp(0.0, 0.999_999_9)
            };
            (ticks_u, partial, None)
        } else {
            Self::between_sub_ticks(a, b, t)
        };
        let lerp = |x: f32, y: f32| (f64::from(x) + (f64::from(y) - f64::from(x)) * t) as f32;
        let glint_ms = (a.glint_ms + (time - a.time) / 1_000) % super::codec::GLINT_CLOCK_PERIOD_MS;
        Some(ClockSample {
            ticks: ticks_u,
            partial,
            yaw: lerp(a.yaw, b.yaw),
            pitch: lerp(a.pitch, b.pitch),
            zoom: lerp(a.zoom, b.zoom),
            flags: a.flags,
            glint_ms,
            vignette: a.vignette,
            exact_frame: None,
            sub,
        })
    }

    /// `t` of the way from `a` to `b`, either of them a 60 TPS frame: the clock in sub-ticks
    /// ([`FrameAnchor::virtual_sub_ticks`]), which gives the tick count, the last sub-tick to
    /// have run and its partial, and the world's partial from those as the frame timer computes
    /// it ([`world_partial`]). Never before `a`.
    fn between_sub_ticks(
        a: &FrameAnchor,
        b: &FrameAnchor,
        t: f64,
    ) -> (u64, f32, Option<(u8, f32)>) {
        let (from, to) = (a.virtual_sub_ticks(), b.virtual_sub_ticks());
        let sub_ticks = (from + (to - from) * t).max(from);
        let whole = sub_ticks.floor();
        let sub_partial = ((sub_ticks - whole) as f32).clamp(0.0, 0.999_999_9);
        let whole = whole as u64;
        let per_tick = u64::from(SUB_TICKS);
        let (ticks, last) = (whole / per_tick, (whole % per_tick) as u8);
        if ticks < a.client_tick {
            return (a.client_tick, 0.0, Some((0, 0.0)));
        }
        let partial = world_partial(last, sub_partial).clamp(0.0, 0.999_999_9);
        (ticks, partial, Some((last, sub_partial)))
    }

    fn exact(frame: &FrameAnchor, exact_frame: Option<usize>) -> ClockSample {
        ClockSample {
            ticks: frame.client_tick,
            partial: frame.partial,
            yaw: frame.yaw,
            pitch: frame.pitch,
            zoom: frame.zoom,
            flags: frame.flags,
            glint_ms: frame.glint_ms,
            vignette: frame.vignette,
            exact_frame,
            sub: frame.sub(),
        }
    }

    /// The first time at which `sample(time).ticks >= ticks`, for stepping by one tick. `None`
    /// past the end.
    pub(crate) fn time_of_tick(&self, ticks: u64) -> Option<ReplayTime> {
        let first = self.frames.first()?;
        if first.client_tick >= ticks {
            return Some(first.time);
        }
        let after = self
            .frames
            .partition_point(|frame| frame.virtual_ticks() < ticks as f64);
        let b = self.frames.get(after)?;
        // Every recorded frame's partial is below 1, so the first one is always behind here; a
        // file can say otherwise.
        let Some(a) = after.checked_sub(1).map(|before| &self.frames[before]) else {
            return Some(b.time);
        };
        // Solve a.v + (b.v - a.v) * t = ticks for t, then round up to a whole microsecond so the
        // sample there has crossed the boundary.
        let span_v = b.virtual_ticks() - a.virtual_ticks();
        if span_v <= 0.0 {
            return Some(b.time);
        }
        let t = (ticks as f64 - a.virtual_ticks()) / span_v;
        let mut time = a
            .time
            .saturating_add(((b.time - a.time) as f64 * t).ceil() as u64)
            .min(b.time);
        // The boundary is a rounding error away in a recording. It is searched for by halves, which
        // takes as long wherever it is.
        let mut end = b.time;
        while time < end {
            let middle = time + (end - time) / 2;
            if self.sample(middle).is_some_and(|s| s.ticks < ticks) {
                time = middle + 1;
            } else {
                end = middle;
            }
        }
        Some(time)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(time: u64, client_tick: u64, partial: f32, yaw: f32) -> FrameAnchor {
        FrameAnchor {
            time,
            client_tick,
            partial,
            yaw,
            pitch: 0.0,
            zoom: 1.0,
            flags: 0,
            glint_ms: time / 1_000,
            vignette: 0.5,
            sub_last: 0,
            sub_partial: 0.0,
        }
    }

    /// A 60 fps recording of a 20 TPS timer: three frames per tick.
    fn sixty_fps() -> ReplayClock {
        ReplayClock::new((0..120u64).map(|i| {
            let time = i * 16_667;
            let virtual_ticks = time as f64 / 50_000.0;
            let ticks = virtual_ticks.floor();
            frame(
                time,
                100 + ticks as u64,
                (virtual_ticks - ticks) as f32,
                i as f32,
            )
        }))
    }

    #[test]
    fn a_recorded_frame_time_gives_exactly_its_ticks_partial_and_look() {
        let clock = sixty_fps();
        for (index, recorded) in clock.frames().iter().enumerate() {
            let sample = clock.sample(recorded.time).expect("a sample");
            assert_eq!(sample.ticks, recorded.client_tick);
            assert_eq!(sample.partial.to_bits(), recorded.partial.to_bits());
            assert_eq!(sample.yaw.to_bits(), recorded.yaw.to_bits());
            assert_eq!(sample.exact_frame, Some(index));
        }
    }

    #[test]
    fn between_frames_the_clock_is_monotonic_and_crosses_ticks_in_order() {
        let clock = sixty_fps();
        let mut last = (0u64, 0.0f32);
        let end = clock.frames().last().expect("frames").time;
        for time in (0..end).step_by(997) {
            let sample = clock.sample(time).expect("a sample");
            let now = (sample.ticks, sample.partial);
            assert!(
                now.0 > last.0 || (now.0 == last.0 && now.1 >= last.1),
                "time {time}: {now:?} after {last:?}"
            );
            assert!((0.0..1.0).contains(&sample.partial));
            last = now;
        }
    }

    #[test]
    fn the_look_is_interpolated_between_recorded_frames() {
        let clock = ReplayClock::new([frame(1_000, 10, 0.0, 10.0), frame(3_000, 10, 0.5, 30.0)]);
        let middle = clock.sample(2_000).expect("a sample");
        assert_eq!(middle.yaw, 20.0);
        assert_eq!(middle.ticks, 10);
        assert!((middle.partial - 0.25).abs() < 1e-6);
        // Before the first frame and after the last, the clock holds.
        assert_eq!(clock.sample(0).expect("held").yaw, 10.0);
        assert_eq!(clock.sample(9_000).expect("held").yaw, 30.0);
    }

    #[test]
    fn time_of_tick_finds_the_first_moment_a_tick_is_due() {
        let clock = sixty_fps();
        for ticks in 101..135u64 {
            let time = clock.time_of_tick(ticks).expect("in range");
            assert!(clock.sample(time).expect("sample").ticks >= ticks);
            if time > 0 {
                assert!(clock.sample(time - 1).expect("sample").ticks < ticks);
            }
        }
        assert_eq!(clock.time_of_tick(10_000), None);
    }

    /// A step by a tick is found as fast in a damaged file as in a recording, or there is none.
    #[test]
    fn a_step_is_found_among_frames_no_timer_had() {
        // A day whose world partial doesn't fit its ten ticks.
        let mut last = frame(86_400_000_000, 10, 1.0e9, 0.0);
        last.sub_last = 1;
        let clock = ReplayClock::new([frame(0, 0, 0.0, 0.0), last]);
        for ticks in 1..=10 {
            let time = clock.time_of_tick(ticks).expect("in range");
            assert!(clock.sample(time).expect("a sample").ticks >= ticks);
            assert!(clock.sample(time - 1).expect("a sample").ticks < ticks);
        }
        // The first frame is past every tick.
        for partial in [1.0e9, f32::INFINITY, f32::NAN] {
            let clock = ReplayClock::new([frame(5, 0, partial, 0.0), frame(9, 1, 0.0, 0.0)]);
            assert!(clock.time_of_tick(1).is_none_or(|time| time <= 9));
        }
    }

    /// A 144 fps recording that runs at 20 Hz until 1 s, at 60 Hz until 2 s and at 20 Hz again
    /// to 3 s, each frame as the frame timer had it: at 60 Hz the last sub-tick and its
    /// partial, and the world's partial from those.
    fn switching() -> ReplayClock {
        ReplayClock::new((0..432u64).map(|i| {
            let time = i * 6_944;
            let virtual_ticks = time as f64 / 50_000.0;
            let ticks = virtual_ticks.floor();
            let mut anchor = frame(
                time,
                100 + ticks as u64,
                (virtual_ticks - ticks) as f32,
                0.0,
            );
            if (1_000_000..2_000_000).contains(&time) {
                let sub_ticks = (virtual_ticks - ticks) * 3.0;
                let last = sub_ticks.floor();
                let sub_partial = (sub_ticks - last) as f32;
                anchor.partial = world_partial(last as u8, sub_partial);
                anchor.sub_last = last as u8 + 1;
                anchor.sub_partial = sub_partial;
            }
            anchor
        }))
    }

    /// At a 60 TPS frame's time the clock gives that frame's sub-tick
    /// and partials exactly; between frames it moves through the sub-ticks in order, gives the
    /// world partial the timer would, and runs in plain ticks between two 20 Hz frames.
    #[test]
    fn sixty_hertz_frames_clock_sub_ticks_in_order_across_switches() {
        let clock = switching();
        for (index, recorded) in clock.frames().iter().enumerate() {
            let sample = clock.sample(recorded.time).expect("a sample");
            assert_eq!(sample.sub, recorded.sub(), "frame {index}");
            assert_eq!(sample.partial.to_bits(), recorded.partial.to_bits());
            assert_eq!(sample.exact_frame, Some(index));
        }
        // Where playback stands for a sample (`Playback::position_at`): at the sub-tick in a
        // world tick that ran at 60 Hz (those drawn between 1 s and 2 s), else where the tick's
        // last sub-tick would.
        let fast_tick = |tick: u64| (120..140).contains(&tick);
        let mut last = (0u64, 0u8);
        let end = clock.frames().last().expect("frames").time;
        let mut seen_fast = 0;
        for time in (0..end).step_by(1_009) {
            let sample = clock.sample(time).expect("a sample");
            assert!((0.0..1.0).contains(&sample.partial), "time {time}");
            let now = match sample.sub {
                Some((sub, sub_partial)) => {
                    assert!(sub < SUB_TICKS && (0.0..1.0).contains(&sub_partial));
                    let timer = world_partial(sub, sub_partial).clamp(0.0, 0.999_999_9);
                    assert_eq!(sample.partial.to_bits(), timer.to_bits(), "time {time}");
                    if fast_tick(sample.ticks) {
                        seen_fast += 1;
                        (sample.ticks, sub)
                    } else {
                        (sample.ticks, SUB_TICKS - 1)
                    }
                }
                None => {
                    assert!(
                        !(1_000_000..2_000_000 - 6_944).contains(&time),
                        "time {time}"
                    );
                    (sample.ticks, SUB_TICKS - 1)
                }
            };
            assert!(now >= last, "time {time}: {now:?} after {last:?}");
            last = now;
        }
        assert!(seen_fast > 900, "{seen_fast} samples at 60 Hz");
    }

    #[test]
    fn frames_that_go_backwards_are_dropped() {
        let clock = ReplayClock::new([
            frame(0, 5, 0.5, 0.0),
            // Its ticks go backwards (5.25 after 5.5): dropped.
            frame(10, 5, 0.25, 0.0),
            frame(5, 6, 0.0, 0.0),
            // Its time goes backwards (3 after 5): dropped.
            frame(3, 7, 0.0, 0.0),
            frame(20, 6, 0.5, 0.0),
        ]);
        let times: Vec<u64> = clock.frames().iter().map(|anchor| anchor.time).collect();
        assert_eq!(times, vec![0, 5, 20]);
    }
}
