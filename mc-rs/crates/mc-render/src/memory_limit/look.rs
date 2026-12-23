//! What the operating system says about memory: the game's own, the PC's and the graphics card's.
//!
//! [`Reader::look`] takes a few system calls (tens of microseconds together) and is made for a
//! thread of its own; nothing here touches the frame loop.
//!
//! **The PC's side.** Windows hands out memory up to its commit limit: RAM plus page file. With a
//! page file that Windows manages (the normal setting) that limit is no wall, because the file
//! grows when it is reached, up to three times the RAM or an eighth of its disk. With a page file
//! of a fixed size, or none, it is one. [`Pc::can_commit`] is what programs can still get either
//! way, with the growth that is possible counted in ([`page_file_growth`]).

use super::GIB;
#[cfg(windows)]
use super::MIB;

/// The memory of the game and of the PC at one moment, in bytes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Look {
    /// What the process has committed: everything it holds in RAM or in the page file, and on
    /// Windows the memory it uses on the graphics card as well.
    pub committed: u64,
    /// The part of the process that is in RAM now.
    pub resident: u64,
    /// The graphics memory of the process, where the system says it.
    pub graphics: Option<Graphics>,
    /// The PC, where the system says it.
    pub pc: Option<Pc>,
}

/// The graphics memory of the process.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Graphics {
    /// In use: on the card itself, or in the PC's memory for a chip without memory of its own.
    pub used: u64,
    /// What Windows lets the game use of it at the moment.
    pub budget: u64,
    /// In use in the PC's memory by a card that has its own.
    pub shared: u64,
    /// The memory of the card itself; 0 for a chip that shares the PC's.
    pub card: u64,
}

/// The PC's memory.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Pc {
    /// All of its RAM that the system can use.
    pub ram: u64,
    /// The RAM that is free (or can be freed at once).
    pub ram_free: u64,
    /// What all programs together have committed (0 where the system does not say).
    pub committed: u64,
    /// What they can commit without the page file growing (0 where the system does not say).
    pub commit_limit: u64,
    /// What they can still commit, with the growth the page file has room for.
    pub can_commit: u64,
}

impl Look {
    /// What the memory limit counts: the game's memory in RAM and in the page file. The graphics
    /// card's own memory does not count. Never less than what the process has in RAM, for a
    /// driver that does not put the card's memory into the process's commit.
    #[must_use]
    pub fn used(&self) -> u64 {
        self.committed
            .saturating_sub(self.on_card())
            .max(self.resident)
    }

    /// The part of the game's graphics memory that is on the card itself.
    #[must_use]
    pub fn on_card(&self) -> u64 {
        self.graphics
            .map_or(0, |graphics| graphics.used.min(graphics.card))
    }
}

/// The graphics card the game runs on, to find it again among the system's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Card {
    /// The PCI vendor.
    pub vendor: u32,
    /// The PCI device.
    pub device: u32,
    /// It has memory of its own.
    pub own_memory: bool,
}

impl Card {
    /// The card of a wgpu adapter.
    #[must_use]
    pub fn of(info: &wgpu::AdapterInfo) -> Self {
        Self {
            vendor: info.vendor,
            device: info.device,
            own_memory: info.device_type == wgpu::DeviceType::DiscreteGpu,
        }
    }
}

/// One entry of the system's page file setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageFile {
    /// Windows sizes it: on this drive, or (`None`) on the one it picks.
    Managed(Option<char>),
    /// It ends at this many bytes, on this drive.
    UpTo(char, u64),
}

/// The entries of the registry value `PagingFiles`: `?:\pagefile.sys` (Windows manages all of
/// it), `C:\pagefile.sys 0 0` (Windows manages the one on that drive) or
/// `C:\pagefile.sys 4096 8192` (first and largest size in megabytes). An empty list is a PC
/// without a page file.
#[must_use]
pub fn parse_page_files<'a>(entries: impl IntoIterator<Item = &'a str>) -> Vec<PageFile> {
    entries
        .into_iter()
        .filter_map(|entry| {
            let entry = entry.trim();
            let drive = entry.chars().next()?.to_ascii_uppercase();
            let mut numbers = entry
                .split_whitespace()
                .rev()
                .map_while(|word| word.parse::<u64>().ok());
            let most = numbers.next();
            let sized = numbers.next().is_some();
            Some(match most {
                Some(megabytes) if sized && megabytes > 0 => {
                    PageFile::UpTo(drive, megabytes.saturating_mul(1 << 20))
                }
                _ => PageFile::Managed(drive.is_ascii_alphabetic().then_some(drive)),
            })
        })
        .collect()
}

/// How much larger the page files can still get, in bytes. `now` is their size at the moment and
/// `disk` gives a drive's whole and free size.
#[must_use]
pub fn page_file_growth(
    files: &[PageFile],
    ram: u64,
    now: u64,
    disk: impl Fn(Option<char>) -> Option<(u64, u64)>,
) -> u64 {
    let mut most = 0_u64;
    let mut free = 0_u64;
    for file in files {
        let (drive, limit) = match *file {
            // Windows's own rule: three times the RAM or 4 GB, whichever is larger, and no more
            // than an eighth of the disk.
            PageFile::Managed(drive) => (drive, (ram.saturating_mul(3)).max(4 * GIB)),
            PageFile::UpTo(drive, limit) => (Some(drive), limit),
        };
        let Some((disk_size, disk_free)) = disk(drive) else {
            continue;
        };
        most = most.saturating_add(match file {
            PageFile::Managed(_) => limit.min(disk_size / 8),
            PageFile::UpTo(..) => limit,
        });
        // The last gigabyte of a disk stays free.
        free = free.saturating_add(disk_free.saturating_sub(GIB));
    }
    most.saturating_sub(now).min(free)
}

/// Reads the system's figures. Lives on the thread that watches them.
#[derive(Debug)]
pub struct Reader {
    #[cfg(windows)]
    adapter: Option<graphics::Adapter>,
    #[cfg(windows)]
    page_file: windows_pc::PageFileRoom,
}

impl Reader {
    /// A reader for a game that draws on `card`; without one there are no graphics figures.
    #[must_use]
    pub fn new(card: Option<Card>) -> Self {
        #[cfg(windows)]
        {
            Self {
                adapter: card.and_then(graphics::Adapter::find),
                page_file: windows_pc::PageFileRoom::default(),
            }
        }
        #[cfg(not(windows))]
        {
            let _ = card;
            Self {}
        }
    }

    /// The figures now; `None` when the system does not give the process's own.
    #[must_use]
    pub fn look(&mut self) -> Option<Look> {
        #[cfg(windows)]
        {
            let process = crate::w21_mb::process_memory()?;
            Some(Look {
                committed: process.private,
                resident: process.working_set,
                graphics: self.adapter.as_ref().and_then(graphics::Adapter::usage),
                pc: windows_pc::pc(&mut self.page_file),
            })
        }
        #[cfg(target_os = "linux")]
        {
            let process = proc_file::process(&std::fs::read_to_string("/proc/self/status").ok()?)?;
            let pc = std::fs::read_to_string("/proc/meminfo")
                .ok()
                .and_then(|text| proc_file::pc(&text));
            Some(Look { pc, ..process })
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            None
        }
    }
}

/// `/proc`'s figures.
#[cfg(any(target_os = "linux", test))]
mod proc_file {
    use super::{Look, Pc};

    /// The bytes of the line `key:   1234 kB`.
    fn bytes(text: &str, key: &str) -> Option<u64> {
        text.lines().find_map(|line| {
            let rest = line.strip_prefix(key)?.strip_prefix(':')?;
            let kilobytes = rest.split_whitespace().next()?.parse::<u64>().ok()?;
            Some(kilobytes * 1024)
        })
    }

    /// `/proc/self/status`: the process's own pages in RAM and in swap.
    pub(super) fn process(status: &str) -> Option<Look> {
        let resident = bytes(status, "RssAnon")?;
        Some(Look {
            committed: resident + bytes(status, "VmSwap").unwrap_or(0),
            resident,
            graphics: None,
            pc: None,
        })
    }

    /// `/proc/meminfo`.
    pub(super) fn pc(meminfo: &str) -> Option<Pc> {
        let ram = bytes(meminfo, "MemTotal")?;
        let ram_free = bytes(meminfo, "MemAvailable")?;
        Some(Pc {
            ram,
            ram_free,
            committed: 0,
            commit_limit: 0,
            can_commit: ram_free + bytes(meminfo, "SwapFree").unwrap_or(0),
        })
    }
}

/// The PC's side on Windows.
#[cfg(windows)]
mod windows_pc {
    use super::{page_file_growth, parse_page_files, Pc, MIB};
    use std::ffi::c_void;
    use std::time::{Duration, Instant};

    /// `PERFORMANCE_INFORMATION`: all sizes in pages.
    #[repr(C)]
    #[derive(Default)]
    struct Performance {
        cb: u32,
        commit_total: usize,
        commit_limit: usize,
        commit_peak: usize,
        physical_total: usize,
        physical_available: usize,
        system_cache: usize,
        kernel_total: usize,
        kernel_paged: usize,
        kernel_nonpaged: usize,
        page_size: usize,
        handles: u32,
        processes: u32,
        threads: u32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn K32GetPerformanceInfo(info: *mut Performance, cb: u32) -> i32;
        fn GetDiskFreeSpaceExW(
            directory: *const u16,
            free_for_caller: *mut u64,
            total: *mut u64,
            free: *mut u64,
        ) -> i32;
    }

    #[link(name = "advapi32")]
    extern "system" {
        fn RegGetValueW(
            key: isize,
            sub_key: *const u16,
            value: *const u16,
            flags: u32,
            kind: *mut u32,
            data: *mut c_void,
            size: *mut u32,
        ) -> i32;
    }

    const HKEY_LOCAL_MACHINE: isize = 0x8000_0002_u32 as i32 as isize;
    const RRF_RT_REG_MULTI_SZ: u32 = 0x20;
    const MEMORY_MANAGEMENT: &str =
        r"SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management";

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// The strings of a `REG_MULTI_SZ` value of the system's memory settings.
    fn memory_setting(name: &str) -> Option<Vec<String>> {
        let (key, value) = (wide(MEMORY_MANAGEMENT), wide(name));
        let mut data = [0_u16; 1024];
        let mut size = std::mem::size_of_val(&data) as u32;
        // SAFETY: both names are NUL-terminated, `data` is writable for the `size` bytes named,
        // and the kind is not asked for.
        let status = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_MULTI_SZ,
                std::ptr::null_mut(),
                data.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if status != 0 {
            return None;
        }
        let used = (size as usize / 2).min(data.len());
        Some(
            data[..used]
                .split(|unit| *unit == 0)
                .filter(|part| !part.is_empty())
                .map(String::from_utf16_lossy)
                .collect(),
        )
    }

    /// The whole and the free size of a drive, in bytes.
    fn disk(drive: char) -> Option<(u64, u64)> {
        let root = wide(&format!("{drive}:\\"));
        let (mut for_caller, mut total, mut free) = (0_u64, 0_u64, 0_u64);
        // SAFETY: a NUL-terminated path and three out-parameters.
        let ok =
            unsafe { GetDiskFreeSpaceExW(root.as_ptr(), &mut for_caller, &mut total, &mut free) };
        (ok != 0).then_some((total, free))
    }

    /// How far the page file can still grow, asked again every half minute.
    #[derive(Debug, Default)]
    pub(super) struct PageFileRoom {
        asked: Option<Instant>,
        /// The growth found then, on top of the page file's size at that time; `None` when the
        /// setting cannot be read.
        growth: Option<u64>,
        /// The page file's size then.
        size: u64,
    }

    impl PageFileRoom {
        const FRESH: Duration = Duration::from_secs(30);

        /// The growth still possible for a page file of `size` bytes on a PC with `ram`.
        fn growth(&mut self, ram: u64, size: u64) -> Option<u64> {
            if self.asked.is_none_or(|at| at.elapsed() >= Self::FRESH) {
                self.asked = Some(Instant::now());
                self.size = size;
                self.growth = memory_setting("PagingFiles").map(|setting| {
                    let files = parse_page_files(setting.iter().map(String::as_str));
                    // A file that Windows places itself is where the present one is.
                    let present = memory_setting("ExistingPageFiles")
                        .and_then(|files| {
                            files
                                .first()?
                                .trim_start_matches(r"\??\")
                                .chars()
                                .next()
                                .filter(char::is_ascii_alphabetic)
                        })
                        .unwrap_or('C');
                    page_file_growth(&files, ram, size, |drive| disk(drive.unwrap_or(present)))
                });
            }
            // What it has grown since then is no longer room.
            self.growth
                .map(|growth| growth.saturating_sub(size.saturating_sub(self.size)))
        }
    }

    /// The PC's memory now.
    pub(super) fn pc(page_file: &mut PageFileRoom) -> Option<Pc> {
        let mut info = Performance {
            cb: std::mem::size_of::<Performance>() as u32,
            ..Performance::default()
        };
        // SAFETY: an out-parameter whose `cb` names its size.
        if unsafe { K32GetPerformanceInfo(&mut info, info.cb) } == 0 || info.page_size == 0 {
            return None;
        }
        let bytes = |pages: usize| (pages as u64).saturating_mul(info.page_size as u64);
        let ram = bytes(info.physical_total);
        let commit_limit = bytes(info.commit_limit);
        let committed = bytes(info.commit_total);
        // The page file's size in whole megabytes, so that rounding never looks like growth.
        let size = commit_limit.saturating_sub(ram) / MIB * MIB;
        let growth = page_file.growth(ram, size);
        Some(Pc {
            ram,
            ram_free: bytes(info.physical_available),
            committed,
            commit_limit,
            can_commit: match growth {
                Some(growth) => (commit_limit + growth).saturating_sub(committed),
                // Without the setting nothing says that there is a wall: no alarm from here.
                None => u64::MAX,
            },
        })
    }
}

/// The graphics card's side on Windows, from DXGI. It counts what the process uses on every API,
/// Vulkan included.
#[cfg(windows)]
mod graphics {
    use super::{Card, Graphics};
    use std::ffi::c_void;
    use windows::core::{Interface as _, GUID, HRESULT};
    use windows::Win32::Graphics::Dxgi::{
        IDXGIAdapter3, IDXGIFactory1, DXGI_MEMORY_SEGMENT_GROUP, DXGI_MEMORY_SEGMENT_GROUP_LOCAL,
        DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO,
    };

    const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x800;

    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryExW(name: *const u16, file: isize, flags: u32) -> isize;
        fn GetProcAddress(module: isize, name: *const u8) -> *const c_void;
    }

    type CreateFactory = unsafe extern "system" fn(*const GUID, *mut *mut c_void) -> HRESULT;

    /// The adapter the game draws on.
    pub(super) struct Adapter {
        /// Every adapter of the card's kind (a PC can have two alike); the game's is the one it
        /// uses the most memory on.
        alike: Vec<(IDXGIAdapter3, u64)>,
        own_memory: bool,
    }

    impl std::fmt::Debug for Adapter {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("Adapter")
                .field("alike", &self.alike.len())
                .field("own_memory", &self.own_memory)
                .finish()
        }
    }

    impl Adapter {
        pub(super) fn find(card: Card) -> Option<Self> {
            let factory = factory()?;
            let mut alike = Vec::new();
            for index in 0..64 {
                // SAFETY: plain calls on interfaces that this function owns; the list ends with an
                // error.
                let Ok(adapter) = (unsafe { factory.EnumAdapters1(index) }) else {
                    break;
                };
                // SAFETY: as above.
                let Ok(description) = (unsafe { adapter.GetDesc1() }) else {
                    continue;
                };
                if (description.VendorId, description.DeviceId) != (card.vendor, card.device) {
                    continue;
                }
                if let Ok(adapter) = adapter.cast::<IDXGIAdapter3>() {
                    alike.push((adapter, description.DedicatedVideoMemory as u64));
                }
            }
            (!alike.is_empty()).then_some(Self {
                alike,
                own_memory: card.own_memory,
            })
        }

        /// The process's graphics memory now.
        pub(super) fn usage(&self) -> Option<Graphics> {
            self.alike
                .iter()
                .filter_map(|(adapter, dedicated)| {
                    let local = query(adapter, DXGI_MEMORY_SEGMENT_GROUP_LOCAL)?;
                    let shared = query(adapter, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL)?;
                    Some(Graphics {
                        used: local.CurrentUsage,
                        budget: local.Budget,
                        shared: shared.CurrentUsage,
                        card: if self.own_memory { *dedicated } else { 0 },
                    })
                })
                .max_by_key(|graphics| graphics.used)
        }
    }

    fn query(
        adapter: &IDXGIAdapter3,
        group: DXGI_MEMORY_SEGMENT_GROUP,
    ) -> Option<DXGI_QUERY_VIDEO_MEMORY_INFO> {
        let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        // SAFETY: the interface is alive and `info` is an out-parameter of the right type.
        unsafe { adapter.QueryVideoMemoryInfo(0, group, &mut info) }.ok()?;
        Some(info)
    }

    /// A DXGI factory from the system's own `dxgi.dll`, whatever lies beside the game. The library
    /// stays loaded, as the graphics API's own use of it does.
    fn factory() -> Option<IDXGIFactory1> {
        let name: Vec<u16> = "dxgi.dll\0".encode_utf16().collect();
        // SAFETY: a NUL-terminated name, looked for in the system folder only; the function has
        // the documented signature, and on success it writes one owned interface of the type its
        // id names.
        unsafe {
            let library = LoadLibraryExW(name.as_ptr(), 0, LOAD_LIBRARY_SEARCH_SYSTEM32);
            if library == 0 {
                return None;
            }
            let create = GetProcAddress(library, c"CreateDXGIFactory1".as_ptr().cast());
            if create.is_null() {
                return None;
            }
            let create = std::mem::transmute::<*const c_void, CreateFactory>(create);
            let mut raw = std::ptr::null_mut();
            create(&IDXGIFactory1::IID, &mut raw).ok().ok()?;
            (!raw.is_null()).then(|| IDXGIFactory1::from_raw(raw))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;

    /// The card's own memory does not count, the shared kind does, and what is in RAM always does.
    #[test]
    fn the_cards_own_memory_does_not_count_as_used() {
        let mut look = Look {
            committed: 8_400 * MIB,
            resident: 1_800 * MIB,
            graphics: Some(Graphics {
                used: 6_570 * MIB,
                budget: 22 * GIB,
                shared: 548 * MIB,
                card: 24 * GIB,
            }),
            pc: None,
        };
        assert_eq!(look.used(), 1_830 * MIB);
        // A chip that shares the PC's memory: all of it counts.
        look.graphics = Some(Graphics {
            card: 0,
            ..look.graphics.unwrap()
        });
        assert_eq!(look.used(), 8_400 * MIB);
        // More in use than the card has: the rest lives in the PC's memory.
        look.graphics = Some(Graphics {
            card: 4 * GIB,
            ..look.graphics.unwrap()
        });
        assert_eq!(look.used(), 8_400 * MIB - 4 * GIB);
        // A driver whose memory is not in the commit: the RAM in use is the least that counts.
        look.committed = 2_000 * MIB;
        assert_eq!(look.used(), 1_800 * MIB);
    }

    /// The three kinds of page file setting, and none.
    #[test]
    fn page_file_settings_are_told_apart() {
        assert_eq!(
            parse_page_files([r"?:\pagefile.sys"]),
            [PageFile::Managed(None)]
        );
        assert_eq!(
            parse_page_files([r"C:\pagefile.sys 0 0", r"d:\pagefile.sys 4096 8192"]),
            [
                PageFile::Managed(Some('C')),
                PageFile::UpTo('D', 8192 * MIB)
            ]
        );
        assert_eq!(
            parse_page_files([r"c:\pagefile.sys"]),
            [PageFile::Managed(Some('C'))]
        );
        assert!(parse_page_files([""]).is_empty());
        assert!(parse_page_files([]).is_empty());
    }

    /// A page file that Windows manages grows up to three times the RAM, an eighth of the disk
    /// and the disk's free space; one of a fixed size to its size; without one there is a wall.
    #[test]
    fn the_page_file_grows_as_far_as_its_setting_and_disk_let_it() {
        let large = |_| Some((2000 * GIB, 600 * GIB));
        let managed = [PageFile::Managed(None)];
        assert_eq!(
            page_file_growth(&managed, 32 * GIB, 4 * GIB, large),
            92 * GIB
        );
        // An eighth of a 240 GB disk is 30 GB.
        let small = |_| Some((240 * GIB, 100 * GIB));
        assert_eq!(
            page_file_growth(&managed, 16 * GIB, 2 * GIB, small),
            28 * GIB
        );
        // A nearly full disk: its last gigabyte stays free.
        let full = |_| Some((240 * GIB, 5 * GIB));
        assert_eq!(page_file_growth(&managed, 16 * GIB, 2 * GIB, full), 4 * GIB);
        let fixed = [PageFile::UpTo('D', 8 * GIB)];
        assert_eq!(page_file_growth(&fixed, 16 * GIB, 6 * GIB, large), 2 * GIB);
        assert_eq!(page_file_growth(&fixed, 16 * GIB, 8 * GIB, large), 0);
        assert_eq!(page_file_growth(&[], 16 * GIB, 0, large), 0);
        // A drive that is gone cannot hold anything.
        assert_eq!(page_file_growth(&managed, 16 * GIB, 0, |_| None), 0);
    }

    #[test]
    fn proc_files_read_as_bytes() {
        let status =
            "Name:\tmc-client\nVmRSS:\t  900000 kB\nRssAnon:\t  700000 kB\nVmSwap:\t  20 kB\n";
        let process = proc_file::process(status).expect("the process");
        assert_eq!(process.resident, 700_000 * 1024);
        assert_eq!(process.committed, 700_020 * 1024);
        assert_eq!(process.used(), 700_020 * 1024);
        let meminfo = "MemTotal:       16000000 kB\nMemFree:  100 kB\nMemAvailable:    9000000 kB\nSwapFree:  1000 kB\n";
        let pc = proc_file::pc(meminfo).expect("the PC");
        assert_eq!(pc.ram, 16_000_000 * 1024);
        assert_eq!(pc.can_commit, 9_001_000 * 1024);
        assert!(proc_file::process("nothing").is_none());
    }

    /// The reader on this PC: figures that fit together, and the same from another thread.
    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn the_system_answers() {
        let held = std::hint::black_box(vec![1_u8; 16 * MIB as usize]);
        let look = std::thread::spawn(|| Reader::new(None).look())
            .join()
            .expect("the thread")
            .expect("the figures");
        let least = held.len() as u64;
        assert!(look.committed > least && look.resident > least, "{look:?}");
        assert!(look.graphics.is_none());
        let pc = look.pc.expect("the PC");
        assert!(pc.ram > GIB, "{pc:?}");
        assert!(pc.ram_free > 0 && pc.ram_free <= pc.ram, "{pc:?}");
        assert!(pc.can_commit > 0, "{pc:?}");
    }

    /// One look, made every two seconds on a thread of its own.
    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    #[ignore = "microbenchmark: run with --include-ignored --nocapture"]
    fn what_a_look_costs() {
        const LOOKS: u32 = 2_000;
        let mut reader = Reader::new(None);
        reader.look().expect("the figures");
        let start = std::time::Instant::now();
        for _ in 0..LOOKS {
            std::hint::black_box(reader.look());
        }
        println!("{:?} a look", start.elapsed() / LOOKS);
    }
}
