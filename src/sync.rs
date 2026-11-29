// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
use core::cell::UnsafeCell;

pub struct SyncCell<T: ?Sized>(UnsafeCell<T>);

unsafe impl<T: ?Sized> Sync for SyncCell<T> {}

impl<T> SyncCell<T> {
    pub const fn new(value: T) -> Self {
        Self(UnsafeCell::new(value))
    }

    #[allow(clippy::mut_from_ref)]
    pub unsafe fn as_mut(&self) -> &mut T {
        &mut *self.0.get()
    }
}

impl<T: Copy> SyncCell<T> {
    pub fn load(&self) -> T {
        unsafe { *self.0.get() }
    }

    pub fn store(&self, value: T) {
        unsafe {
            *self.0.get() = value;
        }
    }
}
