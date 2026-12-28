//! Only the legacy interrupt API re-exported by cortex-m 0.7.
#![no_std]

use core::marker::PhantomData;

// Borrowing a mutex requires a token from critical_section::with, which
// uses the RP2040 HAL's cross-core lock. Masking local interrupts alone
// must never grant access to shared data on this dual-core chip.
pub use critical_section::Mutex;

/// Proof of local interrupt masking for cortex_m::interrupt::free.
pub struct CriticalSection(PhantomData<*mut ()>);

impl CriticalSection {
    /// # Safety
    /// The caller must keep interrupts masked on this core for the token's lifetime.
    pub unsafe fn new() -> Self {
        Self(PhantomData)
    }
}

/// Legacy bound for cortex-m's blanket InterruptNumber implementation.
///
/// # Safety
/// Each variant must identify one distinct, stable hardware interrupt number.
pub unsafe trait Nr {
    fn nr(&self) -> u8;
}
