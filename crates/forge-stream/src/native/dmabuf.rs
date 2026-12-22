//! **Pictures that stay on the GPU**, on Linux: FFmpeg gives each surface that VAAPI decoded into as
//! dma-bufs, which OpenGL samples where they are. The processor never sees the picture, and the
//! driver makes no copy of it in memory that the processor maps.

use std::os::fd::{BorrowedFd, RawFd};

use super::hardware::Mapped;

/// `AV_DRM_MAX_PLANES`.
const MOST: usize = 4;

/// `AVDRMFrameDescriptor` and its parts, the same in every FFmpeg from 4 on.
#[repr(C)]
struct Object {
    fd: RawFd,
    size: usize,
    modifier: u64,
}

#[repr(C)]
struct PlaneAt {
    object: i32,
    offset: isize,
    pitch: isize,
}

#[repr(C)]
struct Layer {
    format: u32,
    count: i32,
    planes: [PlaneAt; MOST],
}

#[repr(C)]
pub(super) struct Descriptor {
    object_count: i32,
    objects: [Object; MOST],
    layer_count: i32,
    layers: [Layer; MOST],
}

/// One plane of a picture in a dma-buf, as `EGL_EXT_image_dma_buf_import` takes it.
#[derive(Clone, Copy, Debug)]
pub struct Plane<'a> {
    /// The dma-buf.
    pub fd: BorrowedFd<'a>,
    /// Its pixel format, as DRM names it (`R8`, `GR88`).
    pub format: u32,
    /// How its dots lie in memory, as DRM names it.
    pub modifier: u64,
    /// Where it starts, in bytes.
    pub offset: u32,
    /// From one row to the next, in bytes.
    pub pitch: u32,
}

/// **A picture in the GPU's memory**: its luma and its chroma (NV12). The decoder has the surface
/// back when this is dropped.
#[derive(Debug)]
pub struct Image {
    mapped: Mapped,
    /// The object, format, offset and pitch of each plane.
    planes: [(usize, u32, u32, u32); 2],
}

impl Image {
    /// The picture that FFmpeg mapped, where it is one that is drawn here: 8 bits, with luma and
    /// chroma each in a plane that has nothing beside it (a compressed one has).
    pub(super) fn new(mapped: Mapped) -> Result<Self, String> {
        const R8: u32 = u32::from_le_bytes(*b"R8  ");
        const GR88: u32 = u32::from_le_bytes(*b"GR88");
        let at = mapped.descriptor();
        let mut planes = [(0, 0, 0, 0); 2];
        for (layer, (plane, wants)) in planes.iter_mut().zip([R8, GR88]).enumerate() {
            let l = &at.layers[layer];
            let p = &l.planes[0];
            let object = usize::try_from(p.object).unwrap_or(MOST);
            let (Ok(offset), Ok(pitch)) = (u32::try_from(p.offset), u32::try_from(p.pitch)) else {
                return Err("a picture's plane is out of range".into());
            };
            if at.layer_count != 2
                || l.count != 1
                || l.format != wants
                || object >= MOST.min(usize::try_from(at.object_count).unwrap_or(0))
                || at.objects[object].fd < 0
            {
                return Err(format!(
                    "the picture's planes are not drawn here ({} layers, {} planes of {:?})",
                    at.layer_count,
                    l.count,
                    String::from_utf8_lossy(&l.format.to_le_bytes())
                ));
            }
            *plane = (object, l.format, offset, pitch);
        }
        Ok(Self { mapped, planes })
    }

    /// Its luma, with a byte for each dot, and its chroma, with two for each four dots.
    #[must_use]
    pub fn planes(&self) -> [Plane<'_>; 2] {
        let at = self.mapped.descriptor();
        self.planes.map(|(object, format, offset, pitch)| {
            let object = &at.objects[object];
            // SAFETY: the fds are open for as long as the picture is mapped, which `self` keeps.
            let fd = unsafe { BorrowedFd::borrow_raw(object.fd) };
            Plane { fd, format, modifier: object.modifier, offset, pitch }
        })
    }
}
