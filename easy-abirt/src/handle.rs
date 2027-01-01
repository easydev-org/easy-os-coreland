//! ABI-neutral handle/object table.
//!
//! Every lator has some guest-visible object table: Linux fds, Windows
//! HANDLEs, Mach ports, illumos file descriptors. The lator owns the object
//! kinds; this crate provides the generic table semantics they share:
//!
//!   * dense integer ids with a free list (reuse the lowest free id);
//!   * reference counts (`dup` / `close`);
//!   * inheritance flags (Linux `O_CLOEXEC`, Windows `HANDLE_FLAG_INHERIT`);
//!   * iteration and lookup.
//!
//! The table stores `(K, flags)` and calls `K: Clone` for dup; the lator wraps
//! its own `enum Object` (File, Socket, Event, Section, ...) as `K`.

use alloc::vec::Vec;

/// Generic flags kept per table entry (the lator interprets them).
pub const HANDLE_INHERIT: u32 = 1 << 0; // Linux O_CLOEXEC cleared / Windows inherit
pub const HANDLE_CLOEXEC: u32 = 1 << 1; // Linux O_CLOEXEC

/// One table slot.
#[derive(Clone)]
struct Slot<K> {
    /// The object, `None` when free.
    obj: Option<K>,
    /// Number of table entries referring to this object (dup/close).
    refs: u32,
    /// Lator-defined flags (see [`HANDLE_INHERIT`], [`HANDLE_CLOEXEC`]).
    flags: u32,
    /// True when the slot is on the free list (id reusable).
    free: bool,
}

/// A dense, reusable handle table keyed by non-negative integer ids.
///
/// Id 0 is reserved as "invalid handle" (matches POSIX fd 0 being valid but
/// Windows HANDLE 0 being null: the lator picks the base by inserting
/// placeholders for the ids it wants to reserve).
pub struct HandleTable<K: Clone> {
    slots: Vec<Slot<K>>,
    free: Vec<usize>,
    live: usize,
}

impl<K: Clone> HandleTable<K> {
    pub const fn new() -> HandleTable<K> {
        HandleTable { slots: Vec::new(), free: Vec::new(), live: 0 }
    }

    /// Insert `obj` into a free id (lowest reusable, else a new one).
    /// Returns the assigned id.
    pub fn insert(&mut self, obj: K, flags: u32) -> u64 {
        let id = if let Some(i) = self.free.pop() {
            let s = &mut self.slots[i];
            s.obj = Some(obj);
            s.refs = 1;
            s.flags = flags;
            s.free = false;
            i
        } else {
            self.slots.push(Slot { obj: Some(obj), refs: 1, flags, free: false });
            self.slots.len() - 1
        };
        self.live += 1;
        id as u64
    }

    /// Insert `obj` at a specific id (growing the table, freeing any existing
    /// object there first). Used for `dup2`/`dup3`/fixed handle assignment.
    pub fn insert_at(&mut self, id: u64, obj: K, flags: u32) -> Option<K> {
        let i = id as usize;
        if i >= self.slots.len() {
            for _ in self.slots.len()..=i {
                self.slots.push(Slot { obj: None, refs: 0, flags: 0, free: true });
            }
            // Rebuild the free list to include the new holes except `i`.
            self.free.clear();
            for j in 0..self.slots.len() {
                if j != i && self.slots[j].free { self.free.push(j); }
            }
        }
        let old = self.slots[i].obj.take();
        if old.is_some() { self.live -= 1; }
        self.slots[i].obj = Some(obj);
        self.slots[i].refs = 1;
        self.slots[i].flags = flags;
        self.slots[i].free = false;
        self.live += 1;
        old
    }

    /// Look up the object at `id` (None when free/invalid).
    pub fn get(&self, id: u64) -> Option<&K> {
        let s = self.slots.get(id as usize)?;
        if s.free { None } else { s.obj.as_ref() }
    }

    /// Mutable access to the object at `id`.
    pub fn get_mut(&mut self, id: u64) -> Option<&mut K> {
        let s = self.slots.get_mut(id as usize)?;
        if s.free { None } else { s.obj.as_mut() }
    }

    /// Flags of entry `id`.
    pub fn flags(&self, id: u64) -> Option<u32> {
        let s = self.slots.get(id as usize)?;
        if s.free { None } else { Some(s.flags) }
    }
    /// Update the flags of entry `id` (e.g. `fcntl(F_SETFD)`).
    pub fn set_flags(&mut self, id: u64, flags: u32) -> bool {
        match self.slots.get_mut(id as usize) {
            Some(s) if !s.free => { s.flags = flags; true }
            _ => false,
        }
    }

    /// Duplicate `id`: returns the new id referring to the same object.
    /// `min_id` is the lowest id to allocate (for `dup2`/`F_DUPFD`); pass 0
    /// for "lowest free".
    pub fn dup(&mut self, id: u64, min_id: u64, flags: u32) -> Option<u64> {
        let s = self.slots.get(id as usize)?;
        if s.free { return None; }
        let obj = s.obj.clone()?;
        let base_flags = s.flags;
        let nid = if min_id == 0 {
            self.insert(obj, base_flags | flags)
        } else {
            // Find the lowest free id >= min_id.
            let mut target = min_id as usize;
            while target < self.slots.len() && !self.slots[target].free { target += 1; }
            self.insert_at(target as u64, obj, base_flags | flags);
            target as u64
        };
        // Object refcounts are tracked by the lator (Rc/Arc inside K); `refs`
        // here counts table entries only.
        Some(nid)
    }

    /// Close `id`; returns the removed object when this was its last table
    /// reference (the caller drops/frees the underlying OS object).
    pub fn close(&mut self, id: u64) -> Option<K> {
        let i = id as usize;
        let s = self.slots.get_mut(i)?;
        if s.free { return None; }
        let obj = s.obj.take();
        s.free = true;
        s.flags = 0;
        s.refs = 0;
        self.live -= 1;
        self.free.push(i);
        obj
    }

    /// Number of live entries.
    pub fn len(&self) -> usize { self.live }
    pub fn is_empty(&self) -> bool { self.live == 0 }

    /// Iterate over live `(id, &K)` pairs in id order.
    pub fn iter(&self) -> impl Iterator<Item = (u64, &K)> {
        self.slots.iter().enumerate().filter_map(|(i, s)| {
            if s.free { None } else { s.obj.as_ref().map(|o| (i as u64, o)) }
        })
    }

    /// Iterate over live `(id, &mut K)` pairs.
    pub fn iter_mut(&mut self) -> impl Iterator<Item = (u64, &mut K)> {
        self.slots.iter_mut().enumerate().filter_map(|(i, s)| {
            if s.free { None } else { s.obj.as_mut().map(|o| (i as u64, o)) }
        })
    }

    /// Remove and return every live entry (e.g. on `exec` close-on-exec or
    /// process exit), keeping the table usable.
    pub fn drain(&mut self) -> Vec<(u64, K)> {
        let mut out = Vec::new();
        for (i, s) in self.slots.iter_mut().enumerate() {
            if !s.free {
                if let Some(o) = s.obj.take() { out.push((i as u64, o)); }
                s.free = true;
                s.flags = 0;
                s.refs = 0;
                self.free.push(i);
            }
        }
        self.live = 0;
        out
    }

    /// Close every entry with `HANDLE_CLOEXEC` set, returning the removed
    /// objects (used by `execve`).
    pub fn close_cloexec(&mut self) -> Vec<(u64, K)> {
        let mut out = Vec::new();
        for (i, s) in self.slots.iter_mut().enumerate() {
            if !s.free && s.flags & HANDLE_CLOEXEC != 0 {
                if let Some(o) = s.obj.take() { out.push((i as u64, o)); }
                s.free = true;
                s.flags = 0;
                s.refs = 0;
                self.free.push(i);
                self.live -= 1;
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insert_dup_close_reuse() {
        let mut t: HandleTable<u32> = HandleTable::new();
        let a = t.insert(10, 0);
        let b = t.insert(20, HANDLE_CLOEXEC);
        assert_eq!((a, b), (0, 1));
        assert_eq!(t.get(a), Some(&10));
        assert_eq!(t.len(), 2);
        let c = t.dup(a, 0, 0);
        assert_eq!(c, Some(2));
        assert_eq!(t.get(2), Some(&10));
        assert_eq!(t.close(a), Some(10));
        assert_eq!(t.get(a), None);
        // lowest free id reused
        let d = t.insert(30, 0);
        assert_eq!(d, 0);
        // cloexec drain
        let closed = t.close_cloexec();
        assert_eq!(closed.len(), 1);
        assert_eq!(closed[0].0, 1);
        assert_eq!(t.len(), 2);
        let all = t.drain();
        assert_eq!(all.len(), 2);
        assert!(t.is_empty());
    }

    #[test]
    fn insert_at_and_dup_min() {
        let mut t: HandleTable<u32> = HandleTable::new();
        t.insert(1, 0);
        let old = t.insert_at(5, 9, 0);
        assert_eq!(old, None);
        assert_eq!(t.get(5), Some(&9));
        let d = t.dup(5, 2, 0);
        assert_eq!(d, Some(2));
        assert_eq!(t.get(2), Some(&9));
        assert!(t.set_flags(2, HANDLE_CLOEXEC));
        assert_eq!(t.flags(2), Some(HANDLE_CLOEXEC));
    }
}
