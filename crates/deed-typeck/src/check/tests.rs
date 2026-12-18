use super::{escapes, list};
use crate::facts::Range;

#[test]
fn lists_read_like_english() {
    assert_eq!(list(&[]), "");
    assert_eq!(list(&["a"]), "`a`");
    assert_eq!(list(&["a", "b"]), "`a` and `b`");
    assert_eq!(list(&["a", "b", "c"]), "`a`, `b` and `c`");
}

/// The witness a `Guarded` refinement names, and when there is not one.
///
/// The boundaries are the whole content: a range that reaches exactly as
/// far as the predicate allows has nothing sticking out, and one that
/// reaches one further has exactly one number to report. Reading `<` as
/// `<=` would invent a number for the first, which is a diagnostic telling
/// somebody they have a bug they do not have.
#[test]
fn a_range_that_fits_inside_the_predicate_escapes_nothing() {
    assert_eq!(escapes(Range::between(1, 10), Range::between(1, 10)), None);
    assert_eq!(escapes(Range::between(2, 9), Range::between(1, 10)), None);
    assert_eq!(escapes(Range::exactly(1), Range::between(1, 10)), None);
}

#[test]
fn a_range_reaching_past_the_predicate_names_the_nearest_miss() {
    // `n >= 0` against `value > 0`, which is the converter the design
    // document names: the number that gets through is zero, not the
    // smallest integer there is.
    assert_eq!(
        escapes(Range::between(0, i64::MAX), Range::between(1, i64::MAX)),
        Some(0)
    );
    assert_eq!(
        escapes(Range::between(-50, 5), Range::between(1, 10)),
        Some(0)
    );
    // And from the other end.
    assert_eq!(
        escapes(Range::between(1, 11), Range::between(1, 10)),
        Some(11)
    );
}

#[test]
fn nothing_known_and_nothing_required_name_no_number() {
    // Any number here would be an invention rather than a finding.
    assert_eq!(escapes(Range::ANY, Range::between(1, 10)), None);
    assert_eq!(escapes(Range::between(1, 10), Range::ANY), None);
    assert_eq!(escapes(Range::Empty, Range::between(1, 10)), None);
}
