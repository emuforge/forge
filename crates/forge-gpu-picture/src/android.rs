//! Android: each picture is an `AHardwareBuffer`, with sync files both ways.

use std::ffi::{CStr, c_void};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};

use ash::prelude::VkResult;
use ash::{android, ext, khr, vk};

use crate::Shown;

const BUFFER: vk::ExternalMemoryHandleTypeFlags =
    vk::ExternalMemoryHandleTypeFlags::ANDROID_HARDWARE_BUFFER_ANDROID;
const SYNC: vk::ExternalSemaphoreHandleTypeFlags = vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD;

pub(crate) const EXTENSIONS: &[&CStr] = &[
    android::external_memory_android_hardware_buffer::NAME,
    ext::queue_family_foreign::NAME,
    khr::external_semaphore_fd::NAME,
];

#[link(name = "android")]
unsafe extern "C" {
    fn AHardwareBuffer_acquire(buffer: *mut c_void);
    fn AHardwareBuffer_release(buffer: *mut c_void);
}

/// # Safety
/// `buffer` is a live `AHardwareBuffer*`.
pub(crate) unsafe fn acquire(buffer: *mut c_void) {
    // SAFETY: the caller's promise.
    unsafe { AHardwareBuffer_acquire(buffer) };
}

/// # Safety
/// `buffer` is a reference that the caller holds, and does not use again.
pub(crate) unsafe fn release(buffer: *mut c_void) {
    // SAFETY: the caller's promise.
    unsafe { AHardwareBuffer_release(buffer) };
}

pub(crate) struct Exporter {
    device: ash::Device,
    buffers: android::external_memory_android_hardware_buffer::Device,
    fences: khr::external_semaphore_fd::Device,
}

pub(crate) struct Picture {
    buffer: *mut c_void,
    ready: vk::Semaphore,
    wait: vk::Semaphore,
}

// SAFETY: an `AHardwareBuffer*` is a counted reference for any thread.
unsafe impl Send for Picture {}

impl Picture {
    pub(crate) fn signal(&self) -> Option<vk::Semaphore> {
        Some(self.ready)
    }

    pub(crate) fn shown(&self, _size: (u32, u32)) -> Shown {
        Shown { handle: self.buffer, surface_id: 0, stride: 0 }
    }

    /// # Safety
    /// The device is done with the picture.
    pub(crate) unsafe fn destroy(self, device: &ash::Device) {
        // SAFETY: the caller's promise, and this holds the buffer's reference.
        unsafe {
            device.destroy_semaphore(self.ready, None);
            device.destroy_semaphore(self.wait, None);
            release(self.buffer);
        }
    }
}

/// # Safety
/// The device lives.
pub(crate) unsafe fn create_image(
    device: &ash::Device,
    info: vk::ImageCreateInfo<'_>,
) -> VkResult<vk::Image> {
    let mut shared = vk::ExternalMemoryImageCreateInfo::default().handle_types(BUFFER);
    // SAFETY: the caller's promise.
    unsafe { device.create_image(&info.push_next(&mut shared), None) }
}

/// # Safety
/// The device lives, and `image` is of [`create_image`].
pub(crate) unsafe fn allocate(
    device: &ash::Device,
    image: vk::Image,
    _size: u64,
    kind: u32,
) -> VkResult<vk::DeviceMemory> {
    let mut shared = vk::ExportMemoryAllocateInfo::default().handle_types(BUFFER);
    let mut only = vk::MemoryDedicatedAllocateInfo::default().image(image);
    // The size is 0 for an image's own buffer (VUID-VkMemoryAllocateInfo-pNext-01874).
    let info = vk::MemoryAllocateInfo::default()
        .allocation_size(0)
        .memory_type_index(kind)
        .push_next(&mut shared)
        .push_next(&mut only);
    // SAFETY: the caller's promise.
    unsafe { device.allocate_memory(&info, None) }
}

impl Exporter {
    /// # Safety
    /// As [`crate::Ring::new`].
    pub(crate) unsafe fn new(
        instance: &ash::Instance,
        physical: vk::PhysicalDevice,
        device: &ash::Device,
    ) -> Option<Self> {
        let info = vk::PhysicalDeviceExternalSemaphoreInfo::default().handle_type(SYNC);
        let mut can = vk::ExternalSemaphoreProperties::default();
        // SAFETY: the caller's promise.
        unsafe {
            instance.get_physical_device_external_semaphore_properties(physical, &info, &mut can);
        }
        let both = vk::ExternalSemaphoreFeatureFlags::EXPORTABLE
            | vk::ExternalSemaphoreFeatureFlags::IMPORTABLE;
        can.external_semaphore_features.contains(both).then(|| Self {
            device: device.clone(),
            buffers: android::external_memory_android_hardware_buffer::Device::new(
                instance, device,
            ),
            fences: khr::external_semaphore_fd::Device::new(instance, device),
        })
    }

    /// # Safety
    /// `memory` is of [`allocate`], and bound to `image`.
    pub(crate) unsafe fn export(
        &self,
        _image: vk::Image,
        memory: vk::DeviceMemory,
    ) -> Result<Picture, String> {
        let info = vk::MemoryGetAndroidHardwareBufferInfoANDROID::default().memory(memory);
        let mut shared = vk::ExportSemaphoreCreateInfo::default().handle_types(SYNC);
        let ready_info = vk::SemaphoreCreateInfo::default().push_next(&mut shared);
        let wrong = |e: vk::Result| format!("a picture cannot be shared: {e}");
        // SAFETY: the caller's promise, and each step's leftovers are freed when a later one fails.
        unsafe {
            let buffer = self.buffers.get_memory_android_hardware_buffer(&info).map_err(wrong)?;
            let buffer = buffer.cast::<c_void>();
            let ready = self.device.create_semaphore(&ready_info, None).map_err(|e| {
                release(buffer);
                wrong(e)
            })?;
            let wait = self
                .device
                .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
                .map_err(|e| {
                    self.device.destroy_semaphore(ready, None);
                    release(buffer);
                    wrong(e)
                })?;
            Ok(Picture { buffer, ready, wait })
        }
    }

    /// The semaphore to wait for until the fence is over.
    ///
    /// # Safety
    /// No submission uses the picture's semaphore any more.
    pub(crate) unsafe fn wait_for(
        &self,
        picture: &Picture,
        fence: OwnedFd,
    ) -> Result<Option<vk::Semaphore>, String> {
        let info = vk::ImportSemaphoreFdInfoKHR::default()
            .semaphore(picture.wait)
            .flags(vk::SemaphoreImportFlags::TEMPORARY)
            .handle_type(SYNC)
            .fd(fence.as_raw_fd());
        // SAFETY: the caller's promise, and the driver owns the file once it took it.
        unsafe { self.fences.import_semaphore_fd(&info) }
            .map_err(|e| format!("a shown picture's fence was not taken: {e}"))?;
        let _ = fence.into_raw_fd();
        Ok(Some(picture.wait))
    }

    /// The fence of the submission that signals the picture's semaphore.
    pub(crate) fn ready(&self, picture: &Picture) -> Result<Option<OwnedFd>, String> {
        let info = vk::SemaphoreGetFdInfoKHR::default().semaphore(picture.ready).handle_type(SYNC);
        // SAFETY: the semaphore can be exported, and its signal was submitted.
        let fd = unsafe { self.fences.get_semaphore_fd(&info) }
            .map_err(|e| format!("a picture has no fence: {e}"))?;
        // -1 is a fence that is over already.
        // SAFETY: the driver gave the file to us.
        Ok((fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) }))
    }
}
