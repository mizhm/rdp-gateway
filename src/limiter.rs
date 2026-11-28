use std::sync::Arc;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

pub struct SessionLimiter {
    max: usize,
    sem: Arc<Semaphore>,
}

/// Holding this keeps one session slot occupied; dropping it frees the slot.
pub struct SessionPermit(#[allow(dead_code)] OwnedSemaphorePermit);

impl SessionLimiter {
    pub fn new(max: usize) -> Self {
        Self {
            max,
            sem: Arc::new(Semaphore::new(max)),
        }
    }

    pub fn try_acquire(&self) -> Option<SessionPermit> {
        self.sem.clone().try_acquire_owned().ok().map(SessionPermit)
    }

    pub fn active(&self) -> usize {
        self.max - self.sem.available_permits()
    }
}
