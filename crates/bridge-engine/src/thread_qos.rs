//! Thread priority for the real-time-ish threads: the sender's, and the
//! receiver's UDP receive and keepalive threads.
//!
//! On Apple platforms:
//! - [`raise_to_user_interactive`]: the user-interactive QoS class, what
//!   Swift gives the frame converter's timer queue and the `UDPSender` queue
//!   (`DispatchQueue(qos: .userInteractive)`), so a busy machine does not
//!   park the thread on the efficiency cores or coalesce its timer.
//! - [`raise_to_realtime`]: the Mach time-constraint policy (what Core
//!   Audio's IO threads run with), for the pipeline thread. A QoS class is
//!   still a timeshare priority: on a loaded machine (load average in the
//!   hundreds) a user-interactive thread can wait tens of ms for a core. A
//!   time-constraint thread is scheduled ahead of every timeshare thread as
//!   long as it stays within its declared computation per period.
//!
//! Elsewhere both are no-ops that report success.

use std::time::Duration;

/// A time-constraint policy: every `period` the thread needs about
/// `computation` of CPU, done within `constraint` of the period's start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RealtimePolicy {
    pub period: Duration,
    pub computation: Duration,
    pub constraint: Duration,
}

impl RealtimePolicy {
    /// The sender's pipeline: a 2.5 ms drain tick that normally encodes at
    /// most one 5 ms frame (well under 0.5 ms). The computation is half the
    /// constraint: on the macOS this was written on, a smaller value read
    /// back raised to that. It leaves room for an occasional catch-up pass.
    pub const SENDER_PIPELINE: Self = Self {
        period: Duration::from_micros(2_500),
        computation: Duration::from_micros(1_250),
        constraint: Duration::from_micros(2_500),
    };
}

#[cfg(target_vendor = "apple")]
mod apple {
    use super::RealtimePolicy;

    /// `QOS_CLASS_USER_INTERACTIVE` (sys/qos.h).
    pub const QOS_CLASS_USER_INTERACTIVE: u32 = 0x21;
    /// `THREAD_TIME_CONSTRAINT_POLICY` and its count (mach/thread_policy.h).
    const THREAD_TIME_CONSTRAINT_POLICY: u32 = 2;
    const THREAD_TIME_CONSTRAINT_POLICY_COUNT: u32 = 4;
    const KERN_SUCCESS: i32 = 0;

    /// `thread_time_constraint_policy_data_t`; times in Mach absolute units.
    #[repr(C)]
    #[derive(Default)]
    struct TimeConstraintPolicy {
        period: u32,
        computation: u32,
        constraint: u32,
        /// `boolean_t` (a 32-bit int on Apple platforms).
        preemptible: i32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct MachTimebaseInfo {
        numer: u32,
        denom: u32,
    }

    extern "C" {
        pub fn pthread_set_qos_class_self_np(qos_class: u32, relative_priority: i32) -> i32;
        pub fn qos_class_self() -> u32;
        fn pthread_self() -> *mut std::ffi::c_void;
        fn pthread_mach_thread_np(thread: *mut std::ffi::c_void) -> u32;
        fn mach_timebase_info(info: *mut MachTimebaseInfo) -> i32;
        fn thread_policy_set(thread: u32, flavor: u32, policy_info: *mut i32, count: u32) -> i32;
        fn thread_policy_get(
            thread: u32,
            flavor: u32,
            policy_info: *mut i32,
            count: *mut u32,
            get_default: *mut i32,
        ) -> i32;
    }

    /// Nanoseconds → Mach absolute time units (24 MHz ticks on Apple
    /// silicon, nanoseconds on Intel).
    fn to_absolute(nanos: u128) -> u32 {
        let mut info = MachTimebaseInfo::default();
        // SAFETY: a valid out pointer.
        if unsafe { mach_timebase_info(&mut info) } != KERN_SUCCESS || info.numer == 0 {
            return nanos.min(u32::MAX as u128) as u32;
        }
        (nanos * info.denom as u128 / info.numer as u128).min(u32::MAX as u128) as u32
    }

    fn this_thread() -> u32 {
        // SAFETY: the calling thread's own handles; the port is not owned
        // (no deallocation needed, unlike `mach_thread_self`).
        unsafe { pthread_mach_thread_np(pthread_self()) }
    }

    pub fn set(policy: RealtimePolicy) -> bool {
        let mut data = TimeConstraintPolicy {
            period: to_absolute(policy.period.as_nanos()),
            computation: to_absolute(policy.computation.as_nanos()),
            constraint: to_absolute(policy.constraint.as_nanos()),
            preemptible: 1,
        };
        // SAFETY: `data` is the C layout of the flavor, `COUNT` ints long.
        let result = unsafe {
            thread_policy_set(
                this_thread(),
                THREAD_TIME_CONSTRAINT_POLICY,
                (&mut data as *mut TimeConstraintPolicy).cast(),
                THREAD_TIME_CONSTRAINT_POLICY_COUNT,
            )
        };
        result == KERN_SUCCESS && get().is_some()
    }

    /// The calling thread's time-constraint policy in nanoseconds, `None`
    /// when it runs the default (timeshare) policy.
    pub fn get() -> Option<RealtimePolicy> {
        let mut data = TimeConstraintPolicy::default();
        let mut count = THREAD_TIME_CONSTRAINT_POLICY_COUNT;
        let mut get_default = 0i32;
        // SAFETY: out pointers to locals of the flavor's layout and count.
        let result = unsafe {
            thread_policy_get(
                this_thread(),
                THREAD_TIME_CONSTRAINT_POLICY,
                (&mut data as *mut TimeConstraintPolicy).cast(),
                &mut count,
                &mut get_default,
            )
        };
        if result != KERN_SUCCESS || get_default != 0 {
            return None;
        }
        let one_ms = to_absolute(1_000_000).max(1) as u128;
        let nanos = |units: u32| std::time::Duration::from_nanos((units as u128 * 1_000_000 / one_ms) as u64);
        Some(RealtimePolicy {
            period: nanos(data.period),
            computation: nanos(data.computation),
            constraint: nanos(data.constraint),
        })
    }
}

/// Raises the calling thread; returns whether it now runs user-interactive
/// (always true off Apple platforms, where there is nothing to do).
pub fn raise_to_user_interactive() -> bool {
    #[cfg(target_vendor = "apple")]
    {
        // SAFETY: plain libSystem calls on the current thread.
        unsafe {
            apple::pthread_set_qos_class_self_np(apple::QOS_CLASS_USER_INTERACTIVE, 0);
            apple::qos_class_self() == apple::QOS_CLASS_USER_INTERACTIVE
        }
    }
    #[cfg(not(target_vendor = "apple"))]
    true
}

/// Puts the calling thread on the time-constraint policy; returns whether
/// the policy reads back as set. On failure the caller keeps whatever it
/// had (use [`raise_to_user_interactive`] as the fallback). Off Apple
/// platforms: nothing to do, true.
pub fn raise_to_realtime(policy: RealtimePolicy) -> bool {
    #[cfg(target_vendor = "apple")]
    {
        apple::set(policy)
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        let _ = policy;
        true
    }
}

/// The calling thread's time-constraint policy (`None`: timeshare, or not
/// an Apple platform).
pub fn realtime_policy() -> Option<RealtimePolicy> {
    #[cfg(target_vendor = "apple")]
    {
        apple::get()
    }
    #[cfg(not(target_vendor = "apple"))]
    None
}

/// The pipeline thread's priority: time-constraint, else user-interactive.
/// Returns whether the time-constraint policy took.
pub fn raise_pipeline_thread() -> bool {
    raise_to_realtime(RealtimePolicy::SENDER_PIPELINE) || {
        raise_to_user_interactive();
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_raised_thread_reads_back_user_interactive() {
        let raised = std::thread::spawn(raise_to_user_interactive).join().unwrap();
        assert!(raised);
    }

    #[cfg(target_vendor = "apple")]
    #[test]
    fn a_realtime_thread_reads_back_its_time_constraint_policy() {
        let (before, raised, after) = std::thread::spawn(|| {
            let before = realtime_policy();
            let raised = raise_to_realtime(RealtimePolicy::SENDER_PIPELINE);
            (before, raised, realtime_policy())
        })
        .join()
        .unwrap();
        assert_eq!(before, None, "a fresh thread is timeshare");
        assert!(raised);
        let after = after.expect("time-constraint policy after the raise");
        let close = |a: Duration, b: Duration| a.abs_diff(b) <= Duration::from_micros(1);
        let want = RealtimePolicy::SENDER_PIPELINE;
        assert!(close(after.period, want.period), "{after:?}");
        assert!(close(after.computation, want.computation), "{after:?}");
        assert!(close(after.constraint, want.constraint), "{after:?}");
    }

    #[test]
    fn the_pipeline_thread_gets_the_realtime_policy_where_there_is_one() {
        let realtime = std::thread::spawn(raise_pipeline_thread).join().unwrap();
        assert!(realtime);
    }
}
