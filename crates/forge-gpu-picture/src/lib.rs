//! **A Vulkan renderer's pictures, shown from where they are.** The system's compositor can read
//! an `AHardwareBuffer` on Android and an `IOSurface` on macOS, so a renderer copies its finished
//! picture into one of a [`Ring`] of them on the GPU, and the CPU never touches the pixels.
//!
//! For each picture: [`Ring::begin`] gives a [`Target`], [`Ring::copy_buffer`] or
//! [`Ring::copy_image`] records the copy, the submission waits for [`Target::wait`] and signals
//! [`Target::signal`], and [`Ring::finish`] gives the [`Frame`] to show. On macOS the submission has
//! to be done before the frame is shown; Android's compositor waits for [`Frame::ready`] itself.
//!
//! A frame gives its picture back to the ring when it is dropped, on any thread.
#![cfg(any(target_os = "android", target_os = "macos"))]

use std::ffi::{CStr, c_void};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use ash::vk;

#[cfg(target_os = "android")]
#[path = "android.rs"]
mod system;
#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod system;

/// For every ring of the program: a front end still knows the last console's pictures when the next
/// one starts.
static NEXT_ID: AtomicU32 = AtomicU32::new(1);

/// Pictures in a ring: one shown, one that waits, one that is made, and one to spare.
const PICTURES: usize = 4;

/// The fence of a picture: a sync file on Android, and nothing on macOS.
#[cfg(target_os = "android")]
pub type Fence = std::os::fd::OwnedFd;
/// The fence of a picture: a sync file on Android, and nothing on macOS.
#[cfg(target_os = "macos")]
pub type Fence = ();

/// What the renderer's device needs for a [`Ring`], or `None` when it does not have it.
pub fn extensions(has: impl Fn(&CStr) -> bool) -> Option<&'static [&'static CStr]> {
    system::EXTENSIONS.iter().all(|name| has(name)).then_some(system::EXTENSIONS)
}

type GivenBack = Arc<Mutex<Vec<(u32, Option<Fence>)>>>;

struct Picture {
    id: u32,
    image: vk::Image,
    memory: vk::DeviceMemory,
    drawn: bool,
    lent: bool,
    released: Option<Fence>,
    system: system::Picture,
}

/// Pictures that the system can show, used one after another.
pub struct Ring {
    device: ash::Device,
    memory: vk::PhysicalDeviceMemoryProperties,
    system: system::Exporter,
    pictures: Vec<Picture>,
    size: (u32, u32),
    given_back: GivenBack,
}

/// The picture to draw next.
#[derive(Clone, Copy, Debug)]
pub struct Target {
    /// The image, `R8G8B8A8_UNORM`.
    pub image: vk::Image,
    /// Its size.
    pub size: (u32, u32),
    /// What the submission waits for, at the transfer stage.
    pub wait: Option<vk::Semaphore>,
    /// What the submission signals.
    pub signal: Option<vk::Semaphore>,
    id: u32,
    drawn: bool,
}

/// A finished picture. Dropping it gives it back to its ring.
#[derive(Debug)]
pub struct Frame {
    /// Its number, which is not zero, and which no other picture of the program had.
    pub id: u32,
    /// Its size.
    pub size: (u32, u32),
    /// The `AHardwareBuffer*` or the `IOSurfaceRef`, which this holds a reference of.
    pub handle: *mut c_void,
    /// The `IOSurfaceID`, or 0 on Android.
    pub surface_id: u32,
    /// From one row to the next, in bytes, or 0 on Android.
    pub stride: u32,
    /// The fence to wait for before the picture is read.
    pub ready: Option<Fence>,
    /// The fence after which the picture is not read any more, for the ring.
    pub released: Option<Fence>,
    given_back: GivenBack,
}

// SAFETY: both kinds of handle are counted references to what the kernel shares, for any thread.
unsafe impl Send for Frame {}

impl Drop for Frame {
    fn drop(&mut self) {
        let fence = self.released.take();
        self.given_back.lock().unwrap_or_else(PoisonError::into_inner).push((self.id, fence));
        // SAFETY: `Ring::finish` acquired this reference.
        unsafe { system::release(self.handle) };
    }
}

impl Ring {
    /// A ring for a device, or `None` when the device cannot share such pictures.
    ///
    /// # Safety
    /// `device` was made from `physical` with [`extensions`], and lives until [`Self::destroy`].
    pub unsafe fn new(
        instance: &ash::Instance,
        physical: vk::PhysicalDevice,
        device: &ash::Device,
    ) -> Option<Self> {
        // SAFETY: the caller's promise.
        let system = unsafe { system::Exporter::new(instance, physical, device) }?;
        // SAFETY: as above.
        let memory = unsafe { instance.get_physical_device_memory_properties(physical) };
        Some(Self {
            device: device.clone(),
            memory,
            system,
            pictures: Vec::new(),
            size: (0, 0),
            given_back: GivenBack::default(),
        })
    }

    /// The picture to draw next, or `None` while all are shown or wait to be: this one is skipped.
    ///
    /// A new size waits until the device is idle. When other threads submit to its queues, hold
    /// their lock during this call, and during [`Self::destroy`].
    ///
    /// # Errors
    /// The device could not make the pictures.
    pub fn begin(&mut self, size: (u32, u32)) -> Result<Option<Target>, String> {
        let size = (size.0.max(1), size.1.max(1));
        let back =
            std::mem::take(&mut *self.given_back.lock().unwrap_or_else(PoisonError::into_inner));
        for (id, fence) in back {
            if let Some(picture) = self.pictures.iter_mut().find(|p| p.id == id) {
                picture.lent = false;
                picture.released = fence;
            }
        }
        if self.size != size {
            self.destroy();
            for _ in 0..PICTURES {
                match self.make(size) {
                    Ok(picture) => self.pictures.push(picture),
                    Err(why) => {
                        self.destroy();
                        return Err(why);
                    }
                }
            }
            self.size = size;
        }
        let Some(at) = self.pictures.iter().position(|p| !p.lent) else { return Ok(None) };
        // The one that was given back last is used last.
        let mut picture = self.pictures.remove(at);
        let wait = match picture.released.take() {
            // SAFETY: no submission waits for this picture's semaphore, as it was given back.
            Some(fence) => match unsafe { self.system.wait_for(&picture.system, fence) } {
                Ok(wait) => wait,
                Err(why) => {
                    self.pictures.push(picture);
                    return Err(why);
                }
            },
            None => None,
        };
        picture.lent = true;
        let target = Target {
            image: picture.image,
            size,
            wait,
            signal: picture.system.signal(),
            id: picture.id,
            drawn: picture.drawn,
        };
        self.pictures.push(picture);
        Ok(Some(target))
    }

    /// Records the copy of a picture from a buffer of RGBA8 pixels, `stride` pixels from one row to
    /// the next. The buffer's writes are made visible to transfers by the caller.
    ///
    /// # Safety
    /// `cmd` is being recorded, and `buffer` holds the picture from `offset` on.
    pub unsafe fn copy_buffer(
        &self,
        cmd: vk::CommandBuffer,
        target: &Target,
        buffer: vk::Buffer,
        offset: u64,
        stride: u32,
    ) {
        let region = vk::BufferImageCopy::default()
            .buffer_offset(offset)
            .buffer_row_length(stride)
            .image_subresource(LAYER)
            .image_extent(extent(target.size));
        // SAFETY: the caller's promise, and the image is the ring's own.
        unsafe {
            self.to_transfer(cmd, target);
            self.device.cmd_copy_buffer_to_image(
                cmd,
                buffer,
                target.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[region],
            );
            self.to_show(cmd, target);
        }
    }

    /// Records the copy of a picture from an image of a format that a blit reads, which is in
    /// `TRANSFER_SRC_OPTIMAL`. A part of another size is scaled.
    ///
    /// # Safety
    /// `cmd` is being recorded, and `image` has the part from `corner` on.
    pub unsafe fn copy_image(
        &self,
        cmd: vk::CommandBuffer,
        target: &Target,
        image: vk::Image,
        corner: (i32, i32),
        part: (u32, u32),
    ) {
        let end = |from: (i32, i32), size: (u32, u32)| {
            [
                vk::Offset3D { x: from.0, y: from.1, z: 0 },
                vk::Offset3D { x: from.0 + size.0 as i32, y: from.1 + size.1 as i32, z: 1 },
            ]
        };
        let region = vk::ImageBlit::default()
            .src_subresource(LAYER)
            .src_offsets(end(corner, part))
            .dst_subresource(LAYER)
            .dst_offsets(end((0, 0), target.size));
        let filter = if part == target.size { vk::Filter::NEAREST } else { vk::Filter::LINEAR };
        // SAFETY: the caller's promise, and the image is the ring's own.
        unsafe {
            self.to_transfer(cmd, target);
            self.device.cmd_blit_image(
                cmd,
                image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                target.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[region],
                filter,
            );
            self.to_show(cmd, target);
        }
    }

    /// The picture of a target whose copy was submitted.
    ///
    /// # Errors
    /// The device gave no fence. The caller waits for its submission, and shows this one's pixels.
    pub fn finish(&mut self, target: Target) -> Result<Frame, String> {
        let Some(picture) = self.pictures.iter_mut().find(|p| p.id == target.id) else {
            return Err("the picture is not of this ring".into());
        };
        picture.drawn = true;
        let ready = self.system.ready(&picture.system)?;
        let shown = picture.system.shown(target.size);
        // SAFETY: the ring holds the handle, and `Frame` releases this reference.
        unsafe { system::acquire(shown.handle) };
        Ok(Frame {
            id: target.id,
            size: target.size,
            handle: shown.handle,
            surface_id: shown.surface_id,
            stride: shown.stride,
            ready,
            released: None,
            given_back: Arc::clone(&self.given_back),
        })
    }

    /// Gives a target back that was not submitted.
    pub fn abandon(&mut self, target: Target) {
        if let Some(picture) = self.pictures.iter_mut().find(|p| p.id == target.id) {
            picture.lent = false;
        }
    }

    /// Frees the pictures, once the device is done with them. A frame that is still shown keeps its
    /// memory until it is dropped.
    pub fn destroy(&mut self) {
        if self.pictures.is_empty() {
            return;
        }
        // SAFETY: the device lives, by the promise at `new`, and nothing uses the pictures after.
        unsafe {
            let _ = self.device.device_wait_idle();
            for picture in self.pictures.drain(..) {
                picture.system.destroy(&self.device);
                self.device.destroy_image(picture.image, None);
                self.device.free_memory(picture.memory, None);
            }
        }
        self.size = (0, 0);
    }

    fn make(&mut self, size: (u32, u32)) -> Result<Picture, String> {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed).max(1);
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(vk::Format::R8G8B8A8_UNORM)
            .extent(extent(size))
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(
                vk::ImageUsageFlags::TRANSFER_DST
                    | vk::ImageUsageFlags::TRANSFER_SRC
                    | vk::ImageUsageFlags::SAMPLED,
            );
        let device = &self.device;
        // SAFETY: the device lives, and each step's leftovers are freed when a later one fails.
        unsafe {
            let image = system::create_image(device, info).map_err(|e| failed("an image", e))?;
            let drop_image = |why: String| {
                device.destroy_image(image, None);
                why
            };
            let needs = device.get_image_memory_requirements(image);
            let kind = (0..self.memory.memory_type_count)
                .filter(|kind| needs.memory_type_bits & (1 << kind) != 0)
                .max_by_key(|&kind| {
                    self.memory.memory_types[kind as usize]
                        .property_flags
                        .contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
                })
                .ok_or_else(|| drop_image("no memory takes a shared picture".into()))?;
            let memory = system::allocate(device, image, needs.size, kind)
                .map_err(|e| drop_image(failed("memory", e)))?;
            let drop_both = |why: String| {
                device.destroy_image(image, None);
                device.free_memory(memory, None);
                why
            };
            device
                .bind_image_memory(image, memory, 0)
                .map_err(|e| drop_both(failed("its memory", e)))?;
            let system = self.system.export(image, memory).map_err(drop_both)?;
            Ok(Picture { id, image, memory, drawn: false, lent: false, released: None, system })
        }
    }

    /// # Safety
    /// `cmd` is being recorded.
    unsafe fn to_transfer(&self, cmd: vk::CommandBuffer, target: &Target) {
        // The whole picture is written, so what was in it does not matter.
        let from = if target.drawn {
            vk::PipelineStageFlags::TRANSFER
        } else {
            vk::PipelineStageFlags::TOP_OF_PIPE
        };
        let barrier = barrier(target.image)
            .old_layout(vk::ImageLayout::UNDEFINED)
            .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
            .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE);
        // SAFETY: the caller's promise.
        unsafe { self.barrier(cmd, from, vk::PipelineStageFlags::TRANSFER, barrier) };
    }

    /// # Safety
    /// `cmd` is being recorded.
    unsafe fn to_show(&self, cmd: vk::CommandBuffer, target: &Target) {
        let barrier = barrier(target.image)
            .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
            .new_layout(vk::ImageLayout::GENERAL)
            .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .dst_access_mask(vk::AccessFlags::MEMORY_READ);
        let after = vk::PipelineStageFlags::ALL_COMMANDS;
        // SAFETY: the caller's promise.
        unsafe { self.barrier(cmd, vk::PipelineStageFlags::TRANSFER, after, barrier) };
    }

    /// # Safety
    /// `cmd` is being recorded.
    unsafe fn barrier(
        &self,
        cmd: vk::CommandBuffer,
        from: vk::PipelineStageFlags,
        to: vk::PipelineStageFlags,
        barrier: vk::ImageMemoryBarrier<'_>,
    ) {
        let none = vk::DependencyFlags::empty();
        // SAFETY: the caller's promise.
        unsafe { self.device.cmd_pipeline_barrier(cmd, from, to, none, &[], &[], &[barrier]) };
    }
}

const LAYER: vk::ImageSubresourceLayers = vk::ImageSubresourceLayers {
    aspect_mask: vk::ImageAspectFlags::COLOR,
    mip_level: 0,
    base_array_layer: 0,
    layer_count: 1,
};

fn extent((width, height): (u32, u32)) -> vk::Extent3D {
    vk::Extent3D { width, height, depth: 1 }
}

fn barrier(image: vk::Image) -> vk::ImageMemoryBarrier<'static> {
    vk::ImageMemoryBarrier::default()
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .image(image)
        .subresource_range(vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        })
}

fn failed(what: &str, why: vk::Result) -> String {
    format!("a picture that the system can show has no {what}: {why}")
}

/// What the system is given of a picture.
struct Shown {
    handle: *mut c_void,
    surface_id: u32,
    stride: u32,
}
