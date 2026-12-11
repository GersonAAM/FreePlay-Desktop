//! Utilidades de sincronizacion compartidas.

use std::sync::{Mutex, MutexGuard};

/// Bloquea un `Mutex` recuperando el valor aunque otro hilo haya entrado en
/// panico mientras lo tenia: un panico aislado no debe tumbar el resto.
pub trait LockExt<T> {
    fn lock_safe(&self) -> MutexGuard<'_, T>;
}

impl<T> LockExt<T> for Mutex<T> {
    fn lock_safe(&self) -> MutexGuard<'_, T> {
        self.lock().unwrap_or_else(|e| e.into_inner())
    }
}
