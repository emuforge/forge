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
