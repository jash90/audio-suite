use std::fmt;

/// A rejected parameter. Setters that return this leave the processor unchanged.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DspError {
    /// The sample rate is not finite and positive.
    InvalidSampleRate(f64),
    /// The filter frequency is not inside `(0, sample_rate / 2)`.
    InvalidFrequency {
        /// The rejected frequency in Hz.
        frequency_hz: f64,
        /// The sample rate it was checked against.
        sample_rate: f64,
    },
    /// Q is not finite and positive.
    InvalidQ(f64),
    /// A gain, threshold or level in dB is NaN or `+inf` (`-inf` is allowed only where documented).
    InvalidGain(f64),
    /// A time constant or lookahead is negative or not finite.
    InvalidTime(f64),
    /// The band index is not below [`crate::MAX_BANDS`].
    BandIndexOutOfRange(usize),
}

impl fmt::Display for DspError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSampleRate(rate) => write!(f, "invalid sample rate {rate} Hz"),
            Self::InvalidFrequency { frequency_hz, sample_rate } => write!(
                f,
                "frequency {frequency_hz} Hz is outside (0, {}) Hz for sample rate {sample_rate} Hz",
                sample_rate / 2.0
            ),
            Self::InvalidQ(q) => write!(f, "invalid Q {q} (must be finite and > 0)"),
            Self::InvalidGain(db) => write!(f, "invalid gain {db} dB"),
            Self::InvalidTime(seconds) => write!(f, "invalid time {seconds} s"),
            Self::BandIndexOutOfRange(index) => {
                write!(f, "band index {index} is not below {}", crate::MAX_BANDS)
            }
        }
    }
}

impl std::error::Error for DspError {}
