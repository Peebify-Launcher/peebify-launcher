// ------------ Clock ------------
// The kit's one "now". Delays, frames, motion and the views' turn all read it.

use std::time::Instant;

// Returns the current instant.
pub fn now() -> Instant {
    Instant::now()
}
