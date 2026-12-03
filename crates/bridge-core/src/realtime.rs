//! A debug check that the realtime audio path takes no blocking lock.
//!
//! An audio callback marks itself with [`RealtimeScope::enter`]; the blocking
//! lock helpers of this crate (and of the callers that opt in) call
//! [`assert_may_block`] first. In a debug build that assertion fails while a
//! scope is open on the current thread, so a test that drives the callback
//! proves the path never reaches such a lock. Release builds compile both to
//! nothing.
//!
//! The marker is a const-initialised thread-local `Cell<u32>`: no
//! allocation, no destructor, no syscall.

#[cfg(debug_assertions)]
use std::cell::Cell;
use std::marker::PhantomData;

#[cfg(debug_assertions)]
thread_local! {
    static DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// Marks the current thread as on the realtime path until dropped. Not
/// `Send`: it must be dropped on the thread that opened it.
#[must_use = "the scope ends when the value is dropped"]
pub struct RealtimeScope {
    _not_send: PhantomData<*const ()>,
}

impl RealtimeScope {
    pub fn enter() -> Self {
        #[cfg(debug_assertions)]
        DEPTH.with(|depth| depth.set(depth.get() + 1));
        Self { _not_send: PhantomData }
    }
}

impl Drop for RealtimeScope {
    fn drop(&mut self) {
        #[cfg(debug_assertions)]
        DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

/// Whether a [`RealtimeScope`] is open on this thread (always false in a
/// release build).
pub fn in_realtime_scope() -> bool {
    #[cfg(debug_assertions)]
    {
        DEPTH.with(|depth| depth.get() > 0)
    }
    #[cfg(not(debug_assertions))]
    {
        false
    }
}

/// Call before taking a lock that can block. Debug builds panic when the
/// current thread is inside a [`RealtimeScope`].
#[inline]
#[track_caller]
pub fn assert_may_block(lock: &'static str) {
    debug_assert!(!in_realtime_scope(), "blocking lock `{lock}` taken on the realtime path");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopes_nest_and_end_on_drop() {
        assert!(!in_realtime_scope());
        let outer = RealtimeScope::enter();
        {
            let _inner = RealtimeScope::enter();
            assert_eq!(in_realtime_scope(), cfg!(debug_assertions));
        }
        assert_eq!(in_realtime_scope(), cfg!(debug_assertions));
        drop(outer);
        assert!(!in_realtime_scope());
        assert_may_block("outside any scope");
    }

    #[test]
    fn the_scope_is_per_thread() {
        let _scope = RealtimeScope::enter();
        std::thread::spawn(|| {
            assert!(!in_realtime_scope());
            assert_may_block("another thread");
        })
        .join()
        .unwrap();
    }

    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "blocking lock `test` taken on the realtime path")]
    fn a_blocking_lock_inside_a_scope_panics() {
        let _scope = RealtimeScope::enter();
        assert_may_block("test");
    }
}
