//! A leak on purpose, to test the memory limit with. Only [`ENV`] switches it on, for example
//! `kind=world;rate=100;after=10;most=4000`: from the tenth second in a world on, 100 MB a second,
//! 4000 MB at the very most.
//!
//! The kinds:
//! - `world`: from the game's allocator, given back when the world is left;
//! - `heap`: from the game's allocator, never given back;
//! - `outside`: past the game's allocator, as drivers and system libraries take it, never given
//!   back;
//! - `graphics`: graphics buffers without a label, never given back;
//! - `graphics-world`: the same, given back when the world is left.
//!
//! `block=64` takes it in blocks of 64 KB (1024 without it). `anywhere=1` leaks in the menus too.
//! `hang=1` stops the game thread when the leak begins and goes on with `outside` from another
//! thread.

use std::time::{Duration, Instant};

use mc_render::memory_limit::cap::take_outside_the_allocator;

/// The switch.
const ENV: &str = "MC_MEMORY_LEAK_TEST";

const MEGABYTE: u64 = 1 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Heap,
    Outside,
    Graphics,
}

/// The leak and what it has taken.
#[derive(Debug)]
pub(super) struct Leak {
    kind: Kind,
    /// Given back when the world is left.
    worlds: bool,
    /// Bytes a second.
    rate: u64,
    after: Duration,
    /// Bytes.
    most: u64,
    block: u64,
    anywhere: bool,
    hang: bool,
    /// When it could begin, and what was taken until then.
    since: Option<(Instant, u64)>,
    taken: u64,
    heap: Vec<Vec<u8>>,
    buffers: Vec<wgpu::Buffer>,
}

impl Leak {
    /// The leak that [`ENV`] asks for, if it does.
    pub(super) fn from_env() -> Option<Self> {
        let text = std::env::var(ENV).ok()?;
        let leak = Self::parse(&text);
        match &leak {
            Some(leak) => tracing::warn!(?leak, "a memory leak on purpose, for a test"),
            None => tracing::warn!(text, "{ENV} is not understood"),
        }
        leak
    }

    fn parse(text: &str) -> Option<Self> {
        let value = |key: &str| {
            text.split(';')
                .find_map(|part| part.trim().strip_prefix(key)?.strip_prefix('='))
        };
        let number = |key: &str, default: u64| {
            value(key).map_or(Some(default), |value| value.parse::<u64>().ok())
        };
        let (kind, worlds) = match value("kind")? {
            "world" => (Kind::Heap, true),
            "heap" => (Kind::Heap, false),
            "outside" => (Kind::Outside, false),
            "graphics" => (Kind::Graphics, false),
            "graphics-world" => (Kind::Graphics, true),
            _ => return None,
        };
        Some(Self {
            kind,
            worlds,
            rate: number("rate", 100)? * MEGABYTE,
            after: Duration::from_secs(number("after", 10)?),
            most: number("most", 4000)? * MEGABYTE,
            block: number("block", 1024)?.clamp(4, 65_536) * 1024,
            anywhere: number("anywhere", 0)? != 0,
            hang: number("hang", 0)? != 0,
            since: None,
            taken: 0,
            heap: Vec::new(),
            buffers: Vec::new(),
        })
    }

    /// Once a frame.
    pub(super) fn step(&mut self, in_world: bool, now: Instant, device: Option<&wgpu::Device>) {
        if !in_world && !self.anywhere {
            self.since = None;
            if self.worlds {
                self.taken = 0;
                self.heap = Vec::new();
                self.buffers = Vec::new();
            }
            return;
        }
        let (since, before) = *self.since.get_or_insert((now, self.taken));
        let Some(leaking) = now.saturating_duration_since(since).checked_sub(self.after) else {
            return;
        };
        if self.hang {
            self.hang();
        }
        let due = before.saturating_add((leaking.as_secs_f64() * self.rate as f64) as u64);
        while self.taken + self.block <= due.min(self.most) && self.take(device) {
            self.taken += self.block;
        }
    }

    /// Take one block; whether that worked.
    fn take(&mut self, device: Option<&wgpu::Device>) -> bool {
        match self.kind {
            Kind::Heap => {
                self.heap.push(vec![1; self.block as usize]);
                true
            }
            Kind::Outside => take_outside_the_allocator(self.block as usize),
            Kind::Graphics => {
                let Some(device) = device else {
                    return false;
                };
                self.buffers
                    .push(device.create_buffer(&wgpu::BufferDescriptor {
                        label: None,
                        size: self.block,
                        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    }));
                true
            }
        }
    }

    /// Stop this thread for good, and leak on from another one.
    fn hang(&self) -> ! {
        let (block, most) = (self.block, self.most);
        let pause = Duration::from_secs_f64(block as f64 / self.rate.max(1) as f64);
        let leaking = std::thread::Builder::new().spawn(move || {
            let mut taken = 0;
            while taken < most {
                if take_outside_the_allocator(block as usize) {
                    taken += block;
                }
                std::thread::sleep(pause);
            }
        });
        if let Err(error) = leaking {
            tracing::warn!(%error, "no thread for the leak");
        }
        tracing::warn!("the game thread stops here, for a test");
        loop {
            std::thread::sleep(Duration::from_secs(60));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_reads_its_fields() {
        let leak = Leak::parse("kind=outside; rate=200;after=0;most=8").expect("a leak");
        assert_eq!((leak.kind, leak.worlds), (Kind::Outside, false));
        assert_eq!((leak.rate, leak.most), (200 * MEGABYTE, 8 * MEGABYTE));
        assert!(!leak.hang && !leak.anywhere);
        assert!(Leak::parse("rate=5").is_none());
        assert!(Leak::parse("kind=world;rate=fast").is_none());
    }

    /// It grows by its rate in a world, never beyond its bound, and gives a world's part back.
    #[test]
    fn a_worlds_leak_grows_and_goes_with_the_world() {
        let mut leak = Leak::parse("kind=world;rate=4;after=2;most=6").expect("a leak");
        let start = Instant::now();
        let at = |leak: &mut Leak, in_world, seconds| {
            leak.step(in_world, start + Duration::from_secs(seconds), None);
            leak.heap.iter().map(Vec::len).sum::<usize>() as u64 / MEGABYTE
        };
        assert_eq!(at(&mut leak, false, 0), 0);
        assert_eq!(at(&mut leak, true, 10), 0);
        assert_eq!(at(&mut leak, true, 11), 0);
        assert_eq!(at(&mut leak, true, 13), 4);
        assert_eq!(at(&mut leak, true, 60), 6);
        assert_eq!(at(&mut leak, false, 61), 0);
        assert_eq!(at(&mut leak, true, 70), 0);
        assert_eq!(at(&mut leak, true, 73), 4);
    }
}
