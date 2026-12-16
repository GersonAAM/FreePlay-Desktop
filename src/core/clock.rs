//! Hora actual.

use std::time::{SystemTime, UNIX_EPOCH};

/// Segundos desde la epoca Unix.
pub fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}
