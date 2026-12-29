use crate::error::MilkError;
use rustix::fs::{MemfdFlags, ftruncate, memfd_create};
use rustix::mm::{MapFlags, ProtFlags, mmap, munmap};
use std::num::NonZeroUsize;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::ptr::NonNull;
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_shm::{Format as WlShmFormat, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::{Dispatch, QueueHandle};

pub struct ShmBuffer {
    ptr: NonNull<u8>,
    size: usize,
    pool: WlShmPool,
    buffer: WlBuffer,
    _fd: OwnedFd,
}

// Safety: buffer memory is uniquely owned by `ShmBuffer`.
unsafe impl Send for ShmBuffer {}
unsafe impl Sync for ShmBuffer {}

impl ShmBuffer {
    pub fn new<State>(
        shm: &WlShm,
        width: i32,
        height: i32,
        stride: i32,
        format: WlShmFormat,
        qh: &QueueHandle<State>,
    ) -> Result<Self, MilkError>
    where
        State: Dispatch<WlShmPool, ()> + Dispatch<WlBuffer, ()> + 'static,
    {
        if width <= 0 || height <= 0 || stride <= 0 {
            return Err(MilkError::CaptureFailed(format!(
                "invalid SHM dimensions: {width}x{height} stride {stride}"
            )));
        }

        let size = (stride as usize)
            .checked_mul(height as usize)
            .ok_or_else(|| MilkError::CaptureFailed("SHM buffer size overflow".to_string()))?;

        if size > i32::MAX as usize {
            return Err(MilkError::CaptureFailed(
                "SHM buffer exceeds wl_shm_pool i32 limit".to_string(),
            ));
        }

        let fd = memfd_create(c"milk-shm", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING)?;
        ftruncate(&fd, size as u64)?;

        let len = NonZeroUsize::new(size)
            .ok_or_else(|| MilkError::CaptureFailed("SHM buffer length cannot be 0".to_string()))?;

        let raw = unsafe {
            mmap(
                core::ptr::null_mut(),
                len.into(),
                ProtFlags::READ | ProtFlags::WRITE,
                MapFlags::SHARED,
                &fd,
                0,
            )?
        };

        let ptr = NonNull::new(raw as *mut u8)
            .ok_or_else(|| MilkError::CaptureFailed("mmap returned null".to_string()))?;

        let pool = shm.create_pool(fd.as_fd(), size as i32, qh, ());
        let buffer = pool.create_buffer(0, width, height, stride, format, qh, ());

        Ok(Self {
            ptr,
            size,
            pool,
            buffer,
            _fd: fd,
        })
    }

    #[inline]
    pub fn wl_buffer(&self) -> &WlBuffer {
        &self.buffer
    }

    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        unsafe { core::slice::from_raw_parts(self.ptr.as_ptr(), self.size) }
    }

    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        unsafe { core::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.size) }
    }

    #[inline]
    pub fn fd(&self) -> BorrowedFd<'_> {
        self._fd.as_fd()
    }

    #[inline]
    pub fn size(&self) -> usize {
        self.size
    }
}

impl Drop for ShmBuffer {
    fn drop(&mut self) {
        self.buffer.destroy();
        self.pool.destroy();
        unsafe {
            let _ = munmap(self.ptr.as_ptr() as *mut _, self.size);
        }
    }
}
