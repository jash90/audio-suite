//! Thread priority for the sender's real-time-ish threads.
//!
//! On Apple platforms: the user-interactive QoS class, what Swift gives the
//! frame converter's timer queue and the `UDPSender` queue
//! (`DispatchQueue(qos: .userInteractive)`), so a busy machine does not park
//! the thread on the efficiency cores or coalesce its timer. Elsewhere a
//! no-op.

/// `QOS_CLASS_USER_INTERACTIVE` (sys/qos.h).
#[cfg(target_vendor = "apple")]
const QOS_CLASS_USER_INTERACTIVE: u32 = 0x21;

#[cfg(target_vendor = "apple")]
extern "C" {
    fn pthread_set_qos_class_self_np(qos_class: u32, relative_priority: i32) -> i32;
    fn qos_class_self() -> u32;
}

/// Raises the calling thread; returns whether it now runs user-interactive
/// (always true off Apple platforms, where there is nothing to do).
pub fn raise_to_user_interactive() -> bool {
    #[cfg(target_vendor = "apple")]
    {
        // SAFETY: plain libSystem calls on the current thread.
        unsafe {
            pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0);
            qos_class_self() == QOS_CLASS_USER_INTERACTIVE
        }
    }
    #[cfg(not(target_vendor = "apple"))]
    true
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_raised_thread_reads_back_user_interactive() {
        let raised = std::thread::spawn(super::raise_to_user_interactive).join().unwrap();
        assert!(raised);
    }
}
