//! File-backed mmap mechanism (POSIX gap 10.2): a file page in a shared
//! seL4 Frame, mapped into a client's VSpace.
//!
//! A userland mmap implementation (linuxserver) needs to map a file page
//! directly instead of copying through a read buffer. On easyos that is a
//! seL4 Frame capability:
//!   * the client (or a page-cache server) owns a 4 KiB Frame, mapped at a
//!     VA in its VSpace;
//!   * [`FileMap::load`] fills the frame from the file at `file_off` (page
//!     in, via the shared `FsClient`);
//!   * the client reads/writes the mapped bytes in place (`bytes_mut`);
//!   * [`FileMap::flush`] writes the dirty bytes back to the file.
//!
//! The Frame cap can be transferred to another task (seL4 extra cap) so a
//! file page is shared zero-copy between the page-cache and its users; the
//! mapping itself is plain `Page_Map` of that Frame.
//!
//! The byte-level logic is host-testable (`FileMap::from_slice`), and the
//! seL4 object plumbing lives in [`FileMap::new`]/[`FileMap::load`].

use crate::errno;
use easyrt as e;

/// Default page size for file mappings (seL4 4 KiB Frame).
pub const PAGE_SIZE: usize = 4096;

/// A file page mapped into the caller's VSpace through a Frame capability.
pub struct FileMap {
    /// Frame capability (seL4 `Frame`, 4 KiB) backing this page.
    frame: u64,
    /// VA where the frame is mapped in the caller's VSpace.
    va: u64,
    /// Bytes currently valid in the page (0..=PAGE_SIZE).
    valid: usize,
    /// True when the page was written and needs a write-back.
    dirty: bool,
}

impl FileMap {
    /// Allocate a fresh 4 KiB Frame, map it at `va` in our VSpace.
    pub unsafe fn new(va: u64) -> Option<FileMap> {
        let frame = crate::caps::create_frame().ok()?;
        if crate::caps::frame_map(frame, e::SELF_VSPACE, va, e::CAP_READ_WRITE, 0).is_err() {
            return None;
        }
        Some(FileMap { frame, va, valid: 0, dirty: false })
    }

    /// Build a FileMap over an existing Frame capability already mapped at
    /// `va` (e.g. a shared page-cache Frame received from a filesystem server
    /// or another task). The frame is not unmapped on drop.
    pub unsafe fn from_frame(frame: u64, va: u64) -> FileMap {
        FileMap { frame, va, valid: PAGE_SIZE, dirty: false }
    }

    /// The Frame capability (to share the page with another task).
    pub fn frame_cap(&self) -> u64 { self.frame }

    /// VA where the page is mapped in this VSpace.
    pub fn va(&self) -> u64 { self.va }

    /// Mutable view of the mapped page (4 KiB).
    pub fn bytes_mut(&mut self) -> &mut [u8] {
        unsafe { core::slice::from_raw_parts_mut(self.va as *mut u8, PAGE_SIZE) }
    }

    /// Read-only view of the mapped page.
    pub fn bytes(&self) -> &[u8] {
        unsafe { core::slice::from_raw_parts(self.va as *const u8, PAGE_SIZE) }
    }

    /// Number of valid bytes in the page (after `load`).
    pub fn valid(&self) -> usize { self.valid }

    /// Load the page containing `file_off` from `client` into the mapped
    /// Frame (`page_off = file_off & !(PAGE_SIZE-1)`). Returns the valid byte
    /// count (<= PAGE_SIZE); a short/zero read marks the page as not dirty.
    pub fn load(&mut self, client: &mut crate::fs::FsClient, path: &[u8], file_off: u64) -> Result<usize, u32> {
        let page_off = file_off & !((PAGE_SIZE as u64) - 1);
        let buf = self.bytes_mut();
        for b in buf.iter_mut() { *b = 0; }
        // File-backed mmap page-in goes through the FsSession `OP_PAGE_GET`
        // op (the server fills one page of the shared Frame), not a plain
        // read — the same frame the mapping is backed by.
        let n = client.page_get(path, page_off, buf)?;
        self.valid = n;
        self.dirty = false;
        Ok(n)
    }

    /// Load the page containing `file_off` from a `Lower` backend (the
    /// server-side view: vfsd's Overlay or any FsSession implementation).
    /// Same semantics as [`load`](Self::load) without the IPC round-trip.
    pub fn load_lower(&mut self, lower: &mut dyn crate::fs::Lower, path: &[u8], file_off: u64) -> Result<usize, u32> {
        let page_off = file_off & !((PAGE_SIZE as u64) - 1);
        let buf = self.bytes_mut();
        for b in buf.iter_mut() { *b = 0; }
        let n = lower.read_at(path, page_off as usize, buf)?;
        self.valid = n;
        self.dirty = false;
        Ok(n)
    }

    /// Write the dirty bytes back to a `Lower` backend at `file_off`.
    pub fn flush_lower(&mut self, lower: &mut dyn crate::fs::Lower, path: &[u8], file_off: u64) -> Result<usize, u32> {
        if !self.dirty { return Ok(0); }
        let page_off = file_off & !((PAGE_SIZE as u64) - 1);
        let n = self.valid;
        lower.write_at(path, page_off as usize, &self.bytes()[..n])?;
        self.dirty = false;
        Ok(n)
    }

    /// Write the dirty bytes back to `client` at `file_off` (page-aligned).
    /// No-op when the page was not modified.
    pub fn flush(&mut self, client: &mut crate::fs::FsClient, path: &[u8], file_off: u64) -> Result<usize, u32> {
        if !self.dirty { return Ok(0); }
        let page_off = file_off & !((PAGE_SIZE as u64) - 1);
        let n = self.valid;
        // Write-back uses the FsSession `OP_PAGE_PUT` op (page-aligned).
        client.page_put(path, page_off, &self.bytes()[..n])?;
        self.dirty = false;
        Ok(n)
    }

    /// Mark the page dirty (call after writing through `bytes_mut`).
    pub fn mark_dirty(&mut self) { self.dirty = true; }
    pub fn is_dirty(&self) -> bool { self.dirty }

    /// Host-testable constructor over a plain byte slice (no seL4 objects):
    /// the slice is the "mapped page" backing store.
    #[cfg(test)]
    pub fn from_slice(buf: &'static mut [u8]) -> FileMap {
        FileMap { frame: 0, va: buf.as_mut_ptr() as u64, valid: buf.len().min(PAGE_SIZE), dirty: false }
    }
}

/// Page-aligned offset of a file mapping address.
pub fn page_off(file_off: u64) -> u64 { file_off & !((PAGE_SIZE as u64) - 1) }
/// Page index for a file offset.
pub fn page_index(file_off: u64) -> u64 { file_off / PAGE_SIZE as u64 }
/// True when `len` bytes at `file_off` fit in one page.
pub fn fits_in_page(file_off: u64, len: usize) -> bool {
    (file_off % PAGE_SIZE as u64) as usize + len <= PAGE_SIZE
}

/// Copy `src` into the mapped page at `off_in_page` (bounds-checked).
pub fn copy_into_page(page: &mut [u8], off_in_page: usize, src: &[u8]) -> Result<usize, u32> {
    if off_in_page > page.len() || off_in_page + src.len() > page.len() { return Err(errno::EINVAL); }
    page[off_in_page..off_in_page + src.len()].copy_from_slice(src);
    Ok(src.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    extern crate std;
    use std::boxed::Box;
    use std::vec;

    #[test]
    fn page_alignment_helpers() {
        assert_eq!(page_off(0), 0);
        assert_eq!(page_off(4095), 0);
        assert_eq!(page_off(4096), 4096);
        assert_eq!(page_off(5000), 4096);
        assert_eq!(page_index(4096), 1);
        assert_eq!(page_index(8191), 1);
        assert!(fits_in_page(4096, 100));
        assert!(!fits_in_page(4096, 5000));
    }

    #[test]
    fn load_and_flush_through_lower_backend() {
        use crate::fs::Lower;
        struct MemLower { data: [u8; 8192], len: usize }
        impl Lower for MemLower {
            fn stat(&mut self, _p: &[u8]) -> Result<(u8, u64), u32> { Ok((0, self.len as u64)) }
            fn read_at(&mut self, _p: &[u8], off: usize, out: &mut [u8]) -> Result<usize, u32> {
                if off >= self.len { return Ok(0); }
                let n = (self.len - off).min(out.len());
                out[..n].copy_from_slice(&self.data[off..off + n]);
                Ok(n)
            }
            fn readlink(&mut self, _p: &[u8], _o: &mut [u8]) -> Result<usize, u32> { Err(errno::ENOENT) }
            fn readdir(&mut self, _p: &[u8], _o: &mut [u8]) -> Result<usize, u32> { Err(errno::ENOSYS) }
            fn write_at(&mut self, _p: &[u8], off: usize, data: &[u8]) -> Result<usize, u32> {
                if off + data.len() > self.data.len() { return Err(errno::ENOSPC); }
                self.data[off..off + data.len()].copy_from_slice(data);
                if off + data.len() > self.len { self.len = off + data.len(); }
                Ok(data.len())
            }
        }
        let mut lower = MemLower { data: [0u8; 8192], len: 17 };
        lower.data[..17].copy_from_slice(b"hello mmap world ");
        let page: &'static mut [u8] = Box::leak(vec![0u8; PAGE_SIZE].into_boxed_slice());
        let mut fm = FileMap::from_slice(page);
        assert_eq!(fm.load_lower(&mut lower, b"/f", 0), Ok(17));
        assert_eq!(&fm.bytes()[..5], b"hello");
        fm.bytes_mut()[0] = b'H';
        fm.mark_dirty();
        assert_eq!(fm.flush_lower(&mut lower, b"/f", 0), Ok(17));
        assert_eq!(&lower.data[..5], b"Hello");
        assert!(!fm.is_dirty());
        // clean page flush is a no-op
        assert_eq!(fm.flush_lower(&mut lower, b"/f", 0), Ok(0));
    }

    #[test]
    fn copy_into_page_bounds() {
        let mut page = [0u8; 16];
        assert_eq!(copy_into_page(&mut page, 4, b"abc"), Ok(3));
        assert_eq!(&page[4..7], b"abc");
        assert_eq!(copy_into_page(&mut page, 14, b"abcd"), Err(errno::EINVAL));
    }

    #[test]
    fn from_slice_marks_dirty_and_reads_bytes() {
        static mut BUF: [u8; 4096] = [0; 4096];
        let buf = unsafe { &mut *core::ptr::addr_of_mut!(BUF) };
        let mut m = FileMap::from_slice(buf);
        assert_eq!(m.valid(), 4096);
        m.bytes_mut()[0] = 0xab;
        m.mark_dirty();
        assert!(m.is_dirty());
        assert_eq!(m.bytes()[0], 0xab);
    }
}
