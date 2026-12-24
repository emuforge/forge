//! Small functions, written and run.

use super::CodeMemory;

/// Whether this host has a region.
#[cfg(any(
    all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "windows", any(target_arch = "x86_64", target_arch = "aarch64"))
))]
mod supported {
    use super::CodeMemory;

    /// A function that gives two numbers' sum, and one that gives `value`, for this host.
    #[cfg(target_arch = "x86_64")]
    mod code {
        /// `lea eax, [rdi + rsi]; ret` (System V) or `lea eax, [rcx + rdx]; ret` (Win64).
        pub fn adds() -> Vec<u8> {
            #[cfg(windows)]
            {
                vec![0x8D, 0x04, 0x11, 0xC3]
            }
            #[cfg(not(windows))]
            {
                vec![0x8D, 0x04, 0x37, 0xC3]
            }
        }

        /// `mov eax, value; ret`.
        pub fn gives(value: u16) -> Vec<u8> {
            let [low, high] = value.to_le_bytes();
            vec![0xB8, low, high, 0, 0, 0xC3]
        }
    }

    #[cfg(target_arch = "aarch64")]
    mod code {
        const RET: u32 = 0xD65F_03C0;

        /// `add w0, w0, w1; ret`.
        pub fn adds() -> Vec<u32> {
            vec![0x0B01_0000, RET]
        }

        /// `movz w0, #value; ret`.
        pub fn gives(value: u16) -> Vec<u32> {
            vec![0x5280_0000 | u32::from(value) << 5, RET]
        }
    }

    #[cfg(target_arch = "x86_64")]
    fn push(memory: &mut CodeMemory, code: &[u8]) -> Option<*const u8> {
        memory.push(code)
    }

    #[cfg(target_arch = "aarch64")]
    fn push(memory: &mut CodeMemory, code: &[u32]) -> Option<*const u8> {
        memory.push_words(code)
    }

    /// Runs a function that `code::adds` wrote at `at`.
    fn add(at: *const u8, a: u32, b: u32) -> u32 {
        // SAFETY: `at` is the start of `code::adds`'s function, written for this host and still in
        // its memory, which takes two numbers and gives one by the C convention.
        let function =
            unsafe { std::mem::transmute::<*const u8, extern "C" fn(u32, u32) -> u32>(at) };
        function(a, b)
    }

    /// Runs a function that `code::gives` wrote at `at`.
    fn call(at: *const u8) -> u32 {
        // SAFETY: as in `add`, for a function that takes nothing.
        let function = unsafe { std::mem::transmute::<*const u8, extern "C" fn() -> u32>(at) };
        function()
    }

    #[test]
    fn a_function_that_was_written_runs() {
        let mut memory = CodeMemory::new(4096).unwrap();
        let at = push(&mut memory, &code::adds()).unwrap();
        assert_eq!(add(at, 2, 3), 5);
        assert_eq!(add(at, u32::MAX, 2), 1);
    }

    #[test]
    fn code_written_again_in_the_same_place_runs_as_it_is_now() {
        let mut memory = CodeMemory::new(4096).unwrap();
        let first = push(&mut memory, &code::gives(1)).unwrap();
        assert_eq!(call(first), 1);
        for value in [2, 0x1234, 0xFFFF, 7] {
            memory.reset();
            let at = push(&mut memory, &code::gives(value)).unwrap();
            assert_eq!(at, first);
            assert_eq!(call(at), u32::from(value));
        }
    }

    #[cfg(target_arch = "x86_64")]
    fn patch(memory: &mut CodeMemory, at: *const u8, code: &[u8]) -> bool {
        // SAFETY: nothing runs the code meanwhile, and it is a whole function for this host.
        unsafe { memory.patch(at, code) }
    }

    #[cfg(target_arch = "aarch64")]
    fn patch(memory: &mut CodeMemory, at: *const u8, code: &[u32]) -> bool {
        // SAFETY: as above.
        unsafe { memory.patch_words(at, code) }
    }

    #[test]
    fn code_patched_in_place_runs_as_it_is_now_and_nothing_outside_is_written() {
        let mut memory = CodeMemory::new(4096).unwrap();
        let first = push(&mut memory, &code::gives(1)).unwrap();
        let second = push(&mut memory, &code::gives(2)).unwrap();
        assert_eq!((call(first), call(second)), (1, 2));
        for value in [3, 0xBEEF, 4] {
            assert!(patch(&mut memory, first, &code::gives(value)));
            assert_eq!((call(first), call(second)), (u32::from(value), 2));
        }
        // Past what is used, or before the region: refused.
        let next = memory.next();
        assert!(!patch(&mut memory, next, &code::gives(5)));
        assert!(!patch(&mut memory, second.wrapping_add(1), &code::gives(5)));
        assert!(!patch(&mut memory, first.wrapping_sub(1), &code::gives(5)));
        assert_eq!((call(first), call(second)), (4, 2));
    }

    #[test]
    fn many_functions_one_after_another_each_run() {
        let mut memory = CodeMemory::new(1 << 16).unwrap();
        let mut made = Vec::new();
        for value in 0..2000 {
            memory.align(16);
            let next = memory.next();
            let at = push(&mut memory, &code::gives(value)).unwrap();
            assert_eq!((at, at as usize % 16), (next, 0));
            made.push((at, value));
        }
        for (at, value) in made {
            assert_eq!(call(at), u32::from(value));
        }
    }

    #[test]
    fn what_does_not_fit_is_refused_and_a_reset_makes_room() {
        let mut memory = CodeMemory::new(1).unwrap();
        let size = memory.capacity();
        assert!(size >= 4096 && size.is_power_of_two(), "{size}");
        let start = memory.next();
        assert_eq!(memory.push(&[0; 3]), Some(start));
        memory.align(16);
        assert_eq!((memory.used(), memory.next()), (16, start.wrapping_add(16)));
        assert_eq!(memory.push(&vec![0; size - 16]), Some(start.wrapping_add(16)));
        assert_eq!(memory.push(&[0]), None);
        memory.align(64);
        assert_eq!(memory.used(), size);
        memory.reset();
        assert_eq!(memory.push(&vec![0; size]), Some(start));
    }

    /// The two views, as the system lists them: the one that runs cannot be written, and the one
    /// that is written cannot run.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn no_page_can_be_written_and_run() {
        let mut memory = CodeMemory::new(4096).unwrap();
        let run = push(&mut memory, &code::gives(1)).unwrap() as usize;
        let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
        let mut ours = Vec::new();
        for line in maps.lines().filter(|line| line.contains("forge-jit-memory")) {
            let (range, rest) = line.split_once(' ').unwrap();
            let (start, end) = range.split_once('-').unwrap();
            let start = usize::from_str_radix(start, 16).unwrap();
            let end = usize::from_str_radix(end, 16).unwrap();
            let rights = &rest[..4];
            assert_ne!(&rights[..3], "rwx", "{line}");
            if (start..end).contains(&run) {
                assert_eq!(rights, "r-xs", "{line}");
            }
            ours.push(rights.to_owned());
        }
        assert!(ours.iter().any(|rights| rights == "r-xs"), "{ours:?}");
        assert!(ours.iter().any(|rights| rights == "rw-s"), "{ours:?}");
    }

    #[cfg(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(
            any(target_os = "linux", target_os = "android"),
            any(target_arch = "x86_64", target_arch = "aarch64")
        )
    ))]
    mod fastmem_tests {
        use crate::{AliasProt, ArenaAlias, FastmemArena};

        #[test]
        fn fastmem_aliases_share_backing_and_canonical_stays_writable_when_alias_is_read_only() {
            const RAM: usize = 64 * 1024;
            const SPR: usize = 16 * 1024;
            let aliases = [
                ArenaAlias { guest_offset: 0x0000_0000, region_index: 0 },
                ArenaAlias { guest_offset: 0x2000_0000, region_index: 0 },
                ArenaAlias { guest_offset: 0x8000_0000, region_index: 0 },
                ArenaAlias { guest_offset: 0x7000_0000, region_index: 1 },
            ];
            let mut arena = FastmemArena::new(&[RAM, SPR], &aliases).unwrap();
            arena.region_mut(0)[0x100..0x104].copy_from_slice(&0xDEAD_BEEFu32.to_le_bytes());
            arena.region_mut(1)[0x40..0x44].copy_from_slice(&0xCAFE_BABEu32.to_le_bytes());

            // Protect RAM alias page 0 read-only; canonical backing must stay writable.
            arena.protect_region_aliases(0, 0, 4096, AliasProt::ReadOnly).unwrap();
            arena.region_mut(0)[0x104..0x108].copy_from_slice(&0x1234_5678u32.to_le_bytes());

            let base = arena.arena_base();
            // SAFETY: reads lie inside the mapped RAM and scratchpad alias windows.
            unsafe {
                for off in [0x0000_0000usize, 0x2000_0000, 0x8000_0000] {
                    let v0 = base.add(off + 0x100).cast::<u32>().read();
                    let v1 = base.add(off + 0x104).cast::<u32>().read();
                    assert_eq!((v0, v1), (0xDEAD_BEEF, 0x1234_5678));
                }
                let spr = base.add(0x7000_0040).cast::<u32>().read();
                assert_eq!(spr, 0xCAFE_BABE);
            }
        }

        #[cfg(target_arch = "aarch64")]
        #[test]
        fn fastmem_guard_redirects_mmio_and_smc_faults_inside_jit_code() {
            use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

            use crate::{CodeMemory, FastmemGuard, FaultInfo};

            struct FaultState {
                fault_pc: AtomicUsize,
                redirect_pc: AtomicUsize,
                last_guest: AtomicU32,
            }

            unsafe fn on_fault(ctx: *mut (), info: FaultInfo) -> Option<usize> {
                // SAFETY: `ctx` points to a live `FaultState` for the guard's duration.
                let st = unsafe { &*(ctx.cast::<FaultState>()) };
                if info.pc == st.fault_pc.load(Ordering::Relaxed) {
                    st.last_guest.store(info.guest_addr, Ordering::Relaxed);
                    return Some(st.redirect_pc.load(Ordering::Relaxed));
                }
                None
            }

            let aliases = [ArenaAlias { guest_offset: 0x0000_0000, region_index: 0 }];
            let mut arena = FastmemArena::new(&[64 * 1024], &aliases).unwrap();
            arena.region_mut(0)[0x100..0x104].copy_from_slice(&0x1122_3344u32.to_le_bytes());
            arena.protect_region_aliases(0, 0, 4096, AliasProt::ReadOnly).unwrap();

            // AArch64 function: `fn(arena_base: *mut u8, guest_off: u32, do_store: u32) -> u32`
            // 0: cbz w2, +2 (to load)
            // 1: str w2, [x0, w1, uxtw]   <- store fault site (SMC)
            // 2: b +3 (to ok return)
            // 3: ldr w0, [x0, w1, uxtw]   <- load fault site (MMIO)
            // 4: ret
            // 5: movz w0, #0x7777; ret    <- ok store return
            // 7: movz w0, #0x9999; ret    <- fault redirect stub
            let code: [u32; 9] = [
                0x3400_0062, // cbz w2, +12 (word 3)
                0xB821_4802, // str w2, [x0, w1, uxtw]
                0x1400_0003, // b +12 (word 5)
                0xB861_4800, // ldr w0, [x0, w1, uxtw]
                0xD65F_03C0, // ret
                0x528E_EEE0, // movz w0, #0x7777
                0xD65F_03C0, // ret
                0x5293_3320, // movz w0, #0x9999
                0xD65F_03C0, // ret
            ];
            let mut mem = CodeMemory::new(4096).unwrap();
            let entry = mem.push_words(&code).unwrap();
            let func: extern "C" fn(*mut u8, u32, u32) -> u32 =
                // SAFETY: `entry` is a valid AArch64 function matching this signature.
                unsafe { std::mem::transmute(entry) };

            let state = FaultState {
                fault_pc: AtomicUsize::new(entry as usize + 3 * 4),
                redirect_pc: AtomicUsize::new(entry as usize + 7 * 4),
                last_guest: AtomicU32::new(0),
            };
            // SAFETY: `on_fault` is async-signal-safe, `state` outlives `_guard`, and `redirect_pc`
            // is a valid return stub in the same frame.
            let _guard = unsafe {
                FastmemGuard::enter(
                    arena.arena_base(),
                    on_fault,
                    (&raw const state).cast_mut().cast(),
                )
                .unwrap()
            };

            // Fast RAM load succeeds without faulting.
            assert_eq!(func(arena.arena_base(), 0x100, 0), 0x1122_3344);
            // Unmapped MMIO load traps and redirects to 0x9999.
            assert_eq!(func(arena.arena_base(), 0x1000_0000, 0), 0x9999);
            assert_eq!(state.last_guest.load(Ordering::Relaxed), 0x1000_0000);

            // ReadOnly SMC store traps and redirects to 0x9999.
            state.fault_pc.store(entry as usize + 4, Ordering::Relaxed);
            assert_eq!(func(arena.arena_base(), 0x100, 0x55), 0x9999);
            assert_eq!(state.last_guest.load(Ordering::Relaxed), 0x100);
            // Unprotecting lets the store succeed natively.
            arena.protect_region_aliases(0, 0, 4096, AliasProt::ReadWrite).unwrap();
            assert_eq!(func(arena.arena_base(), 0x100, 0x55), 0x7777);
            assert_eq!(u32::from_le_bytes(arena.region(0)[0x100..0x104].try_into().unwrap()), 0x55);
        }
    }
}

#[cfg(not(any(
    all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "windows", any(target_arch = "x86_64", target_arch = "aarch64"))
)))]
#[test]
fn a_host_without_a_region_says_so() {
    let refused = CodeMemory::new(4096).err().unwrap();
    assert_eq!(refused.kind(), std::io::ErrorKind::Unsupported);
}
