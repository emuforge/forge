//! macOS: each picture is an `IOSurface`, which MoltenVK makes for the image.

use std::ffi::{CStr, c_void};

use ash::prelude::VkResult;
use ash::{ext, vk};

use crate::{Fence, Shown};

pub(crate) const EXTENSIONS: &[&CStr] = &[ext::metal_objects::NAME];

#[link(name = "IOSurface", kind = "framework")]
unsafe extern "C" {
    fn IOSurfaceGetID(surface: *mut c_void) -> u32;
    fn IOSurfaceGetBytesPerRow(surface: *mut c_void) -> usize;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRetain(object: *const c_void) -> *const c_void;
    fn CFRelease(object: *const c_void);
}

/// # Safety
/// `surface` is a live `IOSurfaceRef`.
pub(crate) unsafe fn acquire(surface: *mut c_void) {
    // SAFETY: the caller's promise.
    unsafe { CFRetain(surface) };
}

/// # Safety
/// `surface` is a reference that the caller holds, and does not use again.
pub(crate) unsafe fn release(surface: *mut c_void) {
    // SAFETY: the caller's promise.
    unsafe { CFRelease(surface) };
}

pub(crate) struct Exporter {
    metal: ext::metal_objects::Device,
}

pub(crate) struct Picture {
    /// The image's own reference.
    surface: *mut c_void,
}

// SAFETY: an `IOSurfaceRef` is a counted reference for any thread.
unsafe impl Send for Picture {}

impl Picture {
    pub(crate) fn signal(&self) -> Option<vk::Semaphore> {
        None
    }

    pub(crate) fn shown(&self, size: (u32, u32)) -> Shown {
        // SAFETY: the image keeps its surface for as long as this picture is there.
        let (surface_id, stride) =
            unsafe { (IOSurfaceGetID(self.surface), IOSurfaceGetBytesPerRow(self.surface)) };
        Shown { handle: self.surface, surface_id, stride: (stride as u32).max(size.0 * 4) }
    }

    /// # Safety
    /// None: the surface goes with its image.
    pub(crate) unsafe fn destroy(self, _device: &ash::Device) {}
}

/// # Safety
/// The device lives.
pub(crate) unsafe fn create_image(
    device: &ash::Device,
    info: vk::ImageCreateInfo<'_>,
) -> VkResult<vk::Image> {
    // Without a surface of its own to import, MoltenVK makes one.
    let mut surface = vk::ImportMetalIOSurfaceInfoEXT::default();
    let mut export = vk::ExportMetalObjectCreateInfoEXT::default()
        .export_object_type(vk::ExportMetalObjectTypeFlagsEXT::METAL_IOSURFACE);
    // SAFETY: the caller's promise.
    unsafe { device.create_image(&info.push_next(&mut surface).push_next(&mut export), None) }
}

/// # Safety
/// The device lives, and `image` is of [`create_image`].
pub(crate) unsafe fn allocate(
    device: &ash::Device,
    _image: vk::Image,
    size: u64,
    kind: u32,
) -> VkResult<vk::DeviceMemory> {
    let info = vk::MemoryAllocateInfo::default().allocation_size(size).memory_type_index(kind);
    // SAFETY: the caller's promise.
    unsafe { device.allocate_memory(&info, None) }
}

impl Exporter {
    /// # Safety
    /// As [`crate::Ring::new`].
    pub(crate) unsafe fn new(
        instance: &ash::Instance,
        _physical: vk::PhysicalDevice,
        device: &ash::Device,
    ) -> Option<Self> {
        Some(Self { metal: ext::metal_objects::Device::new(instance, device) })
    }

    /// # Safety
    /// `memory` is bound to `image`, which is of [`create_image`].
    pub(crate) unsafe fn export(
        &self,
        image: vk::Image,
        _memory: vk::DeviceMemory,
    ) -> Result<Picture, String> {
        let mut surface = vk::ExportMetalIOSurfaceInfoEXT::default().image(image);
        let mut info = vk::ExportMetalObjectsInfoEXT::default().push_next(&mut surface);
        // SAFETY: the caller's promise.
        unsafe {
            (self.metal.fp().export_metal_objects_ext)(self.metal.device(), &raw mut info);
        }
        if surface.io_surface.is_null() {
            return Err("MoltenVK gave a picture no IOSurface".into());
        }
        Ok(Picture { surface: surface.io_surface })
    }

    /// # Safety
    /// None: there is no such fence.
    pub(crate) unsafe fn wait_for(
        &self,
        _picture: &Picture,
        fence: Fence,
    ) -> Result<Option<vk::Semaphore>, String> {
        let () = fence;
        Ok(None)
    }

    pub(crate) fn ready(&self, _picture: &Picture) -> Result<Option<Fence>, String> {
        Ok(None)
    }
}
