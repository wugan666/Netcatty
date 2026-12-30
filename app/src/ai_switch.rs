//! This fork ships without the AI assistant. The code stays, so upstream merges
//! keep working, but nothing here may show it, start it or accept its requests.

#[cfg(not(test))]
pub(crate) const fn ai_enabled() -> bool {
    false
}

#[cfg(test)]
thread_local!(static ENABLED: std::cell::Cell<bool> = const { std::cell::Cell::new(true) });

/// The upstream tests of the assistant still run. `Off` tests the shipped state.
#[cfg(test)]
pub(crate) fn ai_enabled() -> bool {
    ENABLED.get()
}

#[cfg(test)]
pub(crate) struct Off;
#[cfg(test)]
impl Off {
    pub(crate) fn new() -> Self {
        ENABLED.set(false);
        Self
    }
}
#[cfg(test)]
impl Drop for Off {
    fn drop(&mut self) {
        ENABLED.set(true);
    }
}
