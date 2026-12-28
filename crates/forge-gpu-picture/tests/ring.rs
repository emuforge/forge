//! A ring on this machine's GPU: what is copied into a picture is what the system reads from it.
#![cfg(any(target_os = "android", target_os = "macos"))]
#![expect(clippy::undocumented_unsafe_blocks, reason = "each object lives until the test's end")]

use std::ffi::CStr;
#[cfg(target_os = "macos")]
use std::ffi::c_void;

use ash::vk;
#[cfg(target_os = "macos")]
use forge_gpu_picture::Frame;
use forge_gpu_picture::{Ring, extensions};

/// The first pixel of a row, as the system reads it.
#[cfg(target_os = "macos")]
fn pixel(frame: &Frame, row: u32) -> [u8; 4] {
    #[link(name = "IOSurface", kind = "framework")]
    unsafe extern "C" {
        fn IOSurfaceLock(surface: *mut c_void, options: u32, seed: *mut u32) -> i32;
        fn IOSurfaceUnlock(surface: *mut c_void, options: u32, seed: *mut u32) -> i32;
        fn IOSurfaceGetBaseAddress(surface: *mut c_void) -> *mut u8;
    }
    unsafe {
        assert_eq!(IOSurfaceLock(frame.handle, 1, std::ptr::null_mut()), 0);
        let base = IOSurfaceGetBaseAddress(frame.handle);
        let pixel = base.add((row * frame.stride) as usize).cast::<[u8; 4]>().read();
        IOSurfaceUnlock(frame.handle, 1, std::ptr::null_mut());
        pixel
    }
}

/// Whether a sync file's work is over.
#[cfg(target_os = "android")]
fn is_over(fence: &std::os::fd::OwnedFd) -> bool {
    use std::os::fd::AsRawFd;
    #[repr(C)]
    struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }
    unsafe extern "C" {
        fn poll(fds: *mut PollFd, count: std::ffi::c_ulong, timeout: i32) -> i32;
    }
    let mut fd = PollFd { fd: fence.as_raw_fd(), events: 1, revents: 0 };
    unsafe { poll(&raw mut fd, 1, 0) == 1 }
}

#[test]
fn the_system_reads_what_was_copied() {
    const SIZE: (u32, u32) = (640, 448);
    #[cfg(target_os = "macos")]
    let entry = unsafe {
        ash::Entry::load().or_else(|_| ash::Entry::load_from("/opt/homebrew/lib/libMoltenVK.dylib"))
    };
    #[cfg(target_os = "android")]
    let entry = unsafe { ash::Entry::load() };
    let Ok(entry) = entry else {
        eprintln!("no Vulkan here: not run");
        return;
    };
    unsafe {
        let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_1);
        let portability = [vk::KHR_PORTABILITY_ENUMERATION_NAME.as_ptr()];
        let has_portability = entry
            .enumerate_instance_extension_properties(None)
            .expect("instance extensions")
            .iter()
            .any(|e| e.extension_name_as_c_str() == Ok(vk::KHR_PORTABILITY_ENUMERATION_NAME));
        let mut info = vk::InstanceCreateInfo::default().application_info(&app);
        if has_portability {
            info = info
                .flags(vk::InstanceCreateFlags::ENUMERATE_PORTABILITY_KHR)
                .enabled_extension_names(&portability);
        }
        let instance = entry.create_instance(&info, None).expect("an instance");
        let physical = instance.enumerate_physical_devices().expect("devices")[0];
        let known = instance.enumerate_device_extension_properties(physical).expect("extensions");
        let has = |name: &CStr| known.iter().any(|e| e.extension_name_as_c_str() == Ok(name));
        let names = extensions(has).expect("this GPU shares pictures");
        let names: Vec<_> = names.iter().map(|name| name.as_ptr()).collect();
        let queue = [vk::DeviceQueueCreateInfo::default().queue_priorities(&[1.0])];
        let info = vk::DeviceCreateInfo::default()
            .queue_create_infos(&queue)
            .enabled_extension_names(&names);
        let device = instance.create_device(physical, &info, None).expect("a device");
        let queue = device.get_device_queue(0, 0);

        // The pixels of picture `n`: its number, then the row.
        let bytes = u64::from(SIZE.0 * SIZE.1 * 4);
        // Behind them is what the GPU reads back.
        let info = vk::BufferCreateInfo::default()
            .size(bytes * 2)
            .usage(vk::BufferUsageFlags::TRANSFER_SRC | vk::BufferUsageFlags::TRANSFER_DST);
        let buffer = device.create_buffer(&info, None).expect("a buffer");
        let needs = device.get_buffer_memory_requirements(buffer);
        let kinds = instance.get_physical_device_memory_properties(physical);
        let mapped = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
        let kind = (0..kinds.memory_type_count)
            .find(|&k| {
                needs.memory_type_bits & (1 << k) != 0
                    && kinds.memory_types[k as usize].property_flags.contains(mapped)
            })
            .expect("memory");
        let info =
            vk::MemoryAllocateInfo::default().allocation_size(needs.size).memory_type_index(kind);
        let memory = device.allocate_memory(&info, None).expect("memory");
        device.bind_buffer_memory(buffer, memory, 0).expect("bound");
        let at = device
            .map_memory(memory, 0, bytes * 2, vk::MemoryMapFlags::empty())
            .expect("mapped")
            .cast::<[u8; 4]>();

        let info = vk::CommandPoolCreateInfo::default()
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
        let pool = device.create_command_pool(&info, None).expect("a pool");
        let info =
            vk::CommandBufferAllocateInfo::default().command_pool(pool).command_buffer_count(1);
        let cmd = device.allocate_command_buffers(&info).expect("a command buffer")[0];
        let done = device.create_fence(&vk::FenceCreateInfo::default(), None).expect("a fence");

        let mut ring = Ring::new(&instance, physical, &device).expect("a ring");
        let mut shown = Vec::new();
        for n in 0..10u8 {
            for row in 0..SIZE.1 {
                at.add((row * SIZE.0) as usize).write([n, row as u8, 7, 255]);
            }
            let target = ring.begin(SIZE).expect("pictures").expect("one is free");
            device
                .begin_command_buffer(cmd, &vk::CommandBufferBeginInfo::default())
                .expect("begun");
            ring.copy_buffer(cmd, &target, buffer, 0, SIZE.0);
            device.end_command_buffer(cmd).expect("ended");
            let (cmds, wait, signal) = (
                [cmd],
                target.wait.map(|s| [s]).unwrap_or_default(),
                target.signal.map(|s| [s]).unwrap_or_default(),
            );
            let mut submit = vk::SubmitInfo::default().command_buffers(&cmds);
            if target.wait.is_some() {
                submit = submit
                    .wait_semaphores(&wait)
                    .wait_dst_stage_mask(&[vk::PipelineStageFlags::TRANSFER]);
            }
            if target.signal.is_some() {
                submit = submit.signal_semaphores(&signal);
            }
            device.queue_submit(queue, &[submit], done).expect("submitted");
            #[cfg_attr(target_os = "macos", expect(unused_mut, reason = "Android takes fences"))]
            let mut frame = ring.finish(target).expect("a picture");
            device.wait_for_fences(&[done], true, u64::MAX).expect("done");
            device.reset_fences(&[done]).expect("reset");
            #[cfg(target_os = "android")]
            {
                assert!(frame.ready.as_ref().is_none_or(is_over));
                // The screen's fence, for the ring to wait for.
                frame.released = frame.ready.take();
            }

            let region = vk::BufferImageCopy::default()
                .buffer_offset(bytes)
                .image_subresource(vk::ImageSubresourceLayers {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: 1,
                })
                .image_extent(vk::Extent3D { width: SIZE.0, height: SIZE.1, depth: 1 });
            device
                .begin_command_buffer(cmd, &vk::CommandBufferBeginInfo::default())
                .expect("begun");
            let general = vk::ImageLayout::GENERAL;
            device.cmd_copy_image_to_buffer(cmd, target.image, general, buffer, &[region]);
            device.end_command_buffer(cmd).expect("ended");
            let submit = vk::SubmitInfo::default().command_buffers(&cmds);
            device.queue_submit(queue, &[submit], done).expect("submitted");
            device.wait_for_fences(&[done], true, u64::MAX).expect("done");
            device.reset_fences(&[done]).expect("reset");
            for row in [0, 1, 200, SIZE.1 - 1] {
                let read = at.add(((SIZE.1 + row) * SIZE.0) as usize).read();
                assert_eq!(read, [n, row as u8, 7, 255], "picture {n}, row {row}");
                #[cfg(target_os = "macos")]
                assert_eq!(pixel(&frame, row), read, "picture {n}, row {row}, for the system");
            }
            // Two stay shown, as on a screen.
            shown.push(frame);
            if shown.len() > 2 {
                shown.remove(0);
            }
        }
        // All four are held, so the next is skipped.
        for _ in 0..2 {
            let target = ring.begin(SIZE).expect("pictures").expect("one is free");
            assert!(shown.iter().all(|frame| frame.size == target.size));
        }
        assert!(ring.begin(SIZE).expect("pictures").is_none());
        // A picture that is shown outlives its ring.
        ring.destroy();
        #[cfg(target_os = "macos")]
        assert_eq!(pixel(&shown[0], 1), [8, 1, 7, 255]);
        drop(shown);

        device.destroy_fence(done, None);
        device.destroy_command_pool(pool, None);
        device.destroy_buffer(buffer, None);
        device.free_memory(memory, None);
        device.destroy_device(None);
        instance.destroy_instance(None);
    }
}
