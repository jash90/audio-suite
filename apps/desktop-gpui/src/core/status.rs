//! The status categories every look shows, in one fixed order. A status is
//! never shown by colour alone: each has its own glyph shape and a word.

/// Problem › Needs attention › In progress › OK › Off, then Info.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Status {
    Problem,
    Attention,
    Progress,
    Ok,
    Off,
    Info,
}

/// The glyph a status is drawn with. Distinct shapes, so the status reads
/// without colour (WCAG 1.4.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    /// Filled octagon with a cross.
    Octagon,
    /// Filled triangle with an exclamation mark.
    Triangle,
    /// Dashed ring with a filled half.
    HalfRing,
    /// Filled circle with a check mark.
    CheckCircle,
    /// Empty ring.
    Ring,
    /// Rounded square with an "i".
    InfoSquare,
}

impl Status {
    /// Every status, in display order.
    pub const ALL: [Status; 6] =
        [Status::Problem, Status::Attention, Status::Progress, Status::Ok, Status::Off, Status::Info];

    /// The word shown next to the glyph and read by assistive technology.
    pub fn label(self) -> &'static str {
        match self {
            Status::Problem => "Problem",
            Status::Attention => "Needs attention",
            Status::Progress => "In progress",
            Status::Ok => "OK",
            Status::Off => "Off",
            Status::Info => "Info",
        }
    }

    /// Group heading in lists ("Problems", ...).
    pub fn group_label(self) -> &'static str {
        match self {
            Status::Problem => "Problems",
            Status::Attention => "Needs attention",
            Status::Progress => "In progress",
            Status::Ok => "OK",
            Status::Off => "Off",
            Status::Info => "Info",
        }
    }

    pub fn shape(self) -> Shape {
        match self {
            Status::Problem => Shape::Octagon,
            Status::Attention => Shape::Triangle,
            Status::Progress => Shape::HalfRing,
            Status::Ok => Shape::CheckCircle,
            Status::Off => Shape::Ring,
            Status::Info => Shape::InfoSquare,
        }
    }

    /// Counts towards the "needs a look" badge.
    pub fn needs_look(self) -> bool {
        matches!(self, Status::Problem | Status::Attention)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_status_has_its_own_shape_and_word() {
        for (i, a) in Status::ALL.iter().enumerate() {
            for b in &Status::ALL[i + 1..] {
                assert_ne!(a.shape(), b.shape(), "{a:?} and {b:?} share a shape");
                assert_ne!(a.label(), b.label());
            }
        }
    }

    #[test]
    fn display_order_is_problem_first() {
        let mut sorted = Status::ALL;
        sorted.sort();
        assert_eq!(sorted, Status::ALL);
        assert_eq!(sorted[0], Status::Problem);
    }
}
