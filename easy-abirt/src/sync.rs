//! Minimal interior-mutable cell (no external sync dependency).

pub struct SyncCell<T>(core::cell::UnsafeCell<T>);
unsafe impl<T> Sync for SyncCell<T> {}
impl<T> SyncCell<T> {
    #[inline]
    pub const fn new(v: T) -> Self { SyncCell(core::cell::UnsafeCell::new(v)) }
    #[inline]
    pub fn get(&self) -> *mut T { self.0.get() }
}
